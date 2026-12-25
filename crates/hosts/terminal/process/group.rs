use core::future::ready;
use core::pin::{Pin, pin};
use core::task::{Context, Poll};
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::os::fd::AsFd;
use std::path::Path;
use std::process::Stdio;

use rustix::io::{Errno, ioctl_fionread, read, retry_on_intr};
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf, copy};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{ExitStatus, converse, start};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Group {
    pub(super) child: Child,
    exited: CancellationToken,
    is_elevated: bool,
}

impl Drop for Group {
    fn drop(&mut self) { self.signal(Signal::KILL).unwrap_or_else(|error| tracing::warn!(%error, "could not stop a command")); }
}

impl Group {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let child = start(command.process_group(0))?;
        Ok(Self { child, exited: CancellationToken::new(), is_elevated: Path::new(command.as_std().get_program()).ends_with("sudo") })
    }

    pub(super) fn piped(command: &mut Command) -> io::Result<(Self, Pipe<ChildStdout>, Pipe<ChildStderr>)> {
        let mut group = Self::spawn(command.stdout(Stdio::piped()).stderr(Stdio::piped()))?;
        let (stdout, stderr) = group.child.stdout.take().zip(group.child.stderr.take()).ok_or(ErrorKind::NotConnected)?;
        let exited = group.exited.clone();
        Ok((group, Pipe { reader: stdout, exited: exited.clone(), queued: None }, Pipe { reader: stderr, exited, queued: None }))
    }

    pub async fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
        let status = self.child.wait().await;
        self.exited.cancel();
        status
    }

    pub async fn capture<Reason>(
        command: &mut Command,
        input: Option<&[u8]>,
        (mut stdout, mut stderr): (impl AsyncWrite + Unpin, impl AsyncWrite + Unpin),
        grace: Duration,
        interrupted: impl Future<Output = Reason>,
    ) -> io::Result<Result<ExitStatus, Reason>> {
        let mut interrupted = pin!(interrupted);
        tokio::select! {
            biased;
            reason = &mut interrupted => return Ok(Err(reason)),
            () = ready(()) => (),
        }
        let (mut group, mut output, mut errors) = Self::piped(command.stdin(input.map_or_else(Stdio::null, |_| Stdio::piped())))?;
        let (mut stdin, mut group) = (group.child.stdin.take(), group);
        let receiving = async {
            let (printed, reported) = tokio::join!(async move { copy(&mut output, &mut stdout).await }, async move { copy(&mut errors, &mut stderr).await });
            printed.and(reported).map(drop)
        };
        let mut relaying = pin!(converse(input.unwrap_or_default(), &mut stdin, receiving));
        tokio::select! {
            biased;
            reason = interrupted => {
                let asked = group.signal(Signal::TERM);
                let ending = async {
                    relaying.await?;
                    group.wait().await.map(drop)
                };
                timeout(grace, ending).await.unwrap_or(asked).map(|()| Err(reason))
            }
            (status, relayed) = async { tokio::join!(biased; group.wait(), &mut relaying) } => relayed.and(status).map(|status| Ok(status.into())),
        }
    }

    fn signal(&self, signal: Signal) -> io::Result<()> {
        match self.child.id().and_then(|leader| Pid::from_raw(leader.cast_signed())) {
            None => Ok(()),
            Some(group) if self.is_elevated => {
                let mut sending = std::process::Command::new("sudo");
                sending.args(["-n", "kill", &format!("-{}", signal.as_raw()), "--", &format!("-{group}")]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
                sending.status()?.success().ok_or_else(|| ErrorKind::PermissionDenied.into())
            }
            Some(group) => match kill_process_group(group, signal) {
                Err(Errno::SRCH) => Ok(()),
                sent => sent.map_err(Into::into),
            },
        }
    }
}

#[derive(Debug)]
pub(super) struct Pipe<Reader> {
    reader: Reader,
    exited: CancellationToken,
    queued: Option<usize>,
}

impl<Reader: AsyncRead + AsFd + Unpin> AsyncRead for Pipe<Reader> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, target: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let Self { reader, exited, queued } = &mut *self;
        if !exited.is_cancelled() {
            return Pin::new(reader).poll_read(cx, target);
        }
        let left = queued.map_or_else(|| ioctl_fionread(&*reader).map(|bytes| usize::try_from(bytes).unwrap_or(usize::MAX)), Ok)?;
        let length = retry_on_intr(|| read(&*reader, &mut *target.initialize_unfilled_to(left.min(target.remaining()))))?;
        target.advance(length);
        *queued = Some(left - length);
        Poll::Ready(Ok(()))
    }
}
