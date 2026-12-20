use core::mem::DropGuard;
use core::pin::pin;
use core::time::Duration;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;

use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, copy};
use tokio::process::{Child, ChildStdin, Command};
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Termination {
    Exited(u8),
    Signalled(Signal),
}

impl From<Termination> for std::process::ExitCode {
    fn from(status: Termination) -> Self {
        match status {
            Termination::Exited(code) => Self::from(code),
            Termination::Signalled(signal) => u8::try_from(128 + signal.as_raw()).map_or(Self::FAILURE, Self::from),
        }
    }
}

#[derive(Debug)]
pub struct CapturedExit<I> {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub input_error: Option<io::Error>,
    pub stdout_error: Option<io::Error>,
    pub stderr_error: Option<io::Error>,
    pub wait_error: Option<io::Error>,
    pub interruption: Option<I>,
}

impl<I> CapturedExit<I> {
    #[must_use]
    pub const fn new(code: Option<i32>, interruption: Option<I>) -> Self { Self { code, signal: None, input_error: None, stdout_error: None, stderr_error: None, wait_error: None, interruption } }
}

#[derive(Debug)]
pub struct Group {
    cleanup: Option<DropGuard<Pid, fn(Pid)>>,
    child: Child,
}

impl Group {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let child = command.process_group(0).kill_on_drop(true).spawn()?;
        let id = child.id().and_then(|pid| Pid::from_raw(pid.cast_signed())).ok_or_else(|| io::Error::other("the command has no process group"))?;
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
    ) -> io::Result<CapturedExit<I>> {
        let mut interrupted = pin!(interrupted);
        let mut group = tokio::select! {
            biased;
            reason = &mut interrupted => return Ok(CapturedExit::new(None, Some(reason))),
            group = async {
                Self::spawn(command.stdin(input.map_or_else(Stdio::null, |_| Stdio::piped())).stdout(Stdio::piped()).stderr(Stdio::piped()))
            } => group?,
        };
        let id = group.child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or(io::ErrorKind::NotConnected)?;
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
                                let mut capture = CapturedExit::new(None, Some(reason));
                                capture.wait_error = signal_error.or_else(|| Some(io::Error::new(io::ErrorKind::TimedOut, deadline)));
                                return Ok(capture);
                            }
                        }
                    }
                }
            }
        };
        let (code, signal, wait_error) = match status {
            Ok(status) => (status.code(), status.signal(), signal_error),
            Err(error) => (None, None, Some(error)),
        };
        Ok(CapturedExit { code, signal, input_error: fed.err(), stdout_error: output.err(), stderr_error: diagnostics.err(), wait_error, interruption })
    }
}

async fn feed(input: Option<(ChildStdin, &[u8])>, exited: &CancellationToken) -> io::Result<()> {
    let Some((mut pipe, mut remaining)) = input else { return Ok(()) };
    tokio::select! {
        biased;
        result = async { pipe.write_all_buf(&mut remaining).await?; pipe.shutdown().await } => result,
        () = exited.cancelled() => remaining.is_empty().then_some(()).ok_or_else(|| {
            io::Error::new(io::ErrorKind::BrokenPipe, format!("{} input bytes remained after the command exited", remaining.len()))
        }),
    }
}

async fn drain(mut reader: impl AsyncRead + Unpin, mut output: impl AsyncWrite + Unpin, closed: &CancellationToken) -> io::Result<()> {
    tokio::select! {
        biased;
        result = copy(&mut reader, &mut output) => result.map(drop),
        () = closed.cancelled() => Err(io::Error::new(io::ErrorKind::TimedOut, "output stayed open after the command exited")),
    }
}

fn kill(group: Pid) { drop(stop(group, Signal::KILL)); }

fn stop(group: Pid, signal: Signal) -> io::Result<()> {
    match kill_process_group(group, signal) {
        Ok(()) | Err(Errno::SRCH) => Ok(()),
        Err(error) => Err(error.into()),
    }
}
