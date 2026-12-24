use core::iter;
use std::env;
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::os::unix::net::SocketAddr;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::{Map, Value};
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;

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
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(skip)]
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
        let written = match fs_err::tokio::read(self.home.join(name).join("lima.yaml")).await {
            Err(absent) if absent.kind() == ErrorKind::NotFound => return Ok(None),
            read => read?,
        };
        if !fs_err::tokio::try_exists(&self.program).await? {
            return Err(LimaError::NotInstalled { instance: name.to_owned(), program: self.program.clone() });
        }
        let listed = self.run(&["list", "--format", "json", name], &[]).await?;
        let malformed = |subject| move |source| LimaError::Decode { instance: name.to_owned(), subject, source: Box::new(source) };
        let template = serde_saphyr::from_slice(&written).map_err(malformed("template"))?;
        Ok(Some(Instance { template, ..serde_saphyr::from_slice(&listed).map_err(malformed("status"))? }))
    }

    pub async fn apply(&self, name: &str, configuration: &Configuration, change: &Change) -> Result<(), LimaError> {
        match change {
            Change::Create => self.run(&["start", "--name", name, "--tty=false", "-"], Value::Object(configuration.template()).to_string().as_bytes()).await.map(drop),
            Change::Start => self.start(name).await,
            Change::Edit { running, settings } => {
                let encoded = STANDARD.encode(Value::Object(settings.clone()).to_string());
                if *running {
                    self.stop(name).await?;
                }
                match self.run(&["edit", "--tty=false", "--set", &format!(r#". += ("{encoded}" | @base64d | from_json)"#), name], &[]).await {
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

    pub async fn start(&self, name: &str) -> Result<(), LimaError> { self.run(&Self::start_arguments(name), &[]).await.map(drop) }

    pub async fn stop(&self, name: &str) -> Result<(), LimaError> { self.run(&["stop", name], &[]).await.map(drop) }

    pub async fn restart(&self, name: &str) -> Result<(), LimaError> { self.run(&["restart", name], &[]).await.map(drop) }

    pub async fn remove(&self, name: &str) -> Result<(), LimaError> { self.run(&["delete", "--force", name], &[]).await.map(drop) }

    async fn run(&self, arguments: &[&str], input: &[u8]) -> Result<Vec<u8>, LimaError> {
        let variables = [("LIMA_HOME", self.home.as_os_str()), ("PATH", &self.search)].map(|(name, value)| [OsStr::new(name), value].join(OsStr::new("=")));
        let command = iter::chain([OsString::from("env")], variables).chain([self.program.clone().into()]).chain(arguments.iter().map(OsString::from));
        let output = Machine::Local.run(command, input, Privilege::User).await?;
        Ok(Machine::Local.require_success(output, || format!("{} {}", self.program.display(), arguments.first().copied().unwrap_or_default()))?.stdout)
    }
}
