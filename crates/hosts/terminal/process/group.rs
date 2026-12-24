use core::mem::DropGuard;
use core::pin::pin;
use core::time::Duration;
use std::io;
use std::process::Stdio;

use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, copy};
use tokio::process::{Child, ChildStdin, Command};
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

use super::ExitStatus;

// --- [TYPES] ---------------------------------------------------------------------------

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
