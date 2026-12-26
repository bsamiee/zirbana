use core::iter;
use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind};
use std::os::unix::net::SocketAddr;
use std::path::{Path, PathBuf};

use base64::{display::Base64Display, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::{net::UnixStream, process::Command};
use zirbana_filesystem::{Download, DownloadError, downloads::Artifact, existing};
use zirbana_terminal::process::{CommandError, Process, line};

use crate::configuration::Configuration;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Uninitialized,
    Stopped,
    Running,
    Degraded,
    Outdated,
}

#[derive(Deserialize)]
struct Event {
    status: Agent,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Agent {
    running: bool,
    degraded: bool,
    exiting: bool,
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

    fn release() -> Result<(String, [u8; 32]), LimaError> {
        const VERSION: &str = "2.3.2";
        const BUILD: Option<(&str, [u8; 32])> = cfg_select! {
            all(target_os = "macos", target_arch = "aarch64") => Some(("arm64", hex_literal::hex!("40fcf4757d218735382c25ac69b82eb6cff87e85f55eb476352372080d92cf51"))),
            all(target_os = "macos", target_arch = "x86_64") => Some(("x86_64", hex_literal::hex!("ee8fdd7001c04ae27056b212cef451a5453fa9533858a2d74773dc8a179f9f6f"))),
            _ => None,
        };
        let (processor, sha256) = BUILD.ok_or(LimaError::UnsupportedPlatform)?;
        Ok((format!("https://github.com/lima-vm/lima/releases/download/v{VERSION}/lima-{VERSION}-Darwin-{processor}.tar.gz"), sha256))
    }

    pub async fn is_installed(root: &Path) -> Result<bool, LimaError> {
        let (url, sha256) = Self::release()?;
        Ok(Download { url: &url, sha256 }.is_installed(Artifact::Archive { root, executable: Path::new(Self::PROGRAM) }).await?)
    }

    pub async fn install(root: &Path) -> Result<(), LimaError> {
        let (url, sha256) = Self::release()?;
        Ok(Download { url: &url, sha256 }.install(Artifact::Archive { root, executable: Path::new(Self::PROGRAM) }).await?)
    }

    pub fn new(program: PathBuf, home: PathBuf, path: &OsStr) -> Result<Self, LimaError> {
        let (program, home) = (std::path::absolute(program)?, std::path::absolute(home)?);
        let folder = program.parent().unwrap_or_else(|| Path::new("/"));
        let entries = env::split_paths(path).filter(|entry| !entry.as_os_str().is_empty());
        let search = env::join_paths(iter::chain([folder.to_owned()], entries)).map_err(|source| LimaError::SearchPath { folder: folder.to_owned(), source })?;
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
        SocketAddr::from_pathname(&socket).map_err(|source| LimaError::SocketPath { home: self.home.clone(), instance: name.to_owned(), bytes: socket.as_os_str().len(), source })?;
        let read = async |file: &str| existing(fs_err::tokio::read(folder.join(file)).await);
        let modified = async |file: &str| existing(fs_err::tokio::metadata(folder.join(file)).await.and_then(|metadata| metadata.modified()));
        let decode_error = |source| LimaError::Decode { instance: name.to_owned(), source: Box::new(source) };
        let Some(template) = read("lima.yaml").await?.as_deref().map(serde_saphyr::from_slice).transpose().map_err(decode_error)? else { return Ok(None) };
        let (reported, agent_pid) = serde_saphyr::from_slice::<(String, u32)>(&self.run(&["list", "--format", FORMAT, name], &[]).await?).map_err(decode_error)?;
        let status = match reported.as_str() {
            "Running" if agent_pid > 0 => {
                let event = read("ha.stdout.log").await?.and_then(|log| {
                    let line = log.trim_ascii_end().rsplit(|&byte| byte == b'\n').next()?;
                    let mut json = serde_json::Deserializer::from_slice(line);
                    let event: Event = serde_path_to_error::deserialize(&mut json).ok()?;
                    json.end().ok().map(|()| event)
                });
                match event.map(|event| event.status) {
                    Some(Agent { running: true, exiting: false, degraded }) =>
                        modified("ha.pid").await?.zip(modified("lima.yaml").await?).map(|(started, edited)| match (degraded, started < edited) {
                            (true, _) => Status::Degraded,
                            (false, true) => Status::Outdated,
                            (false, false) => Status::Running,
                        }),
                    _ => None,
                }
            }
            "Stopped" | "Broken" if agent_pid == 0 || UnixStream::connect(folder.join("ha.sock")).await.is_err_and(|source| source.kind() == ErrorKind::ConnectionRefused) => {
                match modified("image").await? {
                    None if modified("disk").await?.is_none() => Some(Status::Uninitialized),
                    _ => Some(Status::Stopped),
                }
            }
            _ => None,
        }
        .ok_or_else(|| LimaError::Busy { instance: name.to_owned() })?;
        Ok(Some(Instance { status, template }))
    }

    pub async fn apply(&self, name: &str, configuration: &Configuration, change: &Change) -> Result<(), LimaError> {
        let encode = |settings: &Map<String, Value>| serde_json::to_vec(settings).map_err(io::Error::from);
        let set = async |command: &str, settings: &Map<String, Value>| {
            let expression = format!(r#". += ("{}" | @base64d | from_json)"#, Base64Display::new(&encode(settings)?, &STANDARD));
            self.run(&[command, "--tty=false", "--set", &expression, name], &[]).await.map(drop)
        };
        match change {
            Change::Create => self.run(&["start", "--name", name, "--tty=false", "-"], &encode(&configuration.template())?).await.map(drop),
            Change::Start => self.start(name).await,
            Change::Edit(settings) => {
                set("edit", settings).await?;
                self.start(name).await
            }
            Change::Restart(settings) if settings.is_empty() => self.restart(name).await,
            Change::Restart(settings) => set("restart", settings).await,
            Change::Unchanged => Ok(()),
        }
    }

    pub async fn start(&self, name: &str) -> Result<(), LimaError> { self.run(&Self::start_arguments(name), &[]).await.map(drop) }

    pub async fn stop(&self, name: &str) -> Result<(), LimaError> { self.run(&["stop", name], &[]).await.map(drop) }

    pub async fn restart(&self, name: &str) -> Result<(), LimaError> { self.run(&["restart", "--tty=false", name], &[]).await.map(drop) }

    pub async fn remove(&self, name: &str) -> Result<(), LimaError> { self.run(&["delete", "--force", name], &[]).await.map(drop) }

    async fn run(&self, arguments: &[&str], input: &[u8]) -> Result<Vec<u8>, LimaError> {
        let process = existing(Process::spawn(&mut self.command(arguments)))?.ok_or_else(|| LimaError::NotInstalled { program: self.program.clone() })?;
        process.output(input).await?.success(|| line(iter::chain([self.program.as_os_str()], arguments.first().map(OsStr::new)))).map_err(LimaError::Command)
    }
}
