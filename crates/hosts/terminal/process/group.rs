use core::pin::{Pin, pin};
use core::task::{Context, Poll};
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::os::fd::AsFd;
use std::path::Path;
use std::process::Stdio;

use rustix::io::{Errno, ioctl_fionread};
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf, Take, copy};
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
    fn drop(&mut self) { Self::signal(self.child.id(), self.is_elevated, Signal::KILL).unwrap_or_else(|error| tracing::warn!(%error, "could not stop a command")); }
}

impl Group {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let child = start(command.process_group(0))?;
        Ok(Self { child, exited: CancellationToken::new(), is_elevated: Path::new(command.as_std().get_program()).ends_with("sudo") })
    }

    pub(super) fn piped(command: &mut Command) -> io::Result<(Self, Pipe<ChildStdout>, Pipe<ChildStderr>)> {
        let mut group = Self::spawn(command.stdout(Stdio::piped()).stderr(Stdio::piped()))?;
        let (stdout, stderr) = group.child.stdout.take().zip(group.child.stderr.take()).ok_or(ErrorKind::NotConnected)?;
        let exited = Some(group.exited.clone());
        Ok((group, Pipe { reader: stdout.take(u64::MAX), exited: exited.clone() }, Pipe { reader: stderr.take(u64::MAX), exited }))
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
        let (mut group, mut output, mut errors) = Self::piped(command.stdin(input.map_or_else(Stdio::null, |_| Stdio::piped())))?;
        let (mut stdin, leader, is_elevated, mut group) = (group.child.stdin.take(), group.child.id(), group.is_elevated, group);
        let receiving = async {
            let (printed, reported) = tokio::join!(async move { copy(&mut output, &mut stdout).await }, async move { copy(&mut errors, &mut stderr).await });
            printed.and(reported).map(drop)
        };
        let mut ending = pin!(async {
            let (status, relayed) = tokio::join!(biased; group.wait(), converse(input.unwrap_or_default(), stdin.as_mut(), receiving));
            relayed.and(status)
        });
        tokio::select! {
            biased;
            reason = interrupted => {
                let asked = Self::signal(leader, is_elevated, Signal::TERM);
                timeout(grace, ending).await.map_or(asked, |ended| ended.map(drop)).map(|()| Err(reason))
            }
            ended = &mut ending => ended.map(|status| Ok(status.into())),
        }
    }

    fn signal(leader: Option<u32>, is_elevated: bool, signal: Signal) -> io::Result<()> {
        match leader.and_then(|leader| Pid::from_raw(leader.cast_signed())) {
            None => Ok(()),
            Some(group) if is_elevated => {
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
    reader: Take<Reader>,
    exited: Option<CancellationToken>,
}

impl<Reader: AsyncRead + AsFd + Unpin> AsyncRead for Pipe<Reader> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, target: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if self.exited.take_if(|exited| exited.is_cancelled()).is_some() {
            let queued = ioctl_fionread(self.reader.get_ref())?;
            self.reader.set_limit(queued);
        }
        Pin::new(&mut self.reader).poll_read(cx, target)
    }
}
