use core::pin::{Pin, pin};
use core::{fmt, future::ready, time::Duration};
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::ExitStatusExt;

use rustix::process::{Pid, getpgid, getpgrp};
use shlex::bytes::Quoter;
use tokio::io::AsyncWrite;
use tokio::process::{Child, Command};
use tokio::time::timeout;

use crate::capture::Capture;
use crate::errors::{TerminalError, during};

// --- [MODULES] -------------------------------------------------------------------------

mod foreground;
mod pipes;

cfg_select! {
    target_os = "linux" => {
        mod supervisor;
        use self::supervisor::Supervisor;
    }
    _ => {
        mod watchdog;
        use self::watchdog::Supervisor;
    }
}

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RESULTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(rename_all = "lowercase"))]
pub enum ExitStatus {
    #[display("exited {_0}")]
    Exited(u32),
    #[display("ended by signal {_0}")]
    Signalled(i32),
}

impl From<std::process::ExitStatus> for ExitStatus {
    fn from(ended: std::process::ExitStatus) -> Self { ended.signal().map_or_else(|| Self::Exited(ended.code().unwrap_or_default().cast_unsigned()), Self::Signalled) }
}

impl From<ExitStatus> for std::process::ExitCode {
    fn from(status: ExitStatus) -> Self {
        match status {
            ExitStatus::Exited(code) => u8::try_from(code).ok(),
            ExitStatus::Signalled(signal) => u8::try_from(signal).ok().and_then(|signal| 128_u8.checked_add(signal)),
        }
        .map_or(Self::FAILURE, Self::from)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl CommandOutput {
    pub fn success(self, command: impl FnOnce() -> String) -> Result<Vec<u8>, CommandError> {
        match self.status {
            ExitStatus::Exited(0) => Ok(self.stdout),
            status => {
                let mut diagnostic = Capture::default();
                [self.stderr, self.stdout].iter().map(|stream| stream.trim_ascii_end()).find(|text| !text.is_empty()).into_iter().for_each(|text| diagnostic.push(text));
                Err(CommandError { command: command(), status, diagnostic: String::from_utf8_lossy_owned(diagnostic.finish().into()) })
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{command}` {status}{}{diagnostic}", if diagnostic.is_empty() { "" } else { ": " })]
pub struct CommandError {
    pub command: String,
    pub status: ExitStatus,
    pub diagnostic: String,
}

impl CommandError {
    #[must_use]
    pub const fn kind(&self) -> ErrorKind {
        match self.status {
            ExitStatus::Exited(126) => ErrorKind::PermissionDenied,
            ExitStatus::Exited(127) => ErrorKind::NotFound,
            ExitStatus::Exited(_) | ExitStatus::Signalled(_) => ErrorKind::Other,
        }
    }
}

// --- [LAUNCHES]

#[derive(derive_more::Debug)]
pub enum Streams<'caller> {
    Inherited,
    #[debug("Copied")]
    Copied {
        input: Option<&'caller [u8]>,
        stdout: &'caller mut (dyn AsyncWrite + Unpin),
        stderr: &'caller mut (dyn AsyncWrite + Unpin),
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sender {
    Terminal,
    Process,
}

impl Sender {
    fn has_reached(self, program: Pid) -> bool { self == Self::Terminal && getpgid(Some(program)) == Ok(getpgrp()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COMMANDS]

pub async fn run<Stop>(command: Command, streams: Streams<'_>, grace: Duration, stopped: impl Future<Output = Stop>) -> Result<Result<ExitStatus, Stop>, TerminalError> {
    let mut stopped = pin!(stopped);
    tokio::select! {
        biased;
        reason = &mut stopped => return Ok(Err(reason)),
        () = ready(()) => (),
    }
    match streams {
        Streams::Inherited => foreground::run(command, grace, stopped).await,
        Streams::Copied { input, stdout, stderr } => pipes::run(command, input, (stdout, stderr), grace, stopped).await.map_err(during("run the command")),
    }
}

async fn supervise<Stop>(
    command: Command,
    grace: Duration,
    stopped: Pin<&mut impl Future<Output = Stop>>,
    attend: impl AsyncFnOnce(&mut Child, &Supervisor) -> io::Result<ExitStatus>,
) -> io::Result<Result<ExitStatus, Stop>> {
    let (mut program, supervisor) = Supervisor::spawn(command, grace)?;
    let ended = {
        let mut running = pin!(attend(&mut program, &supervisor));
        tokio::select! {
            biased;
            reason = stopped => {
                supervisor.terminate();
                timeout(grace, running).await.map_or(Ok(()), |ended| ended.map(drop)).map(|()| Err(reason))
            }
            ended = &mut running => ended.map(Ok),
        }
    };
    let ended = ended.inspect_err(|_| supervisor.kill());
    let finished = supervisor.finish(program).await;
    ended.and_then(|outcome| finished.map(|()| outcome))
}

#[must_use]
pub fn line(words: impl IntoIterator<Item: AsRef<OsStr>>) -> String {
    let words = words.into_iter().collect::<Vec<_>>();
    let quoted = Quoter::new().allow_nul(true).join(words.iter().map(|word| word.as_ref().as_encoded_bytes()));
    String::from_utf8_lossy_owned(quoted.unwrap_or_default())
}

pub fn with_group(group: &str, path: Option<&OsStr>, invocation: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<std::process::Command, shlex::QuoteError> {
    const LINE: &str = "GROUP_COMMAND";
    let words = invocation.into_iter().collect::<Vec<_>>();
    let search = match path {
        Some(path) => [b"PATH=".as_slice(), &shlex::bytes::try_quote(path.as_bytes())?, b" exec "].concat(),
        None => b"unset PATH; exec ".to_vec(),
    };
    let line = [format!("unset {LINE}; ").as_bytes(), &search, &shlex::bytes::try_join(words.iter().map(|word| word.as_ref().as_bytes()))?].concat();
    let mut command = std::process::Command::new("sg");
    command.args([group, "-c", &format!("exec /bin/sh -c 'eval \"${LINE}\"'")]).env(LINE, OsString::from_vec(line));
    Ok(command)
}

fn spawn(command: &mut Command) -> io::Result<Child> {
    command.spawn().map_err(|source| {
        let (program, folder) = (command.as_std().get_program().display(), command.as_std().get_current_dir());
        let within = fmt::from_fn(|out| folder.map_or(Ok(()), |folder| write!(out, " in `{}`", folder.display())));
        io::Error::new(source.kind(), format!("could not start `{program}`{within}: {source}"))
    })
}

fn pid(child: &Child) -> Option<Pid> { child.id().and_then(|id| Pid::from_raw(id.cast_signed())) }

// --- [PIPES]

#[must_use]
pub fn is_closed(source: &io::Error) -> bool { matches!(source.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::NotConnected) }

pub fn ignore_closed(written: io::Result<()>) -> io::Result<()> { written.or_else(|source| is_closed(&source).ok_or(source)) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::pipes::Process;
