use core::iter;
use std::env;
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::os::unix::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures::future::{self, OptionFuture};
use serde::Deserialize;
use serde_json::{Map, Value};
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    pub status: Status,
    pub errors: Vec<String>,
    pub template: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Create,
    Start,
    Edit { running: bool, settings: Map<String, Value> },
    Unchanged,
}

impl Change {
    #[must_use]
    pub const fn restarts(&self) -> bool { matches!(self, Self::Edit { running: true, .. }) }

    #[must_use]
    pub const fn keeps_running(&self) -> bool { matches!(self, Self::Unchanged | Self::Edit { running: true, .. }) }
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
    pub const fn start_arguments(name: &str) -> [&str; 3] { ["start", "--tty=false", name] }

    #[must_use]
    pub fn search_path(&self) -> &OsStr { &self.search }

    pub fn require_socket_room(&self, name: &str) -> Result<(), LimaError> {
        let socket = self.home.join(name).join("ssh.sock.1234567890123456");
        let bytes = socket.as_os_str().len();
        SocketAddr::from_pathname(socket).map(drop).map_err(|source| LimaError::SocketPath { home: self.home.clone(), instance: name.to_owned(), bytes, source })
    }

    pub async fn instance(&self, name: &str) -> Result<Option<Instance>, LimaError> {
        #[derive(Deserialize)]
        struct Listed {
            status: Status,
            #[serde(default)]
            errors: Vec<String>,
        }
        let file = self.home.join(name).join("lima.yaml");
        let written = match fs_err::tokio::read(&file).await {
            Err(absent) if absent.kind() == ErrorKind::NotFound => return Ok(None),
            read => read?,
        };
        if !fs_err::tokio::try_exists(&self.program).await? {
            return Err(LimaError::NotInstalled { instance: name.to_owned(), program: self.program.clone() });
        }
        let listed = self.run(&["list", "--format", "json", name], None).await?;
        let Listed { status, errors } =
            serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&listed)).map_err(|source| LimaError::Decode { instance: name.to_owned(), source })?;
        let template = serde_saphyr::from_slice(&written).map_err(|source| LimaError::Template { file, source: Box::new(source) })?;
        Ok(Some(Instance { status, errors, template }))
    }

    pub async fn apply(&self, name: &str, configuration: &Configuration, change: &Change) -> Result<(), LimaError> {
        match change {
            Change::Create => self.run(&["start", "--name", name, "--tty=false", "-"], Some(&serde_json::to_vec(configuration)?)).await.map(drop),
            Change::Start => self.start(name).await,
            Change::Edit { running, settings } => {
                let encoded = settings.iter().map(|(key, value)| format!(r#".{key} = ("{}" | @base64d | from_json)"#, STANDARD.encode(value.to_string())));
                let arguments = ["edit".to_owned(), "--tty=false".to_owned()].into_iter().chain(encoded.flat_map(|setting| ["--set".to_owned(), setting])).chain([name.to_owned()]).collect::<Vec<_>>();
                if *running {
                    self.stop(name).await?;
                }
                match self.run(&arguments, None).await {
                    Err(failure) if *running => Err(match self.start(name).await {
                        Ok(()) => failure,
                        Err(restart) => LimaError::Restart { failure: Box::new(failure), restart: Box::new(restart) },
                    }),
                    Err(failure) => Err(failure),
                    Ok(_) => self.start(name).await,
                }
            }
            Change::Unchanged => Ok(()),
        }
    }

    pub async fn start(&self, name: &str) -> Result<(), LimaError> { self.run(&Self::start_arguments(name), None).await.map(drop) }

    pub async fn stop(&self, name: &str) -> Result<(), LimaError> { self.run(&["stop", name], None).await.map(drop) }

    pub async fn restart(&self, name: &str) -> Result<(), LimaError> { self.run(&["restart", name], None).await.map(drop) }

    pub async fn remove(&self, name: &str) -> Result<(), LimaError> { self.run(&["delete", "--force", name], None).await.map(drop) }

    async fn run(&self, arguments: &[impl AsRef<OsStr>], input: Option<&[u8]>) -> Result<Vec<u8>, LimaError> {
        let mut command = Command::new(&self.program);
        command.args(arguments).env("LIMA_HOME", &self.home).env("PATH", &self.search).kill_on_drop(true);
        command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
        let line = format!("{} {}", self.program.display(), arguments.first().map_or_default(|word| word.as_ref().display().to_string()));
        let mut child = command.spawn().map_err(|source| LimaError::Start { command: line.clone(), source })?;
        let feeding = OptionFuture::from(child.stdin.take().zip(input).map(async |(mut stdin, bytes)| stdin.write_all(bytes).await));
        let (output, fed) = future::join(child.wait_with_output(), feeding).await;
        let output = output?;
        output.status.success().ok_or_else(|| LimaError::Ended { command: line, status: output.status, stderr: String::from_utf8_lossy(&output.stderr).into_owned() })?;
        fed.transpose()?;
        Ok(output.stdout)
    }
}
