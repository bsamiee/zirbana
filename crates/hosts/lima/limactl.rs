use core::fmt::{self, Display};
use core::iter;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::os::unix::net::SocketAddr;
use std::path::{self, Path, PathBuf};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Deserializer, Value};
use tokio::process::Command;
use zirbana_filesystem::{Artifact, Download, DownloadError, existing};
use zirbana_terminal::process::{CommandError, Process, line};

use crate::template::{Allocation, Driver};

// --- [VALUES] --------------------------------------------------------------------------

macro_rules! release {
    ($platform:literal, $sha256:literal) => {
        Some(Download { url: concat!("https://github.com/lima-vm/lima/releases/download/v2.3.2/lima-2.3.2-", $platform, ".tar.gz"), sha256: hex_literal::hex!($sha256) })
    };
}

const WITHOUT_TEMPLATES: (&str, &str) = ("LIMA_TEMPLATES_PATH", "/nonexistent");

// --- [TYPES] ---------------------------------------------------------------------------

// --- [FAILURES]

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LimaError {
    #[error("Lima publishes no release for this platform")]
    UnsupportedPlatform,
    #[error("Lima is not installed at `{}`", program.display())]
    NotInstalled { program: PathBuf },
    #[error("paths of sockets in `{}` would be too long for this system", directory.display())]
    PathTooLong { directory: PathBuf, source: io::Error },
    #[error("Lima instance `{instance}` is starting or stopping, or its host agent does not answer{}", causes(errors))]
    Busy { instance: String, errors: Vec<String> },
    #[error("Lima instance `{instance}` changed after this change was planned")]
    Changed { instance: String },
    #[error("Lima cannot use instance `{instance}`{}", causes(errors))]
    Invalid { instance: String, errors: Vec<String> },
    #[error("Lima instance `{instance}` is not running")]
    NotRunning { instance: String },
    #[error("Lima instance `{instance}` was created with `{setting}` {current}, which Lima cannot change")]
    Immutable { instance: String, setting: String, current: Value },
    #[error("Lima keeps disk `{disk}`, as an instance refers to it")]
    DiskInUse { disk: String },
    #[error("could not decode `{subject}`")]
    Decode { subject: String, source: io::Error },
    #[error(transparent)]
    Download(#[from] DownloadError),
    #[error(transparent)]
    Command(#[from] CommandError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl LimaError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Io(source) => source.kind(),
            Self::Download(source) => source.kind(),
            Self::Command(source) => source.kind(),
            Self::Busy { .. } | Self::Changed { .. } | Self::NotRunning { .. } => ErrorKind::ResourceBusy,
            Self::DiskInUse { .. } | Self::Immutable { .. } | Self::PathTooLong { .. } => ErrorKind::InvalidInput,
            Self::Invalid { .. } => ErrorKind::InvalidData,
            Self::NotInstalled { .. } => ErrorKind::NotFound,
            Self::UnsupportedPlatform => ErrorKind::Unsupported,
            Self::Decode { .. } => ErrorKind::Other,
        }
    }
}

#[derive(Deserialize)]
struct LogEntry {
    msg: String,
    error: Option<String>,
}

// --- [CAPABILITIES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Capabilities {
    pub version: String,
    #[serde(rename = "limaHome")]
    pub home: PathBuf,
    #[serde(rename = "vmTypes")]
    pub drivers: BTreeSet<Driver>,
    #[serde(rename = "defaultTemplate")]
    pub allocation: Allocation,
}

// --- [PROGRAM]

#[derive(Debug, Clone)]
pub struct Lima {
    program: PathBuf,
    home: Option<PathBuf>,
    search_path: Option<OsString>,
}

impl Lima {
    pub const PROGRAM: &str = "bin/limactl";

    pub const RELEASE: Option<Download<'static>> = cfg_select! {
        all(target_os = "linux", target_arch = "aarch64") => release!("Linux-aarch64", "18cd5294b3433342c7063e953c3480f1cfbad1d623da190e4a6efacf8e8acac0"),
        all(target_os = "linux", target_arch = "x86_64") => release!("Linux-x86_64", "3abeb717581deae347d8ef0ae3e27483ece12b21416000774f6865008dafe399"),
        all(target_os = "macos", target_arch = "aarch64") => release!("Darwin-arm64", "40fcf4757d218735382c25ac69b82eb6cff87e85f55eb476352372080d92cf51"),
        all(target_os = "macos", target_arch = "x86_64") => release!("Darwin-x86_64", "ee8fdd7001c04ae27056b212cef451a5453fa9533858a2d74773dc8a179f9f6f"),
        _ => None,
    };

    pub fn new(program: &Path) -> io::Result<Self> {
        let program = match program.components().count() {
            1 => program.to_owned(),
            _ => path::absolute(program)?,
        };
        Ok(Self { program, home: None, search_path: None })
    }

    pub fn with_home(self, home: &Path) -> io::Result<Self> { Ok(Self { home: Some(path::absolute(home)?), ..self }) }

    #[must_use]
    pub fn with_search_path(self, path: OsString) -> Self { Self { search_path: Some(path), ..self } }

    // --- [INSTALLATION]

    pub async fn is_installed(root: &Path) -> Result<bool, LimaError> {
        let release = Self::RELEASE.ok_or(LimaError::UnsupportedPlatform)?;
        Ok(release.is_installed(Artifact::Archive { root: root.into(), executable: Self::PROGRAM.into() }).await?)
    }

    pub async fn install(root: &Path) -> Result<(), LimaError> {
        let release = Self::RELEASE.ok_or(LimaError::UnsupportedPlatform)?;
        Ok(release.install(Artifact::Archive { root: root.into(), executable: Self::PROGRAM.into() }).await?)
    }

    pub async fn capabilities(&self) -> Result<Capabilities, LimaError> { decode(&self.run(&["info"], &[]).await?).map_err(undecodable("limactl info")) }

    pub async fn directory(&self, name: &str) -> Result<PathBuf, LimaError> {
        const LONGEST_SOCKET: &str = "ssh.sock.1234567890123456";
        let home = match &self.home {
            Some(home) => existing(fs_err::tokio::canonicalize(home).await)?.unwrap_or_else(|| home.clone()),
            None => self.capabilities().await?.home,
        };
        let directory = home.join(name);
        match SocketAddr::from_pathname(directory.join(LONGEST_SOCKET)) {
            Ok(_) => Ok(directory),
            Err(source) => Err(LimaError::PathTooLong { directory, source }),
        }
    }

    // --- [COMMANDS]

    #[must_use]
    pub fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(&self.program);
        command.args(arguments).current_dir("/");
        command.envs(self.home.as_deref().map(|home| ("LIMA_HOME", home))).envs(self.search_path.as_deref().map(|path| ("PATH", path)));
        command
    }

    #[must_use]
    pub fn start_command(&self, name: &str) -> Command {
        let mut command = self.command(&["start", "--tty=false", name]);
        command.envs([WITHOUT_TEMPLATES]);
        command
    }

    #[must_use]
    pub fn shell(&self, name: &str, arguments: &[&str]) -> Command {
        let mut command = self.command(&["shell", "--tty=false", "--workdir", "/", name, "--"]);
        command.args(arguments);
        command
    }

    pub(crate) async fn run(&self, arguments: &[&str], input: &[u8]) -> Result<Vec<u8>, LimaError> { self.complete(self.command(arguments), input).await }

    pub(crate) async fn complete(&self, mut command: Command, input: &[u8]) -> Result<Vec<u8>, LimaError> {
        let operation = line(iter::chain([command.as_std().get_program()], command.as_std().get_args().next()));
        let process = existing(Process::spawn(command.args(["--log-level", "error", "--log-format", "json"])))?.ok_or_else(|| LimaError::NotInstalled { program: self.program.clone() })?;
        let ended = process.output(input).await?.success(|| operation);
        ended.map_err(|refused| LimaError::Command(CommandError { diagnostic: messages(&refused.diagnostic), ..refused }))
    }

    pub(crate) async fn lines<Item: DeserializeOwned>(&self, arguments: &[&str]) -> Result<Vec<Item>, LimaError> {
        let printed = self.run(arguments, &[]).await?;
        let lines = printed.split(|&byte| byte == b'\n').filter(|line| !line.is_empty());
        lines.map(decode::<Item>).collect::<Result<_, _>>().map_err(undecodable(&line(iter::chain(["limactl"], arguments.first().copied()))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn decode<T: DeserializeOwned>(json: &[u8]) -> io::Result<T> { serde_path_to_error::deserialize(&mut Deserializer::from_slice(json)).map_err(io::Error::other) }

pub(crate) fn undecodable(subject: &str) -> impl FnOnce(io::Error) -> LimaError { move |source| LimaError::Decode { subject: subject.to_owned(), source } }

fn causes(errors: &[String]) -> impl Display { fmt::from_fn(move |out| errors.iter().try_for_each(|error| write!(out, ": {error}"))) }

fn messages(logged: &str) -> String {
    let message = |entry: &str| match decode(entry.as_bytes()) {
        Ok(LogEntry { msg, error: Some(error) }) => format!("{msg}: {error}"),
        Ok(LogEntry { msg, error: None }) => msg,
        Err(_) => entry.to_owned(),
    };
    logged.lines().map(message).collect::<Vec<_>>().join("\n")
}
