use core::pin::{Pin, pin};
use core::task::{Context, Poll};
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::os::fd::AsFd;
use std::process::Stdio;

use rustix::io::{Errno, ioctl_fionread};
use rustix::process::{Signal, kill_process_group};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf, Take, copy};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::time::timeout;
use tokio_util::sync::{CancellationToken, DropGuard};

use super::{ExitStatus, drain_output, is_elevated, pid, relay_input_until, spawn, watchdog};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Group {
    pub(super) leader: Child,
    is_elevated: bool,
}

impl Group {
    pub(super) fn spawn(command: &mut Command) -> io::Result<Self> { Ok(Self { leader: spawn(command.process_group(0))?, is_elevated: is_elevated(command) }) }

    fn watched(command: &Command, grace: Duration) -> io::Result<Self> {
        const WATCHDOG: &str = r#"
            trap '' HUP INT QUIT TERM
            read -r _
            for signal in TERM KILL; do
                $2 kill -s "$signal" -- "-$$"
                sleep "$1"
            done"#;
        Ok(Self { leader: spawn(&mut watchdog(WATCHDOG, command, grace))?, is_elevated: is_elevated(command) })
    }

    fn signal(&self, signal: Signal) -> io::Result<()> {
        match pid(&self.leader) {
            None => Ok(()),
            Some(group) if self.is_elevated => {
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
    fn drop(&mut self) { self.signal(Signal::KILL).unwrap_or_else(|error| tracing::warn!(%error, "could not stop a command")); }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn run<Stop>(
    mut command: Command,
    input: Option<&[u8]>,
    (stdout, stderr): (&mut (dyn AsyncWrite + Unpin), &mut (dyn AsyncWrite + Unpin)),
    grace: Duration,
    stopped: Pin<&mut impl Future<Output = Stop>>,
) -> io::Result<Result<ExitStatus, Stop>> {
    let mut group = Group::watched(&command, grace)?;
    let leader = group.leader.id().ok_or(ErrorKind::NotConnected)?;
    command.process_group(leader.cast_signed()).stdin(input.map_or_else(Stdio::null, |_| Stdio::piped())).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = spawn(&mut command)?;
    drop(command);
    let stdin = child.stdin.take();
    let (exited, mut output, mut errors) = pipes(&mut child)?;
    let result = {
        let copies = drain_output(copy(&mut output, stdout), copy(&mut errors, stderr));
        let mut running = pin!(relay_input_until(input.unwrap_or_default(), stdin, drain_output(wait(&mut child, exited), copies)));
        tokio::select! {
            biased;
            reason = stopped => {
                let termination = group.signal(Signal::TERM);
                timeout(grace, running).await.map_or(termination, |ended| ended.map(drop)).map(|()| Err(reason))
            }
            ended = &mut running => ended.map(Ok),
        }
    };
    let killed = match &result {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(_)) | Err(_) => group.signal(Signal::KILL).and(child.kill().await),
    };
    let reaped = group.leader.kill().await;
    result.and_then(|outcome| killed.and(reaped).map(|()| outcome))
}

pub(super) fn pipes(child: &mut Child) -> io::Result<(DropGuard, OutputPipe<ChildStdout>, OutputPipe<ChildStderr>)> {
    let (stdout, stderr) = child.stdout.take().zip(child.stderr.take()).ok_or(ErrorKind::NotConnected)?;
    let exited = CancellationToken::new();
    let output = OutputPipe { reader: stdout.take(u64::MAX), exited: Some(exited.clone()) };
    let errors = OutputPipe { reader: stderr.take(u64::MAX), exited: Some(exited.clone()) };
    Ok((exited.drop_guard(), output, errors))
}

pub(super) async fn wait(child: &mut Child, exited: DropGuard) -> io::Result<ExitStatus> {
    let status = child.wait().await;
    drop(exited);
    status.map(ExitStatus::from)
}
