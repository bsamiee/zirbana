use core::future::ready;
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
    pub(super) child: Child,
    running: Option<Pid>,
    is_elevated: bool,
}

impl Drop for Group {
    fn drop(&mut self) {
        if let Some(group) = self.running.filter(|_| self.is_elevated) {
            let stopped = std::process::Command::new("sudo").args(["-n", "kill", "-KILL", "--", &format!("-{group}")]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
            stopped.map_or_else(|error| tracing::warn!(%error, "could not stop a command run through sudo"), drop);
        }
        drop(signal(self.running, Signal::KILL));
    }
}

impl Group {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let child = command.process_group(0).kill_on_drop(true).spawn()?;
        let running = child.id().and_then(|pid| Pid::from_raw(pid.cast_signed()));
        Ok(Self { child, running, is_elevated: command.as_std().get_program() == "sudo" })
    }

    pub async fn wait(&mut self) -> io::Result<std::process::ExitStatus> { self.child.wait().await.inspect(|_| self.running = None) }

    pub async fn capture<I>(
        command: &mut Command,
        input: Option<&[u8]>,
        (out, err): (impl AsyncWrite + Unpin, impl AsyncWrite + Unpin),
        grace: Duration,
        interrupted: impl Future<Output = I>,
    ) -> io::Result<Output<I>> {
        let mut interrupted = pin!(interrupted);
        tokio::select! {
            biased;
            reason = &mut interrupted => return Ok(Output::new(None, Some(reason))),
            () = ready(()) => (),
        }
        let mut group = Self::spawn(command.stdin(input.map_or_else(Stdio::null, |_| Stdio::piped())).stdout(Stdio::piped()).stderr(Stdio::piped()))?;
        let (running, stdin, stdout, stderr) = (group.running, group.child.stdin.take().zip(input), group.child.stdout.take(), group.child.stderr.take());
        let (exited, closed) = (CancellationToken::new(), CancellationToken::new());
        let mut captured = Output::new(None, None);
        let mut work = pin!(async {
            let waiting = async {
                let _exited = exited.drop_guard_ref();
                group.wait().await
            };
            tokio::join!(waiting, feed(stdin, &exited), drain(stdout, out, &closed), drain(stderr, err, &closed))
        });
        let ending = async {
            tokio::select! {
                biased;
                () = exited.cancelled() => sleep(grace).await,
                reason = interrupted => {
                    captured.interruption = Some(reason);
                    for sent in [Signal::TERM, Signal::KILL] {
                        captured.wait_error = signal(running, sent).err().or(captured.wait_error.take());
                        sleep(grace).await;
                    }
                }
            }
            closed.cancel();
        };
        let done = tokio::select! {
            biased;
            done = &mut work => Ok(done),
            () = ending => timeout(grace, work).await,
        };
        match done {
            Ok((status, fed, output, diagnostics)) => {
                (captured.input_error, captured.stdout_error, captured.stderr_error) = (fed.err(), output.err(), diagnostics.err());
                match status {
                    Ok(status) => captured.status = Some(status.into()),
                    Err(error) => captured.wait_error = Some(error),
                }
            }
            Err(deadline) => captured.wait_error = captured.wait_error.or_else(|| Some(io::Error::new(io::ErrorKind::TimedOut, deadline))),
        }
        Ok(captured)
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

async fn drain(reader: Option<impl AsyncRead + Unpin>, mut output: impl AsyncWrite + Unpin, closed: &CancellationToken) -> io::Result<()> {
    let mut reader = reader.ok_or(io::ErrorKind::NotConnected)?;
    let copied = closed.run_until_cancelled(copy(&mut reader, &mut output)).await;
    copied.ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "output stayed open after the command exited"))?.map(drop)
}

fn signal(group: Option<Pid>, signal: Signal) -> io::Result<()> {
    match group.map_or(Ok(()), |group| kill_process_group(group, signal)) {
        Ok(()) | Err(Errno::SRCH) => Ok(()),
        Err(error) => Err(error.into()),
    }
}
