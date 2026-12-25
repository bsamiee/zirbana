use core::fmt;
use core::future::poll_fn;
use core::pin::{Pin, pin};
use core::task::{Context, Poll, Waker, ready};
use core::time::Duration;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;
use std::task::Wake;

use rustix::process::setsid;
use shlex::bytes::Quoter;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf, copy};
use tokio::process::{Child, Command};
use tokio::signal::unix::{self, SignalKind};
use tokio::time::sleep;
use tokio_util::sync::{CancellationToken, ReusableBoxFuture};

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
            status => Err(CommandError { command: command(), status, stderr: String::from_utf8_lossy(self.stderr.trim_ascii_end()).into_owned() }),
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
#[derive(derive_more::Debug)]
#[debug("Process({command})")]
pub struct Process<Error> {
    command: Arc<str>,
    input: Option<Pin<Box<dyn AsyncWrite + Send + Sync>>>,
    output: Pin<Box<dyn AsyncRead + Send + Sync>>,
    ending: Option<ReusableBoxFuture<'static, Result<(ExitStatus, Capture), Error>>>,
    ended: Option<Result<(ExitStatus, Capture), Error>>,
    halves: Arc<Halves>,
    refused: Arc<dyn Fn(CommandError) -> Error + Send + Sync>,
    checked: bool,
}

impl<Error> Unpin for Process<Error> {}

impl<Error> Process<Error> {
    fn poll_ending(&mut self, half: fn(&Halves) -> &Mutex<Waker>, cx: &Context<'_>) -> Poll<()> {
        if let Some(ending) = &mut self.ending {
            half(&self.halves).lock().clone_from(cx.waker());
            self.ended = Some(ready!(ending.poll(&mut Context::from_waker(&self.halves.clone().into()))));
            self.ending = None;
        }
        Poll::Ready(())
    }
}

impl<Error: core::error::Error + Send + Sync + 'static> Process<Error> {
    pub fn spawn(
        command: &mut Command,
        name: String,
        failed: impl Fn(io::Error) -> Error + Send + Sync + 'static,
        refused: impl Fn(CommandError) -> Error + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        let mut group = Group::spawn(command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())).map_err(&failed)?;
        let closed = || failed(ErrorKind::BrokenPipe.into());
        let (input, output, mut errors) = (group.child.stdin.take().ok_or_else(closed)?, group.child.stdout.take().ok_or_else(closed)?, group.child.stderr.take().ok_or_else(closed)?);
        let exited = CancellationToken::new();
        let output = Lingering { reader: output, leaving: Box::pin(lingered(exited.clone())) };
        let ending = async move {
            let mut stderr = Capture::default();
            let waiting = async {
                let _exited = exited.drop_guard_ref();
                group.wait().await
            };
            let reading = async {
                tokio::select! {
                    read = copy(&mut errors, &mut stderr) => read.map(drop),
                    () = lingered(exited.clone()) => Ok(()),
                }
            };
            let (status, read) = tokio::join!(waiting, reading);
            read.and(status).map(|status| (status.into(), stderr)).map_err(failed)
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
        Self {
            command: command.into(),
            input: Some(Box::pin(input)),
            output: Box::pin(output),
            ending: Some(ReusableBoxFuture::new(ending)),
            ended: None,
            halves: Arc::default(),
            refused: Arc::new(refused),
            checked: false,
        }
    }

    pub fn map_err<Mapped: core::error::Error + Send + Sync + 'static>(self, map: impl Fn(Error) -> Mapped + Clone + Send + Sync + 'static) -> Process<Mapped> {
        let Self { command, input, output, ending, ended, halves, refused, checked } = self;
        let failed = map.clone();
        Process {
            command,
            input,
            output,
            ending: ending.map(|mut ending| ReusableBoxFuture::new(async move { poll_fn(|cx| ending.poll(cx)).await.map_err(failed) })),
            ended: ended.map(|ended| ended.map_err(&map)),
            halves,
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
            poll_fn(|cx| self.poll_ending(|halves| &halves.reader, cx)).await;
            let (status, stderr) = self.ended.take().ok_or_else(|| io::Error::from(ErrorKind::NotConnected))??;
            Ok(CommandOutput { status, stdout, stderr: stderr.finish().into() })
        });
        tokio::select! {
            biased;
            ended = &mut receiving => ended,
            sent = sending => match sent {
                Err(source) if !is_closed(&source) => Err(source.into()),
                Ok(()) | Err(_) => receiving.await,
            },
        }
    }
}

impl<Error: core::error::Error + Send + Sync + 'static> AsyncRead for Process<Error> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, target: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let ending = self.poll_ending(|halves| &halves.reader, cx);
        let held = target.filled().len();
        ready!(self.output.as_mut().poll_read(cx, target))?;
        if !self.checked || target.filled().len() > held || target.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        drop(ready!(self.as_mut().poll_shutdown(cx)));
        ready!(ending);
        let failure = match self.ended.take() {
            None => None,
            Some(Ok((status, stderr))) => {
                let output = CommandOutput { status, stdout: Vec::new(), stderr: stderr.finish().into() };
                output.success(|| self.command.as_ref().to_owned()).map_err(|failure| (self.refused)(failure)).err()
            }
            Some(Err(failure)) => Some(failure),
        };
        Poll::Ready(failure.map_or(Ok(()), |failure| Err(io::Error::other(failure))))
    }
}

impl<Error> AsyncWrite for Process<Error> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        let ending = self.poll_ending(|halves| &halves.writer, cx);
        match &mut self.input {
            _ if bytes.is_empty() => Poll::Ready(Ok(0)),
            Some(input) if ending.is_pending() => input.as_mut().poll_write(cx, bytes),
            Some(_) | None => Poll::Ready(Err(ErrorKind::BrokenPipe.into())),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let ending = self.poll_ending(|halves| &halves.writer, cx);
        self.input.as_mut().filter(|_| ending.is_pending()).map_or(Poll::Ready(Ok(())), |input| input.as_mut().poll_flush(cx))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let ending = self.poll_ending(|halves| &halves.writer, cx);
        let closed = ready!(self.input.as_mut().filter(|_| ending.is_pending()).map_or(Poll::Ready(Ok(())), |input| input.as_mut().poll_shutdown(cx)));
        self.input = None;
        Poll::Ready(closed)
    }
}

#[derive(Debug)]
struct Halves {
    reader: Mutex<Waker>,
    writer: Mutex<Waker>,
}

impl Default for Halves {
    fn default() -> Self { Self { reader: Mutex::new(Waker::noop().clone()), writer: Mutex::new(Waker::noop().clone()) } }
}

impl Wake for Halves {
    fn wake(self: Arc<Self>) {
        [&self.reader, &self.writer].into_iter().for_each(|half| {
            let waker = half.lock().clone();
            waker.wake();
        });
    }
}

struct Lingering<Reader> {
    reader: Reader,
    leaving: Pin<Box<dyn Future<Output = ()> + Send + Sync>>,
}

impl<Reader: AsyncRead + Unpin> AsyncRead for Lingering<Reader> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, target: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match Pin::new(&mut self.reader).poll_read(cx, target) {
            Poll::Pending => self.leaving.as_mut().poll(cx).map(Ok),
            read @ Poll::Ready(_) => read,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COMMANDS]

#[must_use]
pub fn line(words: impl IntoIterator<Item: AsRef<OsStr>>) -> String {
    let words = words.into_iter().collect::<Vec<_>>();
    let quoted = Quoter::new().allow_nul(true).join(words.iter().map(|word| word.as_ref().as_encoded_bytes()));
    String::from_utf8_lossy_owned(quoted.unwrap_or_default())
}

pub(crate) fn start(command: &mut Command) -> io::Result<Child> {
    command.kill_on_drop(true).spawn().map_err(|source| {
        let (program, folder) = (command.as_std().get_program().display(), command.as_std().get_current_dir());
        let within = fmt::from_fn(|out| folder.map_or(Ok(()), |folder| write!(out, " in `{}`", folder.display())));
        io::Error::new(source.kind(), format!("could not start `{program}`{within}: {source}"))
    })
}

#[must_use]
pub fn is_closed(source: &io::Error) -> bool { matches!(source.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::NotConnected) }

async fn lingered(exited: CancellationToken) {
    exited.cancelled().await;
    sleep(Duration::from_secs(1)).await;
}

// --- [SIGNALS]

pub fn wait_for_signal<const COUNT: usize>(kinds: [SignalKind; COUNT]) -> Result<impl Future<Output = SignalKind> + Send + 'static, TerminalError> {
    let mut listeners = kinds.into_iter().map(|kind| Ok((kind, listen(kind)?))).collect::<Result<Vec<_>, _>>()?;
    Ok(poll_fn(move |cx| listeners.iter_mut().find_map(|(kind, listener)| listener.poll_recv(cx).is_ready().then_some(*kind)).map_or(Poll::Pending, Poll::Ready)))
}

pub(crate) fn listen(kind: SignalKind) -> Result<unix::Signal, TerminalError> { unix::signal(kind).map_err(|source| Operation::Control("listen for signals").failure(source)) }

// --- [DAEMONS]

pub fn detach() -> Result<(), TerminalError> { setsid().map(drop).map_err(|source| Operation::Control("detach the process from its terminal").failure(source)) }

pub fn raise_file_limit() -> Result<(), TerminalError> { rlimit::increase_nofile_limit(u64::MAX).map(drop).map_err(|source| Operation::Control("raise the open-file limit").failure(source)) }
