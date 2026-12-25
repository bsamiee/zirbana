use core::future::poll_fn;
use core::pin::{Pin, pin};
use core::task::{Context, Poll, Waker, ready};
use core::{fmt, iter, mem};
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;
use std::task::Wake;

use rustix::process::setsid;
use shlex::bytes::Quoter;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf, copy};
use tokio::process::{Child, Command};
use tokio::signal::unix::{self, SignalKind};
use tokio_util::sync::ReusableBoxFuture;

use crate::capture::Capture;
use crate::console::write;
use crate::errors::{Operation, TerminalError};

mod group;

pub use group::Group;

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
            status => {
                let mut printed = Capture::default();
                [self.stderr, self.stdout].iter().map(|stream| stream.trim_ascii_end()).find(|text| !text.is_empty()).into_iter().for_each(|text| printed.push(text));
                Err(CommandError { command: command(), status, diagnostic: String::from_utf8_lossy_owned(printed.finish().into()) })
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{command}` {status}{}{diagnostic}", if diagnostic.is_empty() { "" } else { ": " })]
pub struct CommandError {
    pub command: String,
    pub status: ExitStatus,
    pub diagnostic: String,
}

// --- [PROCESSES]

#[must_use]
#[derive(derive_more::Debug)]
#[debug("Process({command})")]
pub struct Process<Error> {
    command: String,
    ending: Ending<Error>,
    input: Option<Pin<Box<dyn AsyncWrite + Send + Sync>>>,
    output: Pin<Box<dyn AsyncRead + Send + Sync>>,
    refused: Box<dyn Fn(CommandError) -> Error + Send + Sync>,
    halves: Arc<Halves>,
    checked: bool,
}

impl<Error> Unpin for Process<Error> {}

impl Process<io::Error> {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let (mut group, output, mut errors) = Group::piped(command.stdin(Stdio::piped()))?;
        let input = group.child.stdin.take().ok_or(ErrorKind::NotConnected)?;
        let ending = async move {
            let mut stderr = Capture::default();
            let (status, read) = tokio::join!(biased; group.wait(), copy(&mut errors, &mut stderr));
            let status = status?;
            read?;
            Ok((status.into(), stderr))
        };
        let words = iter::once(command.as_std().get_program()).chain(command.as_std().get_args());
        Ok(Self::new(line(words), input, output, ending, io::Error::other))
    }
}

impl<Error: core::error::Error + Send + Sync + 'static> Process<Error> {
    pub fn new(
        command: String,
        input: impl AsyncWrite + Send + Sync + 'static,
        output: impl AsyncRead + Send + Sync + 'static,
        ending: impl Future<Output = Result<(ExitStatus, Capture), Error>> + Send + 'static,
        refused: impl Fn(CommandError) -> Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            command,
            ending: Ending::Running(ReusableBoxFuture::new(ending)),
            input: Some(Box::pin(input)),
            output: Box::pin(output),
            refused: Box::new(refused),
            halves: Arc::default(),
            checked: false,
        }
    }

    pub fn map_err<Mapped: core::error::Error + Send + Sync + 'static>(self, map: impl Fn(Error) -> Mapped + Clone + Send + Sync + 'static) -> Process<Mapped> {
        let Self { command, ending, input, output, refused, halves, checked } = self;
        let ending = match ending {
            Ending::Running(mut ending) => {
                let map = map.clone();
                Ending::Running(ReusableBoxFuture::new(async move { poll_fn(|cx| ending.poll(cx)).await.map_err(map) }))
            }
            Ending::Ended(ended) => Ending::Ended(ended.map_err(&map)),
            Ending::Reported => Ending::Reported,
        };
        Process { command, ending, input, output, refused: Box::new(move |failure| map(refused(failure))), halves, checked }
    }

    pub fn fail_on_exit_status(self) -> Self { Self { checked: true, ..self } }

    pub async fn success(mut self, input: impl AsyncRead) -> Result<Vec<u8>, Error>
    where Error: From<io::Error> {
        let output = self.collect(input).await?;
        output.success(|| self.command).map_err(self.refused)
    }

    pub async fn output(mut self, input: impl AsyncRead) -> Result<CommandOutput, Error>
    where Error: From<io::Error> {
        self.collect(input).await
    }

    async fn collect(&mut self, input: impl AsyncRead) -> Result<CommandOutput, Error>
    where Error: From<io::Error> {
        let Self { ending, input: writer, output, .. } = self;
        let receiving = async {
            let mut stdout = Vec::new();
            let ((), read) = tokio::join!(biased; poll_fn(|cx| ending.poll(cx)), output.read_to_end(&mut stdout));
            let (status, stderr) = ending.take().ok_or_else(|| io::Error::from(ErrorKind::NotConnected))??;
            read?;
            Ok(CommandOutput { status, stdout, stderr: stderr.finish().into() })
        };
        converse(input, writer, receiving).await
    }
}

impl<Error> Process<Error> {
    fn poll_ending(&mut self, half: Half, cx: &Context<'_>) -> Poll<()> {
        self.halves.register(half, cx.waker());
        ready!(self.ending.poll(&mut Context::from_waker(&self.halves.clone().into())));
        self.input = None;
        Poll::Ready(())
    }

    fn poll_close(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let Some(input) = &mut self.input else { return Poll::Ready(Ok(())) };
        let closed = ready!(input.as_mut().poll_shutdown(cx));
        self.input = None;
        self.halves.wake_by_ref();
        Poll::Ready(closed)
    }
}

impl<Error: core::error::Error + Send + Sync + 'static> AsyncRead for Process<Error> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, target: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let ending = self.poll_ending(Half::Reader, cx);
        let held = target.filled().len();
        ready!(self.output.as_mut().poll_read(cx, target))?;
        if !self.checked || target.filled().len() > held || target.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        drop(ready!(self.poll_close(cx)));
        ready!(ending);
        let refusal = self.ending.take().and_then(|ended| match ended {
            Ok((status, stderr)) => {
                let output = CommandOutput { status, stdout: Vec::new(), stderr: stderr.finish().into() };
                output.success(|| self.command.clone()).map_err(&self.refused).err()
            }
            Err(failure) => Some(failure),
        });
        Poll::Ready(refusal.map_or(Ok(()), |failure| Err(io::Error::other(failure))))
    }
}

impl<Error> AsyncWrite for Process<Error> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        _ = self.poll_ending(Half::Writer, cx);
        self.input.as_mut().map_or_else(|| Poll::Ready(Err(ErrorKind::BrokenPipe.into())), |input| input.as_mut().poll_write(cx, bytes))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        _ = self.poll_ending(Half::Writer, cx);
        self.input.as_mut().map_or(Poll::Ready(Ok(())), |input| input.as_mut().poll_flush(cx))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        _ = self.poll_ending(Half::Writer, cx);
        self.poll_close(cx)
    }
}

enum Ending<Error> {
    Running(ReusableBoxFuture<'static, Result<(ExitStatus, Capture), Error>>),
    Ended(Result<(ExitStatus, Capture), Error>),
    Reported,
}

impl<Error> Ending<Error> {
    fn poll(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        if let Self::Running(ending) = self {
            *self = Self::Ended(ready!(ending.poll(cx)));
        }
        Poll::Ready(())
    }

    fn take(&mut self) -> Option<Result<(ExitStatus, Capture), Error>> {
        match mem::replace(self, Self::Reported) {
            Self::Ended(ended) => Some(ended),
            Self::Running(_) | Self::Reported => None,
        }
    }
}

#[derive(Clone, Copy)]
enum Half {
    Reader,
    Writer,
}

struct Halves(Mutex<[Waker; 2]>);

impl Default for Halves {
    fn default() -> Self { Self(Mutex::new([Waker::noop(); 2].map(Waker::clone))) }
}

impl Halves {
    fn register(&self, half: Half, waker: &Waker) {
        let [reader, writer] = &mut *self.0.lock();
        match half {
            Half::Reader => reader.clone_from(waker),
            Half::Writer => writer.clone_from(waker),
        }
    }
}

impl Wake for Halves {
    fn wake(self: Arc<Self>) { self.wake_by_ref(); }

    fn wake_by_ref(self: &Arc<Self>) {
        let halves = self.0.lock().clone();
        halves.iter().for_each(Waker::wake_by_ref);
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

async fn converse<Received, Error: From<io::Error>>(
    input: impl AsyncRead,
    writer: &mut Option<impl AsyncWrite + Unpin>,
    receiving: impl Future<Output = Result<Received, Error>>,
) -> Result<Received, Error> {
    let sending = async {
        let Some(open) = writer else { return Ok(()) };
        let mut input = pin!(BufReader::new(input));
        let sent = loop {
            let length = match input.fill_buf().await? {
                [] => break open.shutdown().await,
                bytes => match write(open, bytes).await {
                    Ok(()) => bytes.len(),
                    refused @ Err(_) => break refused,
                },
            };
            input.consume(length);
        };
        *writer = None;
        sent.or_else(|source| is_closed(&source).ok_or(source))
    };
    let mut receiving = pin!(receiving);
    tokio::select! {
        biased;
        received = &mut receiving => received,
        sent = sending => match sent {
            Ok(()) => receiving.await,
            Err(source) => Err(source.into()),
        },
    }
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
