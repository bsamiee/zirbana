use core::iter;
use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind};
use std::os::unix::net::SocketAddr;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};
use tokio::net::UnixStream;
use tokio::process::Command;
use zirbana_filesystem::downloads::Artifact;
use zirbana_filesystem::{Download, DownloadError, existing};
use zirbana_terminal::process::{CommandError, Process, line};

use crate::configuration::Configuration;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Uninitialized,
    Stopped,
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

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LimaError {
    #[error("Lima virtual machines run on macOS alone")]
    UnsupportedPlatform,
    #[error("Lima is not installed at `{}`", program.display())]
    NotInstalled { program: PathBuf },
    #[error("Lima is starting or stopping instance `{instance}`, or its machine does not answer")]
    Busy { instance: String },
    #[error("`{}` gives instance `{instance}` a socket path of {bytes} bytes", home.display())]
    SocketPath { home: PathBuf, instance: String, bytes: usize, source: io::Error },
    #[error("could not decode what Lima keeps for instance `{instance}`")]
    Decode { instance: String, source: Box<serde_saphyr::Error> },
    #[error("`{}` cannot be part of a search path", folder.display())]
    SearchPath { folder: PathBuf, source: env::JoinPathsError },
    #[error(transparent)]
    Download(#[from] DownloadError),
    #[error(transparent)]
    Command(#[from] CommandError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[derive(Debug, Clone)]
pub struct Lima {
    program: PathBuf,
    home: PathBuf,
    search: OsString,
}

impl Lima {
    pub const PROGRAM: &str = "bin/limactl";

    pub async fn install(root: &Path) -> Result<(), LimaError> {
        const VERSION: &str = "2.3.2";
        const BUILD: Option<(&str, [u8; 32])> = cfg_select! {
            all(target_os = "macos", target_arch = "aarch64") => Some(("arm64", hex_literal::hex!("40fcf4757d218735382c25ac69b82eb6cff87e85f55eb476352372080d92cf51"))),
            all(target_os = "macos", target_arch = "x86_64") => Some(("x86_64", hex_literal::hex!("ee8fdd7001c04ae27056b212cef451a5453fa9533858a2d74773dc8a179f9f6f"))),
            _ => None,
        };
        let (processor, sha256) = BUILD.ok_or(LimaError::UnsupportedPlatform)?;
        let url = format!("https://github.com/lima-vm/lima/releases/download/v{VERSION}/lima-{VERSION}-Darwin-{processor}.tar.gz");
        Ok(Download { url: &url, sha256 }.install(Artifact::Archive { root, executable: Path::new(Self::PROGRAM) }).await?)
    }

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
    pub fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(&self.program);
        command.args(arguments).current_dir("/").env("LIMA_HOME", &self.home).env("PATH", &self.search);
        command
    }

    pub async fn instance(&self, name: &str) -> Result<Option<Instance>, LimaError> {
        const FORMAT: &str = "[{{json .Status}},{{.HostAgentPID}}]";
        let folder = self.home.join(name);
        let socket = folder.join("ssh.sock.1234567890123456");
        let bytes = socket.as_os_str().len();
        SocketAddr::from_pathname(socket).map_err(|source| LimaError::SocketPath { home: self.home.clone(), instance: name.to_owned(), bytes, source })?;
        let Some(kept) = existing(fs_err::tokio::read(folder.join("lima.yaml")).await)? else { return Ok(None) };
        let undecoded = |source| LimaError::Decode { instance: name.to_owned(), source: Box::new(source) };
        let template = serde_saphyr::from_slice(&kept).map_err(undecoded)?;
        let listed = self.run(&["list", "--format", FORMAT, name], &[]).await?;
        let (reported, agent) = serde_saphyr::from_slice::<(String, u32)>(&listed).map_err(undecoded)?;
        let is_busy = if reported == "Running" {
            let events = existing(fs_err::tokio::read(folder.join("ha.stdout.log")).await)?.unwrap_or_default();
            let latest = events.trim_ascii_end().rsplit(|&byte| byte == b'\n').next().and_then(|event| serde_saphyr::from_slice::<Value>(event).ok());
            latest.is_none_or(|event| event.pointer("/status/running") != Some(&Value::Bool(true)))
        } else {
            agent > 0 && !UnixStream::connect(folder.join("ha.sock")).await.is_err_and(|source| source.kind() == ErrorKind::ConnectionRefused)
        };
        if is_busy {
            return Err(LimaError::Busy { instance: name.to_owned() });
        }
        let written = async |file: &str| existing(fs_err::tokio::metadata(folder.join(file)).await.and_then(|held| held.modified()));
        let status = match reported.as_str() {
            "Running" if written("ha.pid").await? < written("lima.yaml").await? => Status::Outdated,
            "Running" => Status::Running,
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
        let process = existing(Process::spawn(&mut self.command(arguments)))?.ok_or_else(|| LimaError::NotInstalled { program: self.program.clone() })?;
        let output = process.output(input).await?;
        Ok(output.success(|| line(iter::chain([self.program.as_os_str()], arguments.first().map(OsStr::new))))?)
    }
}
