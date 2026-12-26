use core::pin::{Pin, pin};
use core::task::{Context, Poll};
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::{os::fd::AsFd, path::Path, process::Stdio, thread::sleep};

use rustix::io::{Errno, ioctl_fionread};
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf, Take, copy};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{ExitStatus, drain_output, relay_input_until, spawn_child, spawn_watchdog};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Group {
    pub(super) child: Child,
    exited: CancellationToken,
    is_elevated: bool,
    watchdog: Option<Child>,
}

impl Group {
    pub fn spawn(command: &mut Command) -> io::Result<Self> { Self::spawn_with_watchdog(command, None) }

    fn spawn_with_watchdog(command: &mut Command, grace: Option<Duration>) -> io::Result<Self> {
        const SCRIPT: &str = r#"
            trap '' HUP INT QUIT TERM
            read -r end
            $2 kill -s TERM -- "-$$"
            $2 kill -s CONT -- "-$$"
            sleep "$(($1 / 10)).$(($1 % 10))"
            $2 kill -s KILL -- "-$$""#;
        let is_elevated = Path::new(command.as_std().get_program()).ends_with("sudo");
        let watchdog = grace.map(|grace| spawn_watchdog(SCRIPT, grace, if is_elevated { "sudo -n" } else { "" })).transpose()?;
        let leader = watchdog.as_ref().and_then(Child::id).unwrap_or_default();
        Ok(Self { child: spawn_child(command.process_group(leader.cast_signed()))?, exited: CancellationToken::new(), is_elevated, watchdog })
    }

    pub(super) fn piped(command: &mut Command, grace: Option<Duration>) -> io::Result<(Self, OutputPipe<ChildStdout>, OutputPipe<ChildStderr>)> {
        let mut group = Self::spawn_with_watchdog(command.stdout(Stdio::piped()).stderr(Stdio::piped()), grace)?;
        let (stdout, stderr) = group.child.stdout.take().zip(group.child.stderr.take()).ok_or(ErrorKind::NotConnected)?;
        let exited = Some(group.exited.clone());
        Ok((group, OutputPipe { reader: stdout.take(u64::MAX), exited: exited.clone() }, OutputPipe { reader: stderr.take(u64::MAX), exited }))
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
        let (mut group, mut output, mut errors) = Self::piped(command.stdin(input.map_or_else(Stdio::null, |_| Stdio::piped())), Some(grace))?;
        let stdin = group.child.stdin.take();
        let signal = group.signaller();
        let result = {
            let copies = drain_output(copy(&mut output, &mut stdout), copy(&mut errors, &mut stderr));
            let receiving = async { drain_output(group.wait(), copies).await.map(ExitStatus::from) };
            let mut running = pin!(relay_input_until(input.unwrap_or_default(), stdin, receiving));
            tokio::select! {
                biased;
                reason = interrupted => {
                    let asked = signal(Signal::TERM);
                    timeout(grace, running).await.map_or(asked, |ended| ended.map(drop)).map(|()| Err(reason))
                }
                ended = &mut running => ended.map(Ok),
            }
        };
        if let Some(mut watchdog) = group.watchdog.take_if(|_| matches!(&result, Ok(Ok(_)))) {
            watchdog.kill().await?;
        }
        result
    }

    fn signaller(&self) -> impl Fn(Signal) -> io::Result<()> + use<> {
        let leader = self.watchdog.as_ref().unwrap_or(&self.child).id().and_then(|leader| Pid::from_raw(leader.cast_signed()));
        let elevated = self.is_elevated;
        move |signal| match leader {
            None => Ok(()),
            Some(group) if elevated => {
                let mut sending = std::process::Command::new("sudo");
                sending.args(["-n", "kill", &format!("-{}", signal.as_raw()), "--", &format!("-{group}")]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
                sending.status()?.success().ok_or_else(|| ErrorKind::PermissionDenied.into())
            }
            Some(group) => {
                let sent = kill_process_group(group, signal);
                if cfg!(target_os = "macos") && signal == Signal::KILL {
                    let retries = (0..1_000).take_while(|_| {
                        sleep(Duration::from_millis(1));
                        kill_process_group(group, signal).is_ok()
                    });
                    _ = retries.count();
                }
                match sent {
                    Err(Errno::SRCH) => Ok(()),
                    sent => sent.map_err(Into::into),
                }
            }
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) { self.signaller()(Signal::KILL).unwrap_or_else(|error| tracing::warn!(%error, "could not stop a command")); }
}

#[derive(Debug)]
pub(super) struct OutputPipe<Reader> {
    reader: Take<Reader>,
    exited: Option<CancellationToken>,
}

impl<Reader: AsyncRead + AsFd + Unpin> AsyncRead for OutputPipe<Reader> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, target: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if self.exited.take_if(|exited| exited.is_cancelled()).is_some() {
            let queued = ioctl_fionread(self.reader.get_ref())?;
            self.reader.set_limit(queued);
        }
        Pin::new(&mut self.reader).poll_read(cx, target)
    }
}
