use core::future::ready;
use core::pin::{Pin, pin};
use core::task::{Context, Poll};
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::{ffi::OsStr, os::fd::AsFd, process::Stdio};

use rustix::io::{Errno, ioctl_fionread};
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf, Take, copy};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::watchdog::{Scope, elevated};
use super::{ExitStatus, drain_output, relay_input_until, spawn_child};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const GROUP_SCRIPT: &str = r#"
    signal_group() {
        signal=$1
        shift
        case $# in
            0) kill -s "$signal" 0 ;;
            *) "$@" kill -s "$signal" -- "-$$" ;;
        esac
    }
    trap '' HUP INT QUIT TERM
    read -r root && test -n "$root" || exit 0
    grace=$1
    shift
    read -r end <&1 || {
        signal_group TERM "$@"
        signal_group CONT "$@"
        sleep "$grace"
    }
    signal_group KILL "$@""#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Group {
    pub(super) child: Child,
    exited: CancellationToken,
    is_elevated: bool,
    leader: Option<Pid>,
}

impl Group {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let child = spawn_child(command.process_group(0))?;
        Ok(Self::new(child, elevated(command), None))
    }

    fn new(child: Child, is_elevated: bool, leader: Option<Pid>) -> Self { Self { child, exited: CancellationToken::new(), is_elevated, leader } }

    pub(super) fn piped(mut self) -> io::Result<(Self, OutputPipe<ChildStdout>, OutputPipe<ChildStderr>)> {
        let (stdout, stderr) = self.child.stdout.take().zip(self.child.stderr.take()).ok_or(ErrorKind::NotConnected)?;
        let exited = Some(self.exited.clone());
        Ok((self, OutputPipe { reader: stdout.take(u64::MAX), exited: exited.clone() }, OutputPipe { reader: stderr.take(u64::MAX), exited }))
    }

    pub async fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
        let status = self.child.wait().await;
        self.exited.cancel();
        status
    }

    pub async fn capture<Reason>(
        program: impl AsRef<OsStr>,
        configure: impl FnOnce(&mut Command),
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
        let capture = |command: &mut Command| {
            configure(command);
            command.stdin(input.map_or_else(Stdio::null, |_| Stdio::piped())).stdout(Stdio::piped()).stderr(Stdio::piped());
        };
        let (watchdog, child) = match Scope::Group.launch(program.as_ref(), capture, grace, interrupted.as_mut()).await? {
            Ok(started) => started,
            Err(reason) => return Ok(Err(reason)),
        };
        let (mut group, mut output, mut errors) = Self::new(child, watchdog.is_elevated, Some(watchdog.leader)).piped()?;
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
        let stopped = match &result {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(_)) | Err(_) => signal(Signal::KILL).and(group.child.kill().await),
        };
        group.leader = None;
        let reaped = watchdog.close().await;
        result.and_then(|outcome| stopped.and(reaped).map(|()| outcome))
    }

    fn signaller(&self) -> impl Fn(Signal) -> io::Result<()> + use<> {
        let leader = self.leader.or_else(|| self.child.id().and_then(|id| Pid::from_raw(id.cast_signed())));
        let elevated = self.is_elevated;
        move |signal| match leader {
            None => Ok(()),
            Some(group) if elevated => {
                let mut sending = std::process::Command::new("sudo");
                sending.args(["-n", "kill", &format!("-{}", signal.as_raw()), "--", &format!("-{group}")]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
                sending.status()?.success().ok_or_else(|| ErrorKind::PermissionDenied.into())
            }
            Some(group) => match kill_process_group(group, signal) {
                Err(Errno::SRCH) => Ok(()),
                #[cfg(target_os = "macos")]
                Ok(()) if signal == Signal::KILL => {
                    let interval = Duration::from_millis(1);
                    let attempts = Duration::from_secs(1).as_millis() / interval.as_millis();
                    _ = (0..attempts).any(|_| {
                        std::thread::sleep(interval);
                        kill_process_group(group, signal).is_err()
                    });
                    Ok(())
                }
                sent => sent.map_err(Into::into),
            },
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
        let Self { reader, exited } = &mut *self;
        exited.take_if(|exited| exited.is_cancelled()).map_or(Ok(()), |_| ioctl_fionread(reader.get_ref()).map(|queued| reader.set_limit(queued)))?;
        Pin::new(reader).poll_read(cx, target)
    }
}
