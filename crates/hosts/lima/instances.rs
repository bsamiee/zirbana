use core::iter;
use std::env;
use std::ffi::{OsStr, OsString};
use std::os::unix::net::SocketAddr;
use std::path::{self, Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::{Map, Value};
use zirbana_filesystem::existing;
use zirbana_machine::Machine;
use zirbana_machine::commands::{Privilege, shell};

use crate::configuration::Configuration;
use crate::errors::LimaError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Status {
    Running,
    Stopped,
    #[serde(alias = "")]
    Broken,
    Installing,
    Uninitialized,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Instance {
    pub status: Status,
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
    pub fn new(program: PathBuf, home: PathBuf, search: &OsStr) -> Result<Self, LimaError> {
        let (program, home) = (path::absolute(program)?, path::absolute(home)?);
        let folder = program.parent().unwrap_or_else(|| Path::new("/")).to_owned();
        let entries = iter::chain([folder.clone()], env::split_paths(search).filter(|entry| !entry.as_os_str().is_empty()));
        let search = env::join_paths(entries).map_err(|source| LimaError::SearchPath { folder, source })?;
        Ok(Self { program, home, search })
    }

    #[must_use]
    pub const fn start_arguments(name: &str) -> [&str; 3] { ["start", "--tty=false", name] }

    #[must_use]
    pub fn search_path(&self) -> &OsStr { &self.search }

    pub fn require_socket_room(&self, name: &str) -> Result<(), LimaError> {
        let socket = self.home.join(name).join(format!("ssh.sock.{:016}", 0));
        let bytes = socket.as_os_str().len();
        SocketAddr::from_pathname(socket).map(drop).map_err(|source| LimaError::SocketPath { home: self.home.clone(), instance: name.to_owned(), bytes, source })
    }

    pub async fn instance(&self, name: &str) -> Result<Option<Instance>, LimaError> {
        const FORMAT: &str = r#"{"status":{{json .Status}},"errors":[{{range $index, $error := .Errors}}{{if $index}},{{end}}{{json $error.Error}}{{end}}]}"#;
        let folder = self.home.join(name);
        let Some(written) = existing(fs_err::tokio::read(folder.join("lima.yaml")).await)? else { return Ok(None) };
        if !fs_err::tokio::try_exists(&self.program).await? {
            return Err(LimaError::NotInstalled { instance: name.to_owned(), program: self.program.clone() });
        }
        let listed = self.run(&["list", "--format", FORMAT, name], &[]).await?;
        let held = Machine::Local.decode::<Instance>(&format!("status of Lima instance `{name}`"), &listed)?;
        let status = match held.status {
            Status::Stopped if !fs_err::tokio::try_exists(folder.join("disk")).await? => Status::Uninitialized,
            status => status,
        };
        let template = match (status, serde_saphyr::from_slice(&written)) {
            (Status::Broken, Err(_)) => Map::new(),
            (_, template) => template.map_err(|source| LimaError::Decode { instance: name.to_owned(), source: Box::new(source) })?,
        };
        Ok(Some(Instance { status, template, ..held }))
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
                let edited = self.run(&["edit", "--tty=false", "--set", &format!(r#". += ("{encoded}" | @base64d | from_json)"#), name], &[]).await;
                match (edited, running) {
                    (Ok(_), _) => self.start(name).await,
                    (Err(failure), false) => Err(failure),
                    (Err(failure), true) => Err(match self.start(name).await {
                        Ok(()) => failure,
                        Err(restart) => LimaError::Restart { failure: Box::new(failure), restart: Box::new(restart) },
                    }),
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
        const ENTER: &str = r#"cd / && export LIMA_HOME="$1" PATH="$2" && shift 2 && exec "$@""#;
        let words = iter::chain([self.home.as_os_str(), &self.search, self.program.as_os_str()], arguments.iter().map(OsStr::new));
        let output = Machine::Local.run(shell(ENTER, words), input, Privilege::User).await?;
        Ok(Machine::Local.require_success(output, || format!("{} {}", self.program.display(), arguments.first().copied().unwrap_or_default()))?)
    }
}
