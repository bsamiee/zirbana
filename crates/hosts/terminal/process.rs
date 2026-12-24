use core::fmt;
use core::future::poll_fn;
use core::pin::{Pin, pin};
use core::task::{Context, Poll, ready};
use std::io::{self, ErrorKind};
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;
use std::sync::Arc;

use rustix::fs::{Mode, OFlags, open};
use rustix::io::{Errno, retry_on_intr};
use rustix::process::{Pid, Signal, getpgid, kill_process, setsid};
use rustix::termios::tcgetpgrp;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf, copy};
use tokio::process::Command;
use tokio::signal::unix::{self, SignalKind};
use tokio_util::sync::ReusableBoxFuture;

use crate::capture::Capture;
use crate::errors::{Operation, TerminalError};

mod group;

pub use group::{Group, Output};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RESULTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[cfg_attr(feature = "serde", derive(serde::Serialize), serde(rename_all = "lowercase"))]
pub enum ExitStatus {
    #[display("exited {_0}")]
    Exited(u32),
    #[display("ended by signal {_0}")]
    Signalled(i32),
}

impl From<std::process::ExitStatus> for ExitStatus {
    fn from(ended: std::process::ExitStatus) -> Self { ended.signal().map_or_else(|| Self::Exited(ended.code().unwrap_or_default().cast_unsigned()), Self::Signalled) }
}

impl From<ExitStatus> for std::process::ExitCode {
    fn from(status: ExitStatus) -> Self {
        match status {
            ExitStatus::Exited(code) => u8::try_from(code).ok(),
            ExitStatus::Signalled(signal) => u8::try_from(signal).ok().and_then(|signal| 128_u8.checked_add(signal)),
        }
        .map_or(Self::FAILURE, Self::from)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl CommandOutput {
    pub fn success(self, command: impl FnOnce() -> String) -> Result<Vec<u8>, CommandError> {
        match self.status {
            ExitStatus::Exited(0) => Ok(self.stdout),
            status => Err(CommandError { command: command(), status, stderr: String::from_utf8_lossy_owned(self.stderr) }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{command}` {status}{}{stderr}", if stderr.is_empty() { "" } else { ": " })]
pub struct CommandError {
    pub command: String,
    pub status: ExitStatus,
    pub stderr: String,
}

// --- [PROCESSES]

#[must_use]
pub struct Process<Error> {
    command: Arc<str>,
    input: Option<Pin<Box<dyn AsyncWrite + Send + Sync>>>,
    output: Pin<Box<dyn AsyncRead + Send + Sync>>,
    ending: Option<ReusableBoxFuture<'static, Result<(ExitStatus, Capture), Error>>>,
    ended: Option<Result<(ExitStatus, Capture), Error>>,
    refused: Arc<dyn Fn(CommandError) -> Error + Send + Sync>,
    checked: bool,
}

impl<Error> fmt::Debug for Process<Error> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Process").field("command", &self.command).finish_non_exhaustive() }
}

impl<Error> Unpin for Process<Error> {}

impl<Error: core::error::Error + Send + Sync + 'static> Process<Error> {
    pub fn spawn(
        command: &mut Command,
        name: String,
        failed: impl Fn(io::Error) -> Error + Send + Sync + 'static,
        refused: impl Fn(CommandError) -> Error + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().map_err(&failed)?;
        let closed = || failed(ErrorKind::BrokenPipe.into());
        let (input, output, mut errors) = (child.stdin.take().ok_or_else(closed)?, child.stdout.take().ok_or_else(closed)?, child.stderr.take().ok_or_else(closed)?);
        let ending = async move {
            let mut stderr = Capture::default();
            copy(&mut errors, &mut stderr).await.map_err(&failed)?;
            Ok((child.wait().await.map_err(&failed)?.into(), stderr))
        };
        Ok(Self::new(name, input, output, ending, refused))
    }

    pub fn new(
        command: String,
        input: impl AsyncWrite + Send + Sync + 'static,
        output: impl AsyncRead + Send + Sync + 'static,
        ending: impl Future<Output = Result<(ExitStatus, Capture), Error>> + Send + 'static,
        refused: impl Fn(CommandError) -> Error + Send + Sync + 'static,
    ) -> Self {
        Self { command: command.into(), input: Some(Box::pin(input)), output: Box::pin(output), ending: Some(ReusableBoxFuture::new(ending)), ended: None, refused: Arc::new(refused), checked: false }
    }

    pub fn map_err<Mapped: core::error::Error + Send + Sync + 'static>(self, map: impl Fn(Error) -> Mapped + Clone + Send + Sync + 'static) -> Process<Mapped> {
        let Self { command, input, output, ending, ended, refused, checked } = self;
        let failed = map.clone();
        Process {
            command,
            input,
            output,
            ending: ending.map(|mut ending| ReusableBoxFuture::new(async move { poll_fn(|cx| ending.poll(cx)).await.map_err(failed) })),
            ended: ended.map(|ended| ended.map_err(&map)),
            refused: Arc::new(move |failure| map(refused(failure))),
            checked,
        }
    }

    pub fn fail_on_exit_status(self) -> Self { Self { checked: true, ..self } }

    pub async fn success(self, input: impl AsyncRead) -> Result<Vec<u8>, Error>
    where Error: From<io::Error> {
        let (command, refused) = (self.command.clone(), self.refused.clone());
        self.output(input).await?.success(|| command.as_ref().to_owned()).map_err(|failure| refused(failure))
    }

    pub async fn output(mut self, input: impl AsyncRead) -> Result<CommandOutput, Error>
    where Error: From<io::Error> {
        self.checked = false;
        let writer = self.input.take();
        let sending = async move {
            let Some(mut writer) = writer else { return Ok(()) };
            copy(&mut pin!(input), &mut writer).await?;
            writer.shutdown().await
        };
        let mut receiving = pin!(async move {
            let mut stdout = Vec::new();
            self.read_to_end(&mut stdout).await?;
            poll_fn(|cx| self.poll_ending(cx)).await;
            let (status, stderr) = self.ended.take().ok_or_else(|| io::Error::from(ErrorKind::NotConnected))??;
            Ok(CommandOutput { status, stdout, stderr: stderr.finish().into() })
        });
        tokio::select! {
            biased;
            ended = &mut receiving => ended,
            sent = sending => match sent {
                Err(source) if !matches!(source.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionAborted) => Err(source.into()),
                Ok(()) | Err(_) => receiving.await,
            },
        }
    }

    fn poll_ending(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        if let Some(ending) = &mut self.ending {
            self.ended = Some(ready!(ending.poll(cx)));
            self.ending = None;
        }
        Poll::Ready(())
    }
}

impl<Error: core::error::Error + Send + Sync + 'static> AsyncRead for Process<Error> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, target: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let ending = self.poll_ending(cx);
        let held = target.filled().len();
        ready!(self.output.as_mut().poll_read(cx, target))?;
        if !self.checked || target.filled().len() > held || target.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        drop(ready!(self.as_mut().poll_shutdown(cx)));
        ready!(ending);
        let failure = match self.ended.take() {
            None | Some(Ok((ExitStatus::Exited(0), _))) => None,
            Some(Ok((status, stderr))) => Some((self.refused)(CommandError { command: self.command.as_ref().to_owned(), status, stderr: String::from_utf8_lossy_owned(stderr.finish().into()) })),
            Some(Err(failure)) => Some(failure),
        };
        Poll::Ready(failure.map_or(Ok(()), |failure| Err(io::Error::other(failure))))
    }
}

impl<Error> AsyncWrite for Process<Error> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        match &mut self.input {
            _ if bytes.is_empty() => Poll::Ready(Ok(0)),
            Some(input) => input.as_mut().poll_write(cx, bytes),
            None => Poll::Ready(Err(ErrorKind::BrokenPipe.into())),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { self.input.as_mut().map_or(Poll::Ready(Ok(())), |input| input.as_mut().poll_flush(cx)) }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let closed = ready!(self.input.as_mut().map_or(Poll::Ready(Ok(())), |input| input.as_mut().poll_shutdown(cx)));
        self.input = None;
        Poll::Ready(closed)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

pub fn raise_file_limit() -> Result<(), TerminalError> { rlimit::increase_nofile_limit(u64::MAX).map(drop).map_err(|source| Operation::Control("raise the open-file limit").failure(source)) }
