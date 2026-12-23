use core::future::poll_fn;
use core::mem::DropGuard;
use core::pin::pin;
use core::task::Poll;
use core::time::Duration;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;

use rustix::fs::{Mode, OFlags, open};
use rustix::io::{Errno, retry_on_intr};
use rustix::process::{Pid, Resource, Rlimit, Signal, getpgid, getrlimit, kill_process, kill_process_group, setrlimit, setsid};
use rustix::termios::tcgetpgrp;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, copy};
use tokio::process::{Child, ChildStdin, Command};
use tokio::signal::unix::{self, SignalKind};
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

use crate::errors::{Operation, TerminalError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitStatus {
    Exited(u8),
    Signalled(i32),
}

impl From<std::process::ExitStatus> for ExitStatus {
    fn from(ended: std::process::ExitStatus) -> Self {
        let [code, ..] = ended.code().unwrap_or_default().to_le_bytes();
        ended.signal().map_or(Self::Exited(code), Self::Signalled)
    }
}

impl From<ExitStatus> for std::process::ExitCode {
    fn from(status: ExitStatus) -> Self {
        match status {
            ExitStatus::Exited(code) => Self::from(code),
            ExitStatus::Signalled(signal) => u8::try_from(signal).ok().and_then(|signal| 128_u8.checked_add(signal)).map_or(Self::FAILURE, Self::from),
        }
    }
}

#[derive(Debug)]
pub struct Output<I> {
    pub status: Option<ExitStatus>,
    pub input_error: Option<io::Error>,
    pub stdout_error: Option<io::Error>,
    pub stderr_error: Option<io::Error>,
    pub wait_error: Option<io::Error>,
    pub interruption: Option<I>,
}

impl<I> Output<I> {
    #[must_use]
    pub const fn new(status: Option<ExitStatus>, interruption: Option<I>) -> Self { Self { status, input_error: None, stdout_error: None, stderr_error: None, wait_error: None, interruption } }
}

#[derive(Debug)]
pub struct Group {
    cleanup: Option<DropGuard<Pid, fn(Pid)>>,
    child: Child,
}

impl Group {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let child = command.process_group(0).kill_on_drop(true).spawn()?;
        let id = child.id().and_then(|pid| i32::try_from(pid).ok()).and_then(Pid::from_raw).ok_or_else(|| io::Error::other("the command has no process group"))?;
        Ok(Self { cleanup: Some(DropGuard::new(id, kill)), child })
    }

    pub async fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
        let status = self.child.wait().await?;
        let _dismissed = self.cleanup.take().map(DropGuard::dismiss);
        Ok(status)
    }

    pub async fn capture<I>(
        command: &mut Command,
        input: Option<&[u8]>,
        (out, err): (impl AsyncWrite + Unpin, impl AsyncWrite + Unpin),
        grace: Duration,
        interrupted: impl Future<Output = I>,
    ) -> io::Result<Output<I>> {
        let mut interrupted = pin!(interrupted);
        let mut group = tokio::select! {
            biased;
            reason = &mut interrupted => return Ok(Output::new(None, Some(reason))),
            group = async {
                Self::spawn(command.stdin(input.map_or_else(Stdio::null, |_| Stdio::piped())).stdout(Stdio::piped()).stderr(Stdio::piped()))
            } => group?,
        };
        let id = group.cleanup.as_deref().copied().ok_or(io::ErrorKind::NotConnected)?;
        let stdout_pipe = group.child.stdout.take().ok_or(io::ErrorKind::NotConnected)?;
        let stderr_pipe = group.child.stderr.take().ok_or(io::ErrorKind::NotConnected)?;
        let stdin = group.child.stdin.take().zip(input);
        let exited = CancellationToken::new();
        let closed = CancellationToken::new();
        let mut finished = pin!(async {
            let mut completion = pin!(async {
                tokio::join!(
                    async {
                        let _exited = exited.drop_guard_ref();
                        group.wait().await
                    },
                    feed(stdin, &exited),
                    drain(stdout_pipe, out, &closed),
                    drain(stderr_pipe, err, &closed),
                )
            });
            tokio::select! {
                biased;
                done = &mut completion => done,
                () = async { exited.cancelled().await; sleep(grace).await } => {
                    closed.cancel();
                    completion.await
                }
            }
        });
        let ((status, fed, output, diagnostics), interruption, signal_error) = tokio::select! {
            biased;
            done = &mut finished => (done, None, None),
            reason = &mut interrupted => {
                let terminate = |signal| (!exited.is_cancelled()).then(|| stop(id, signal)).transpose();
                let term = terminate(Signal::TERM);
                match timeout(grace, &mut finished).await {
                    Ok(done) => (done, Some(reason), term.err()),
                    Err(_) => {
                        let signal_error = terminate(Signal::KILL).and(term).err();
                        closed.cancel();
                        match timeout(grace, &mut finished).await {
                            Ok(done) => (done, Some(reason), signal_error),
                            Err(deadline) => {
                                let mut capture = Output::new(None, Some(reason));
                                capture.wait_error = signal_error.or_else(|| Some(io::Error::new(io::ErrorKind::TimedOut, deadline)));
                                return Ok(capture);
                            }
                        }
                    }
                }
            }
        };
        let (status, wait_error) = match status {
            Ok(status) => (Some(status.into()), signal_error),
            Err(error) => (None, Some(error)),
        };
        Ok(Output { status, input_error: fed.err(), stdout_error: output.err(), stderr_error: diagnostics.err(), wait_error, interruption })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CAPTURE]

async fn feed(input: Option<(ChildStdin, &[u8])>, exited: &CancellationToken) -> io::Result<()> {
    let Some((mut pipe, mut remaining)) = input else { return Ok(()) };
    tokio::select! {
        biased;
        () = exited.cancelled() => remaining.is_empty().then_some(()).ok_or_else(|| {
            io::Error::new(io::ErrorKind::BrokenPipe, format!("{} input bytes remained after the command exited", remaining.len()))
        }),
        result = async { pipe.write_all_buf(&mut remaining).await?; pipe.shutdown().await } => result,
    }
}

async fn drain(mut reader: impl AsyncRead + Unpin, mut output: impl AsyncWrite + Unpin, closed: &CancellationToken) -> io::Result<()> {
    tokio::select! {
        biased;
        () = closed.cancelled() => Err(io::Error::new(io::ErrorKind::TimedOut, "output stayed open after the command exited")),
        result = copy(&mut reader, &mut output) => result.map(drop),
    }
}

fn kill(group: Pid) { drop(stop(group, Signal::KILL)); }

fn stop(group: Pid, signal: Signal) -> io::Result<()> {
    match kill_process_group(group, signal) {
        Ok(()) | Err(Errno::SRCH) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

// --- [SIGNALS]

pub fn wait_for_signal<const COUNT: usize>(kinds: [SignalKind; COUNT]) -> Result<impl Future<Output = SignalKind> + Send + 'static, TerminalError> {
    let mut listeners = kinds.into_iter().map(|kind| Ok((kind, listen(kind)?))).collect::<Result<Vec<_>, _>>()?;
    Ok(poll_fn(move |cx| listeners.iter_mut().find_map(|(kind, listener)| listener.poll_recv(cx).is_ready().then_some(*kind)).map_or(Poll::Pending, Poll::Ready)))
}

pub(crate) fn listen(kind: SignalKind) -> Result<unix::Signal, TerminalError> { unix::signal(kind).map_err(|source| Operation::Control("listen for signals").failure(source)) }

pub(crate) fn forward_signal(child: Option<Pid>, signal: Signal) -> Result<(), TerminalError> {
    let foreground = || retry_on_intr(|| open("/dev/tty", OFlags::RDONLY | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty())).and_then(tcgetpgrp);
    let typed = |pid| matches!(signal, Signal::INT | Signal::QUIT | Signal::TSTP) && getpgid(Some(pid)).is_ok_and(|group| foreground() == Ok(group));
    child.filter(|&pid| !typed(pid)).map_or(Ok(()), |pid| match kill_process(pid, signal) {
        Ok(()) | Err(Errno::SRCH) => Ok(()),
        Err(source) => Err(Operation::Control("forward a signal to the command").failure(source)),
    })
}

// --- [DAEMONS]

pub fn detach() -> Result<(), TerminalError> { setsid().map(drop).map_err(|source| Operation::Control("detach the process from its terminal").failure(source)) }

pub fn raise_file_limit() -> Result<(), TerminalError> {
    let failed = |source: io::Error| Operation::Control("raise the open-file limit").failure(source);
    let limit = getrlimit(Resource::Nofile);
    let ceiling = cfg_select! {
        target_os = "macos" => {{
            use sysctl::{Ctl, Sysctl};
            let ceiling = Ctl::new("kern.maxfilesperproc").and_then(|value| value.value()).map_err(|error| failed(io::Error::other(error)))?;
            let ceiling = ceiling
                .as_int()
                .copied()
                .and_then(|ceiling| u64::try_from(ceiling).ok())
                .ok_or_else(|| failed(io::Error::new(io::ErrorKind::InvalidData, "kern.maxfilesperproc returned an invalid descriptor limit")))?;
            Some(limit.maximum.map_or(ceiling, |maximum| maximum.min(ceiling)))
        }},
        _ => limit.maximum,
    };
    match (limit.current, ceiling) {
        (Some(held), Some(target)) if held < target => setrlimit(Resource::Nofile, Rlimit { current: Some(target), ..limit }).map_err(|source| failed(source.into())),
        _ => Ok(()),
    }
}
