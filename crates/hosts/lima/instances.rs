use core::cmp::Ordering;
use core::future::pending;
use core::iter;
use core::time::Duration;
use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind, SeekFrom};
use std::os::unix::net::SocketAddr;
use std::path::{Path, PathBuf};

use base64::{display::Base64Display, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, BufReader};
use tokio::time::{Instant, sleep, timeout_at};
use tokio::{net::UnixStream, process::Command};
use zirbana_filesystem::{Artifact, Download, DownloadError, existing};
use zirbana_terminal::process::{CommandError, Process, line};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DISCOVERY]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Stopped,
    Running,
    Degraded,
    Outdated,
}

#[derive(Deserialize)]
struct Listing {
    status: ListedStatus,
    #[serde(default, rename = "hostAgentPID")]
    agent: u32,
    #[serde(default)]
    errors: Vec<String>,
}

#[derive(Deserialize)]
enum ListedStatus {
    Running,
    Stopped,
    Broken,
    #[serde(other)]
    Unknown,
}

// --- [EVENTS]

#[derive(Deserialize)]
struct Event {
    status: AgentStatus,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct AgentStatus {
    running: bool,
    degraded: bool,
    requirement_progress: Option<Requirement>,
}

#[derive(Deserialize)]
struct WatchedEvent {
    event: Event,
}

#[derive(Deserialize)]
struct ReportedRequirement {
    step: u32,
    total: u32,
    description: String,
    #[serde(default)]
    done: bool,
    #[serde(default)]
    failed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequirementState {
    Pending,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(from = "ReportedRequirement")]
pub struct Requirement {
    pub step: u32,
    pub total: u32,
    pub description: String,
    pub state: RequirementState,
}

impl From<ReportedRequirement> for Requirement {
    fn from(ReportedRequirement { step, total, description, done, failed }: ReportedRequirement) -> Self {
        let state = match (failed, done) {
            (true, _) => RequirementState::Failed,
            (false, true) => RequirementState::Done,
            (false, false) => RequirementState::Pending,
        };
        Self { step, total, description, state }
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
    Create(Map<String, Value>),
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
    #[error("Lima is starting or stopping instance `{instance}`, or its machine does not answer{}{}", if errors.is_empty() { "" } else { ": " }, errors.join(", "))]
    Busy { instance: String, errors: Vec<String> },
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

    pub const RELEASE: Option<Download<'static>> = cfg_select! {
        all(target_os = "macos", target_arch = "aarch64") => Some(Download {
            url: "https://github.com/lima-vm/lima/releases/download/v2.3.2/lima-2.3.2-Darwin-arm64.tar.gz",
            sha256: hex_literal::hex!("40fcf4757d218735382c25ac69b82eb6cff87e85f55eb476352372080d92cf51"),
        }),
        all(target_os = "macos", target_arch = "x86_64") => Some(Download {
            url: "https://github.com/lima-vm/lima/releases/download/v2.3.2/lima-2.3.2-Darwin-x86_64.tar.gz",
            sha256: hex_literal::hex!("ee8fdd7001c04ae27056b212cef451a5453fa9533858a2d74773dc8a179f9f6f"),
        }),
        _ => None,
    };

    pub fn new(program: PathBuf, home: PathBuf, path: &OsStr) -> Result<Self, LimaError> {
        let (program, home) = (std::path::absolute(program)?, std::path::absolute(home)?);
        let folder = program.parent().unwrap_or_else(|| Path::new("/"));
        let entries = env::split_paths(path).filter(|entry| !entry.as_os_str().is_empty());
        let search = env::join_paths(iter::chain([folder.to_owned()], entries)).map_err(|source| LimaError::SearchPath { folder: folder.to_owned(), source })?;
        Ok(Self { program, home, search })
    }

    // --- [INSTALLATION]

    pub async fn is_installed(root: &Path) -> Result<bool, LimaError> {
        let release = Self::RELEASE.ok_or(LimaError::UnsupportedPlatform)?;
        Ok(release.is_installed(Artifact::Archive { root: root.into(), executable: Self::PROGRAM.into() }).await?)
    }

    pub async fn install(root: &Path) -> Result<(), LimaError> {
        let release = Self::RELEASE.ok_or(LimaError::UnsupportedPlatform)?;
        Ok(release.install(Artifact::Archive { root: root.into(), executable: Self::PROGRAM.into() }).await?)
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

    pub(crate) async fn run(&self, arguments: &[&str], input: &[u8]) -> Result<Vec<u8>, LimaError> {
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

    pub async fn instance(&self, name: &str, within: Duration) -> Result<Option<Instance>, LimaError> {
        let deadline = Instant::now() + within;
        loop {
            match self.observe(name).await {
                Err(busy @ LimaError::Busy { .. }) => timeout_at(deadline, sleep(Duration::from_millis(500))).await.map_err(|_| busy)?,
                settled => break settled,
            }
        }
    }

    async fn observe(&self, name: &str) -> Result<Option<Instance>, LimaError> {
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
        Ok(Some(Instance { status: self.status(name, &folder).await?, template }))
    }

    async fn status(&self, name: &str, folder: &Path) -> Result<Status, LimaError> {
        let listing = self.run(&["list", "--json", name], &[]).await?;
        let Listing { status, agent, errors } = decode(&listing).map_err(|source| LimaError::Listing { instance: name.to_owned(), source })?;
        let log = existing(end_of(&folder.join("ha.stdout.log")).await)?.unwrap_or_default();
        let latest = log.trim_ascii_end().rsplit(|&byte| byte == b'\n').next().and_then(|line| decode::<Event>(line).ok()).map(|event| event.status);
        let settled = match (status, latest) {
            (ListedStatus::Stopped, _) => Some(Status::Stopped),
            (ListedStatus::Running, Some(AgentStatus { running: true, degraded: true, .. })) => Some(Status::Degraded),
            (ListedStatus::Running, Some(AgentStatus { running: true, .. })) => {
                let modified = async |file: &str| existing(fs_err::tokio::metadata(folder.join(file)).await)?.map(|metadata| metadata.modified()).transpose();
                let (started, edited) = (modified("ha.pid").await?, modified("lima.yaml").await?);
                started.map(|started| match edited.cmp(&Some(started)) {
                    Ordering::Greater => Status::Outdated,
                    Ordering::Less | Ordering::Equal => Status::Running,
                })
            }
            (ListedStatus::Broken, _) if agent == 0 => Some(Status::Stopped),
            (ListedStatus::Broken, Some(_)) => {
                let reached = UnixStream::connect(folder.join("ha.sock")).await;
                reached.is_err_and(|refused| refused.kind() == ErrorKind::ConnectionRefused).then_some(Status::Stopped)
            }
            (ListedStatus::Running | ListedStatus::Broken | ListedStatus::Unknown, _) => None,
        };
        settled.ok_or_else(|| LimaError::Busy { instance: name.to_owned(), errors })
    }

    pub async fn apply(&self, name: &str, change: &Change, progress: impl FnMut(Requirement)) -> Result<(), LimaError> {
        let encode = |settings: &Map<String, Value>| serde_json::to_vec(settings).map_err(io::Error::from);
        let assignment = |settings: &Map<String, Value>| Ok::<_, io::Error>(format!(r#". += ("{}" | @base64d | from_json)"#, Base64Display::new(&encode(settings)?, &STANDARD)));
        let expression;
        let arguments = match change {
            Change::Unchanged => return Ok(()),
            Change::Start => Self::start_arguments(name).to_vec(),
            Change::Create(template) => {
                let folder = self.folder(name)?;
                let template = encode(template)?;
                existing(fs_err::tokio::remove_dir(folder).await).map(drop)?;
                self.run(&["create", "--name", name, "--tty=false", "-"], &template).await?;
                Self::start_arguments(name).to_vec()
            }
            Change::Edit(settings) => {
                self.run(&["edit", "--tty=false", "--set", &assignment(settings)?, name], &[]).await?;
                Self::start_arguments(name).to_vec()
            }
            Change::Restart(settings) if settings.is_empty() => vec!["restart", "--tty=false", name],
            Change::Restart(settings) => {
                expression = assignment(settings)?;
                vec!["restart", "--tty=false", "--set", &expression, name]
            }
        };
        self.follow(name, &arguments, progress).await
    }

    async fn follow(&self, name: &str, arguments: &[&str], mut progress: impl FnMut(Requirement)) -> Result<(), LimaError> {
        let watching = async {
            let Ok(events) = Process::spawn(&mut self.command(&["watch", "--json", name])) else { return pending().await };
            let mut lines = BufReader::new(events).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                decode::<WatchedEvent>(line.as_bytes()).ok().and_then(|watched| watched.event.status.requirement_progress).into_iter().for_each(&mut progress);
            }
            pending().await
        };
        tokio::select! {
            biased;
            started = self.run(arguments, &[]) => started.map(drop),
            unwatched = watching => unwatched,
        }
    }

    pub async fn provisioning_log(&self, name: &str) -> Result<String, LimaError> {
        let log = self.run(&["shell", "--tty=false", "--workdir", "/", name, "sudo", "tail", "-n", "20", "/var/log/cloud-init-output.log"], &[]).await?;
        Ok(String::from_utf8_lossy_owned(log))
    }

    pub async fn stop(&self, name: &str) -> Result<(), LimaError> { self.run(&["stop", name], &[]).await.map(drop) }

    pub async fn remove(&self, name: &str) -> Result<(), LimaError> { self.run(&["delete", "--force", name], &[]).await.map(drop) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn end_of(log: &Path) -> io::Result<Vec<u8>> {
    let mut file = fs_err::tokio::File::open(log).await?;
    let length = file.metadata().await?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(1 << 16))).await?;
    let mut end = Vec::new();
    file.read_to_end(&mut end).await?;
    Ok(end)
}

pub(crate) fn decode<'data, T: Deserialize<'data>>(bytes: &'data [u8]) -> io::Result<T> {
    let mut json = serde_json::Deserializer::from_slice(bytes);
    let value = serde_path_to_error::deserialize(&mut json).map_err(io::Error::other)?;
    json.end()?;
    Ok(value)
}
