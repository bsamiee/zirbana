use core::iter;
use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::os::unix::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use futures::future::{self, OptionFuture};
use nonempty_collections::NEVec;
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::configuration::Configuration;
use crate::errors::LimaError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Status {
    Running,
    Stopped,
    Broken,
    Installing,
    Uninitialized,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Instance {
    pub status: Status,
    pub cpus: u16,
    pub memory: u64,
    #[serde(default)]
    pub param: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Create,
    Start,
    Edit { running: bool, settings: NEVec<String> },
    Unchanged,
}

impl Change {
    #[must_use]
    pub const fn restarts(&self) -> bool { matches!(self, Self::Edit { running: true, .. }) }

    #[must_use]
    pub const fn keeps_running(&self) -> bool { matches!(self, Self::Unchanged | Self::Edit { running: true, .. }) }

    fn commands(&self, name: &str) -> Vec<Vec<String>> {
        let words = |words: &[&str]| words.iter().map(|word| (*word).to_owned()).collect::<Vec<_>>();
        match self {
            Self::Create => vec![words(&["start", "--name", name, "--tty=false", "-"])],
            Self::Start => vec![Lima::start_arguments(name).to_vec()],
            Self::Edit { running, settings } => {
                let edit = words(&["edit", "--tty=false"]).into_iter().chain(settings.iter().flat_map(|setting| ["--set".to_owned(), setting.clone()])).chain([name.to_owned()]).collect();
                iter::chain(running.then(|| words(&["stop", name])), [edit, Lima::start_arguments(name).to_vec()]).collect()
            }
            Self::Unchanged => Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Lima {
    program: PathBuf,
    home: PathBuf,
    search: OsString,
}

impl Lima {
    pub fn new(program: PathBuf, home: PathBuf, path: &OsStr) -> Result<Self, LimaError> {
        let folder = program.parent().unwrap_or_else(|| Path::new("/")).to_owned();
        let entries = iter::chain([folder.clone()], env::split_paths(path).filter(|entry| !entry.as_os_str().is_empty()));
        let search = env::join_paths(entries).map_err(|source| LimaError::SearchPath { folder, source })?;
        Ok(Self { program, home, search })
    }

    #[must_use]
    pub fn start_arguments(name: &str) -> [String; 3] { ["start", "--tty=false", name].map(str::to_owned) }

    #[must_use]
    pub fn search_path(&self) -> &OsStr { &self.search }

    pub fn require_socket_room(&self, name: &str) -> Result<(), LimaError> {
        let socket = self.home.join(name).join("ssh.sock.1234567890123456");
        let bytes = socket.as_os_str().len();
        SocketAddr::from_pathname(socket).map(drop).map_err(|source| LimaError::SocketPath { home: self.home.clone(), instance: name.to_owned(), bytes, source })
    }

    pub async fn instance(&self, name: &str) -> Result<Option<Instance>, LimaError> {
        if !fs_err::tokio::try_exists(self.home.join(name).join("lima.yaml")).await? {
            return Ok(None);
        }
        if !fs_err::tokio::try_exists(&self.program).await? {
            return Err(LimaError::NotInstalled { instance: name.to_owned(), program: self.program.clone() });
        }
        let output = self.run(&["list", "--format", "json", name].map(str::to_owned), None).await?;
        let listed = output.trim_ascii();
        let decode = || serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(listed)).map_err(|source| LimaError::Decode { instance: name.to_owned(), source });
        (!listed.is_empty()).then(decode).transpose()
    }

    pub async fn apply(&self, name: &str, configuration: &Configuration, change: &Change) -> Result<(), LimaError> {
        let configuration = matches!(change, Change::Create).then(|| serde_json::to_vec(configuration)).transpose()?;
        for command in change.commands(name) {
            match self.run(&command, configuration.as_deref()).await {
                Err(failure) if change.restarts() && command.first().is_some_and(|word| word == "edit") => {
                    return Err(match self.run(&Self::start_arguments(name), None).await {
                        Ok(_) => failure,
                        Err(restart) => LimaError::Restart { failure: Box::new(failure), restart: Box::new(restart) },
                    });
                }
                outcome => drop(outcome?),
            }
        }
        Ok(())
    }

    async fn run(&self, arguments: &[String], input: Option<&[u8]>) -> Result<Vec<u8>, LimaError> {
        let mut command = Command::new(&self.program);
        command.args(arguments).env("LIMA_HOME", &self.home).env("PATH", &self.search).kill_on_drop(true);
        command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
        let line = format!("{:?}", command.as_std());
        let mut child = command.spawn().map_err(|source| LimaError::Start { command: line.clone(), source })?;
        let feeding = OptionFuture::from(child.stdin.take().zip(input).map(async |(mut stdin, bytes)| stdin.write_all(bytes).await));
        let (output, fed) = future::join(child.wait_with_output(), feeding).await;
        let output = output?;
        output.status.success().ok_or_else(|| LimaError::Ended { command: line, status: output.status, stderr: String::from_utf8_lossy(&output.stderr).into_owned() })?;
        fed.transpose()?;
        Ok(output.stdout)
    }
}
