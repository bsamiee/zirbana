use core::iter;
use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use base64::{display::Base64Display, engine::general_purpose::STANDARD};
use rustix::io::Errno;
use rustix::process::{Pid, test_kill_process};
use serde::Deserialize;
use serde_json::{Map, Value};
use sysinfo::{ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};
use tokio::{net::UnixStream, process::Command};
use zirbana_filesystem::{Download, DownloadError, downloads::Artifact, existing};
use zirbana_terminal::process::{CommandError, Process, line};

use crate::configuration::Configuration;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DISCOVERY]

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
    status: Startup,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Startup {
    running: bool,
    degraded: bool,
    exiting: bool,
}

enum Agent {
    Absent,
    Live(SystemTime),
    Uncertain,
}

impl Agent {
    fn observe(path: PathBuf, listed: Option<Pid>) -> io::Result<Self> {
        let mut file = match (existing(fs_err::File::open(path))?, listed) {
            (None, None) => return Ok(Self::Absent),
            (None, Some(_)) => return Ok(Self::Uncertain),
            (Some(file), _) => file,
        };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let recorded = i32::from_ascii_bytes(bytes.trim_ascii()).ok().filter(|&pid| pid > 0).and_then(Pid::from_raw);
        let Some(pid) = recorded.filter(|&pid| listed.is_none_or(|held| held == pid)) else { return Ok(Self::Uncertain) };
        match test_kill_process(pid) {
            Err(Errno::SRCH) => return Ok(Self::Absent),
            result => result?,
        }
        let metadata = file.metadata()?;
        let seconds = u64::try_from(metadata.mtime()).unwrap_or_default();
        let mut system = System::new().map_err(io::Error::other)?;
        let process = sysinfo::Pid::from_u32(pid.as_raw_pid().cast_unsigned());
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[process]), true, ProcessRefreshKind::nothing().without_tasks());
        Ok(match system.process(process) {
            Some(held) if matches!(held.status(), ProcessStatus::Dead | ProcessStatus::Zombie) || held.start_time() > seconds => Self::Absent,
            Some(held) if held.start_time() > 0 => Self::Live(metadata.modified()?),
            _ => Self::Uncertain,
        })
    }
}

#[derive(Deserialize)]
enum Reported {
    Running,
    Stopped,
    Broken,
    #[serde(other)]
    Unknown,
}

impl Reported {
    async fn status(self, folder: &Path, name: &str, listed: Option<Pid>) -> Result<Status, LimaError> {
        let busy = || LimaError::Busy { instance: name.to_owned() };
        let agent = async {
            let path = folder.join("ha.pid");
            tokio::task::spawn_blocking(move || Agent::observe(path, listed)).await?
        };
        match (self, listed) {
            (Self::Running, Some(_)) => {
                let log = existing(fs_err::tokio::read(folder.join("ha.stdout.log")).await)?.ok_or_else(busy)?;
                let line = log.trim_ascii_end().rsplit(|&byte| byte == b'\n').next().ok_or_else(busy)?;
                let Event { status } = decode(line).map_err(|_| busy())?;
                (status.running && !status.exiting).ok_or_else(busy)?;
                let edited = existing(fs_err::tokio::metadata(folder.join("lima.yaml")).await)?.ok_or_else(busy)?.modified()?;
                match agent.await? {
                    Agent::Live(_) if status.degraded => Ok(Status::Degraded),
                    Agent::Live(started) if started < edited => Ok(Status::Outdated),
                    Agent::Live(_) => Ok(Status::Running),
                    Agent::Absent | Agent::Uncertain => Err(busy()),
                }
            }
            (Self::Stopped | Self::Broken, _) => match UnixStream::connect(folder.join("ha.sock")).await {
                Ok(_) => Err(busy()),
                Err(error) if matches!(error.kind(), ErrorKind::ConnectionRefused | ErrorKind::NotFound) => match agent.await? {
                    Agent::Live(_) | Agent::Uncertain => Err(busy()),
                    Agent::Absent if fs_err::tokio::try_exists(folder.join("disk")).await? || fs_err::tokio::try_exists(folder.join("image")).await? => Ok(Status::Stopped),
                    Agent::Absent => Ok(Status::Uninitialized),
                },
                Err(error) => Err(error.into()),
            },
            (Self::Running, None) | (Self::Unknown, _) => Err(busy()),
        }
    }
}

// --- [MACHINES]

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
    #[error("could not read the status of Lima instance `{instance}`")]
    Listing { instance: String, source: io::Error },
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

    pub fn new(program: PathBuf, home: PathBuf, path: &OsStr) -> Result<Self, LimaError> {
        let (program, home) = (std::path::absolute(program)?, std::path::absolute(home)?);
        let folder = program.parent().unwrap_or_else(|| Path::new("/"));
        let entries = env::split_paths(path).filter(|entry| !entry.as_os_str().is_empty());
        let search = env::join_paths(iter::chain([folder.to_owned()], entries)).map_err(|source| LimaError::SearchPath { folder: folder.to_owned(), source })?;
        Ok(Self { program, home, search })
    }

    // --- [INSTALLATION]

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

    // --- [COMMANDS]

    #[must_use]
    pub const fn start_arguments(name: &str) -> [&str; 3] { ["start", "--tty=false", name] }

    #[must_use]
    pub fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(&self.program);
        command.args(arguments).current_dir("/").env("LIMA_HOME", &self.home).env("PATH", &self.search);
        command
    }

    async fn run(&self, arguments: &[&str], input: &[u8]) -> Result<Vec<u8>, LimaError> {
        let process = existing(Process::spawn(&mut self.command(arguments)))?.ok_or_else(|| LimaError::NotInstalled { program: self.program.clone() })?;
        process.output(input).await?.success(|| line(iter::chain([self.program.as_os_str()], arguments.first().map(OsStr::new)))).map_err(LimaError::Command)
    }

    // --- [INSTANCES]

    fn folder(&self, name: &str) -> Result<PathBuf, LimaError> {
        let instance = Path::new(name).file_name().filter(|file| *file == OsStr::new(name)).ok_or_else(|| io::Error::from(ErrorKind::InvalidFilename))?;
        let folder = self.home.join(instance);
        let socket = folder.join("ssh.sock.1234567890123456");
        SocketAddr::from_pathname(&socket).map_err(|source| LimaError::SocketPath { home: self.home.clone(), instance: name.to_owned(), bytes: socket.as_os_str().len(), source })?;
        Ok(folder)
    }

    pub async fn instance(&self, name: &str) -> Result<Option<Instance>, LimaError> {
        const FORMAT: &str = "[{{json .Status}},{{.HostAgentPID}}]";
        let folder = self.folder(name)?;
        let template = match fs_err::tokio::read(folder.join("lima.yaml")).await {
            Err(source) if source.kind() == ErrorKind::NotFound => {
                let Some(mut entries) = existing(fs_err::tokio::read_dir(&folder).await)? else { return Ok(None) };
                return match entries.next_entry().await? {
                    None => Ok(None),
                    Some(_) => Err(source.into()),
                };
            }
            result => serde_saphyr::from_slice(&result?).map_err(|source| LimaError::Decode { instance: name.to_owned(), source: Box::new(source) })?,
        };
        let listing = self.run(&["list", "--format", FORMAT, name], &[]).await?;
        let unread = |source| LimaError::Listing { instance: name.to_owned(), source };
        let (reported, pid) = decode::<(Reported, u32)>(&listing).map_err(unread)?;
        let pid = i32::try_from(pid).map_err(|source| unread(io::Error::other(source)))?;
        let status = reported.status(&folder, name, Pid::from_raw(pid)).await?;
        Ok(Some(Instance { status, template }))
    }

    pub async fn apply(&self, name: &str, configuration: &Configuration, change: &Change) -> Result<(), LimaError> {
        let encode = |settings: &Map<String, Value>| serde_json::to_vec(settings).map_err(io::Error::from);
        let set = async |command: &str, settings: &Map<String, Value>| {
            let expression = format!(r#". += ("{}" | @base64d | from_json)"#, Base64Display::new(&encode(settings)?, &STANDARD));
            self.run(&[command, "--tty=false", "--set", &expression, name], &[]).await.map(drop)
        };
        match change {
            Change::Create => {
                let folder = self.folder(name)?;
                let template = encode(&configuration.template())?;
                existing(fs_err::tokio::remove_dir(folder).await).map(drop)?;
                self.run(&["start", "--name", name, "--tty=false", "-"], &template).await.map(drop)
            }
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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn decode<'data, T: Deserialize<'data>>(bytes: &'data [u8]) -> io::Result<T> {
    let mut json = serde_json::Deserializer::from_slice(bytes);
    let value = serde_path_to_error::deserialize(&mut json).map_err(io::Error::other)?;
    json.end()?;
    Ok(value)
}
