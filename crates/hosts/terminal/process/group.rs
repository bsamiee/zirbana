use core::pin::{Pin, pin};
use core::task::{Context, Poll};
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::os::fd::AsFd;
use std::path::Path;
use std::process::Stdio;
use std::thread::sleep;

use rustix::io::{Errno, ioctl_fionread};
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf, Take, copy};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{ExitStatus, converse, start, watch};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Group {
    pub(super) child: Child,
    exited: CancellationToken,
    is_elevated: bool,
    watcher: Option<Child>,
}

impl Drop for Group {
    fn drop(&mut self) { self.signal(Signal::KILL).unwrap_or_else(|error| tracing::warn!(%error, "could not stop a command")); }
}

impl Group {
    pub fn spawn(command: &mut Command) -> io::Result<Self> { Self::watched(command, None) }

    fn watched(command: &mut Command, grace: Option<Duration>) -> io::Result<Self> {
        const SCRIPT: &str = r#"
            trap '' HUP INT QUIT TERM
            read -r end
            $2 kill -s TERM -- "-$$"
            $2 kill -s CONT -- "-$$"
            sleep "$(($1 / 10)).$(($1 % 10))"
            $2 kill -s KILL -- "-$$""#;
        let is_elevated = Path::new(command.as_std().get_program()).ends_with("sudo");
        let watcher = grace.map(|grace| watch(SCRIPT, grace, if is_elevated { "sudo -n" } else { "" })).transpose()?;
        let leader = watcher.as_ref().and_then(Child::id).unwrap_or_default();
        Ok(Self { child: start(command.process_group(leader.cast_signed()))?, exited: CancellationToken::new(), is_elevated, watcher })
    }

    pub(super) fn piped(command: &mut Command, grace: Option<Duration>) -> io::Result<(Self, Pipe<ChildStdout>, Pipe<ChildStderr>)> {
        let mut group = Self::watched(command.stdout(Stdio::piped()).stderr(Stdio::piped()), grace)?;
        let (stdout, stderr) = group.child.stdout.take().zip(group.child.stderr.take()).ok_or(ErrorKind::NotConnected)?;
        let exited = Some(group.exited.clone());
        Ok((group, Pipe { reader: stdout.take(u64::MAX), exited: exited.clone() }, Pipe { reader: stderr.take(u64::MAX), exited }))
    }

    pub async fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
        let status = self.child.wait().await;
        self.watcher = None;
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
        let (mut group, mut output, mut errors) = Self::piped(command.stdin(input.map_or_else(Stdio::null, |_| Stdio::piped())), Some(grace))?;
        let (mut stdin, mut group) = (group.child.stdin.take(), group);
        let receiving = async {
            let (printed, reported) = tokio::join!(async move { copy(&mut output, &mut stdout).await }, async move { copy(&mut errors, &mut stderr).await });
            printed.and(reported).map(drop)
        };
        let (mut relaying, mut relayed) = (pin!(converse(input.unwrap_or_default(), stdin.as_mut(), receiving)), None);
        tokio::select! {
            biased;
            reason = interrupted => {
                let asked = group.signal(Signal::TERM);
                let ending = async {
                    match relayed {
                        Some(relayed) => relayed,
                        None => relaying.await,
                    }?;
                    group.wait().await.map(drop)
                };
                timeout(grace, ending).await.unwrap_or(asked).map(|()| Err(reason))
            }
            (status, ()) = async { tokio::join!(biased; group.wait(), async { relayed = Some(relaying.as_mut().await) }) } =>
                relayed.unwrap_or(Ok(())).and(status).map(|status| Ok(status.into())),
        }
    }

    fn signal(&self, signal: Signal) -> io::Result<()> {
        match self.watcher.as_ref().unwrap_or(&self.child).id().and_then(|leader| Pid::from_raw(leader.cast_signed())) {
            None => Ok(()),
            Some(group) if self.is_elevated => {
                let mut sending = std::process::Command::new("sudo");
                sending.args(["-n", "kill", &format!("-{}", signal.as_raw()), "--", &format!("-{group}")]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
                sending.status()?.success().ok_or_else(|| ErrorKind::PermissionDenied.into())
            }
            Some(group) => {
                let sent = kill_process_group(group, signal);
                if cfg!(target_os = "macos") && signal == Signal::KILL {
                    let missed_while_forking = (0..1_000).take_while(|_| {
                        sleep(Duration::from_millis(1));
                        kill_process_group(group, signal).is_ok()
                    });
                    _ = missed_while_forking.count();
                }
                match sent {
                    Err(Errno::SRCH) => Ok(()),
                    sent => sent.map_err(Into::into),
                }
            }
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
