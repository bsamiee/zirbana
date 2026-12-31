use core::fmt::Display;
use core::mem::DropGuard;
use core::pin::{Pin, pin};
use core::{future::ready, time::Duration};
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::{os::unix::process::ExitStatusExt, process::Stdio};

use rustix::fs::{Mode, OFlags, open};
use rustix::io::Errno;
use rustix::process::{Signal, getpgrp, getpid, getsid};
use rustix::termios::tcgetpgrp;
use shlex::bytes::Quoter;
use tokio::io::sink;
use tokio::process::{Child, Command};
use tokio::signal::unix::SignalKind;
use tokio::time::timeout;

use self::pipes::{receive, relay_input_until};
use self::supervisor::{Reach, Supervisor};
use crate::capture::Capture;
use crate::console::Console;
use crate::raw_mode::{Terminal, log_restore_failure};
use crate::signals::{Signals, disposition};
use crate::{TerminalError, during};

// --- [MODULES] -------------------------------------------------------------------------

mod pipes;
mod supervisor;

// --- [TYPES] ---------------------------------------------------------------------------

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
    pub fn success(self, command: impl Display) -> Result<Vec<u8>, CommandError> {
        match self.status {
            ExitStatus::Exited(0) => Ok(self.stdout),
            status => {
                let mut diagnostic = Capture::default();
                [self.stderr, self.stdout].iter().map(|stream| stream.trim_ascii_end()).find(|text| !text.is_empty()).into_iter().for_each(|text| diagnostic.push(text));
                Err(CommandError { command: command.to_string(), status, diagnostic: String::from_utf8_lossy_owned(diagnostic.finish().into()) })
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

impl From<CommandError> for io::Error {
    fn from(refused: CommandError) -> Self { Self::new(refused.kind(), refused) }
}

impl CommandError {
    pub const fn kind(&self) -> ErrorKind {
        match self.status {
            ExitStatus::Exited(126) => ErrorKind::PermissionDenied,
            ExitStatus::Exited(127) => ErrorKind::NotFound,
            ExitStatus::Exited(_) | ExitStatus::Signalled(_) => ErrorKind::Other,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COMMANDS]

pub async fn run<Stop>(mut command: Command, console: Option<Console<'_>>, grace: Duration, stopped: impl Future<Output = Stop>) -> Result<Result<ExitStatus, Stop>, TerminalError> {
    let mut stopped = pin!(stopped);
    tokio::select! {
        biased;
        reason = &mut stopped => return Ok(Err(reason)),
        () = ready(()) => (),
    }
    let Some(Console { input, stdout, stderr, .. }) = console else { return run_in_foreground(command, grace, stopped).await };
    let [stdout, stderr] = [stdout, stderr].map(|stream| stream.unwrap_or_else(|| Box::new(sink())));
    command.process_group(0).stdin(input.as_ref().map_or_else(Stdio::null, |_| Stdio::piped())).stdout(Stdio::piped()).stderr(Stdio::piped());
    let attend = async |program: &mut Child, supervisor: &Supervisor| {
        let sent = input.zip(program.stdin.take());
        relay_input_until(sent, receive(program, supervisor, stdout, stderr)).await
    };
    supervise(command, grace, stopped, attend).await.map_err(during("run the command"))
}

async fn run_in_foreground<Stop>(command: Command, grace: Duration, stopped: Pin<&mut impl Future<Output = Stop>>) -> Result<Result<ExitStatus, Stop>, TerminalError> {
    let hangup = (disposition(SignalKind::hangup(), None).map_err(during("read the hangup signal disposition"))? != libc::SIG_IGN).then(SignalKind::hangup);
    let mut signals = Signals::listen([SignalKind::terminate(), SignalKind::interrupt(), SignalKind::quit()].into_iter().chain(hangup))?;
    let controlling = open("/dev/tty", OFlags::RDONLY | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty()).ok();
    let (stdin, stdout, stderr) = (io::stdin(), io::stdout(), io::stderr());
    let terminal = [stdout.as_fd(), stderr.as_fd(), stdin.as_fd()].into_iter().find_map(|fd| Terminal::open(fd, fd).transpose()).transpose()?;
    let recovering = DropGuard::new(terminal, |terminal| terminal.iter().for_each(|terminal| terminal.reset().unwrap_or_else(log_restore_failure)));
    let attend = async |program: &mut Child, supervisor: &Supervisor| loop {
        tokio::select! {
            biased;
            status = supervisor.wait(program) => break status,
            kind = &mut signals => Signal::from_named_raw(kind.as_raw_value()).into_iter().for_each(|signal| supervisor.forward(signal, is_typed(kind, controlling.as_ref()))),
        }
    };
    let ended = supervise(command, grace, stopped, attend).await.map_err(during("run the command"))?;
    match ended {
        Ok(ExitStatus::Exited(_)) => drop(DropGuard::dismiss(recovering)),
        Ok(ExitStatus::Signalled(_)) | Err(_) => drop(recovering),
    }
    Ok(ended)
}

fn is_typed(kind: SignalKind, controlling: Option<&OwnedFd>) -> bool {
    match controlling.map(tcgetpgrp) {
        Some(Ok(foreground)) => foreground == getpgrp() && [SignalKind::interrupt(), SignalKind::quit()].contains(&kind),
        Some(Err(Errno::IO)) => kind == SignalKind::hangup() && getsid(None) != Ok(getpid()),
        Some(Err(_)) | None => false,
    }
}

async fn supervise<Stop>(
    command: Command,
    grace: Duration,
    stopped: Pin<&mut impl Future<Output = Stop>>,
    attend: impl AsyncFnOnce(&mut Child, &Supervisor) -> io::Result<ExitStatus>,
) -> io::Result<Result<ExitStatus, Stop>> {
    let (mut program, supervisor) = Supervisor::spawn(command, Reach::Descendants { grace })?;
    let ended = {
        let mut running = pin!(attend(&mut program, &supervisor));
        tokio::select! {
            biased;
            reason = stopped => {
                supervisor.stop();
                timeout(grace, running).await.map_or(Ok(()), |ended| ended.map(drop)).map(|()| Err(reason))
            }
            ended = &mut running => ended.map(Ok),
        }
    };
    drop(supervisor);
    let finished = program.wait().await;
    ended.and_then(|outcome| finished.map(|_| outcome))
}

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

// --- [PIPES]

pub fn is_closed(source: &io::Error) -> bool { matches!(source.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::NotConnected) }

pub fn ignore_closed(written: io::Result<()>) -> io::Result<()> { written.or_else(|source| is_closed(&source).ok_or(source)) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::pipes::Process;
