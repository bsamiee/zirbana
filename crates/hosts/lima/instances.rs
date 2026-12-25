use core::iter;
use std::env;
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::os::unix::net::SocketAddr;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};
use tokio::net::UnixStream;
use tokio::process::Command;
use zirbana_filesystem::existing;
use zirbana_terminal::process::{Process, line};

use crate::configuration::Configuration;
use crate::errors::LimaError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Uninitialized,
    Stopped,
    Busy,
    Running,
    Outdated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    pub status: Status,
    pub template: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Create,
    Start,
    Edit(Map<String, Value>),
    Restart(Map<String, Value>),
    Unchanged,
}

#[derive(Debug, Clone)]
pub struct Lima {
    program: PathBuf,
    home: PathBuf,
    search: OsString,
}

impl Lima {
    pub fn new(program: PathBuf, home: PathBuf, path: &OsStr) -> Result<Self, LimaError> {
        let (program, home) = (std::path::absolute(program)?, std::path::absolute(home)?);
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
        const FORMAT: &str = "[{{json .Status}},{{.HostAgentPID}}]";
        let folder = self.home.join(name);
        let Some(kept) = existing(fs_err::tokio::read(folder.join("lima.yaml")).await)? else { return Ok(None) };
        let undecoded = |source| LimaError::Decode { instance: name.to_owned(), source: Box::new(source) };
        let template = serde_saphyr::from_slice(&kept).map_err(undecoded)?;
        let listed = self.run(&["list", "--format", FORMAT, name], &[]).await?;
        let (reported, agent) = serde_saphyr::from_slice::<(String, u32)>(&listed).map_err(undecoded)?;
        let written = async |file: &str| existing(fs_err::tokio::metadata(folder.join(file)).await.and_then(|held| held.modified()));
        let has_started = async || {
            let events = existing(fs_err::tokio::read(folder.join("ha.stdout.log")).await)?.unwrap_or_default();
            let latest = events.trim_ascii_end().rsplit(|&byte| byte == b'\n').next().and_then(|event| serde_saphyr::from_slice::<Value>(event).ok());
            Ok::<_, LimaError>(latest.is_some_and(|event| event.pointer("/status/running") == Some(&Value::Bool(true))))
        };
        let status = match (reported.as_str(), agent) {
            ("Running", _) if !has_started().await? => Status::Busy,
            ("Running", _) if written("ha.pid").await? < written("lima.yaml").await? => Status::Outdated,
            ("Running", _) => Status::Running,
            (_, 1..) if !UnixStream::connect(folder.join("ha.sock")).await.is_err_and(|source| source.kind() == ErrorKind::ConnectionRefused) => Status::Busy,
            _ if written("image").await?.or(written("disk").await?).is_some() => Status::Stopped,
            _ => Status::Uninitialized,
        };
        Ok(Some(Instance { status, template }))
    }

    pub async fn apply(&self, name: &str, configuration: &Configuration, change: &Change) -> Result<(), LimaError> {
        match change {
            Change::Create => self.run(&["start", "--name", name, "--tty=false", "-"], Value::Object(configuration.template()).to_string().as_bytes()).await.map(drop),
            Change::Start => self.start(name).await,
            Change::Edit(settings) => {
                self.set("edit", name, settings).await?;
                self.start(name).await
            }
            Change::Restart(settings) => self.set("restart", name, settings).await,
            Change::Unchanged => Ok(()),
        }
    }

    pub async fn start(&self, name: &str) -> Result<(), LimaError> { self.run(&Self::start_arguments(name), &[]).await.map(drop) }

    pub async fn stop(&self, name: &str) -> Result<(), LimaError> { self.run(&["stop", name], &[]).await.map(drop) }

    pub async fn restart(&self, name: &str) -> Result<(), LimaError> { self.run(&["restart", name], &[]).await.map(drop) }

    pub async fn remove(&self, name: &str) -> Result<(), LimaError> { self.run(&["delete", "--force", name], &[]).await.map(drop) }

    async fn set(&self, command: &str, name: &str, settings: &Map<String, Value>) -> Result<(), LimaError> {
        let expression = format!(r#". += ("{}" | @base64d | from_json)"#, STANDARD.encode(json!(settings).to_string()));
        self.run(&[command, "--tty=false", "--set", &expression, name], &[]).await.map(drop)
    }

    async fn run(&self, arguments: &[&str], input: &[u8]) -> Result<Vec<u8>, LimaError> {
        let spawned = Process::spawn(Command::new(&self.program).args(arguments).current_dir("/").env("LIMA_HOME", &self.home).env("PATH", &self.search));
        let process = existing(spawned)?.ok_or_else(|| LimaError::NotInstalled { program: self.program.clone() })?;
        let output = process.output(input).await?;
        Ok(output.success(|| line(iter::chain([self.program.as_os_str()], arguments.first().map(OsStr::new))))?)
    }
}
