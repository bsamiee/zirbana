use core::future::{pending, ready};
use core::pin::{Pin, pin};
use core::task::{Context, Poll, Waker, ready};
use core::time::Duration;
use core::{fmt, iter};
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::{process::Stdio, task::waker_fn};

use rustix::process::Pid;
use shlex::bytes::Quoter;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf, copy};
use tokio::process::{Child, Command};
use tokio_util::sync::ReusableBoxFuture;

use self::group::{Group, pipes, wait};
use crate::raw_mode::{TerminalError, during};
use crate::{capture::Capture, console::copy_input};

// --- [MODULES] -------------------------------------------------------------------------

mod foreground;
mod group;
mod tree;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RESULTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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
                let mut diagnostic = Capture::default();
                [self.stderr, self.stdout].iter().map(|stream| stream.trim_ascii_end()).find(|text| !text.is_empty()).into_iter().for_each(|text| diagnostic.push(text));
                Err(CommandError { command: command(), status, diagnostic: String::from_utf8_lossy_owned(diagnostic.finish().into()) })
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

#[derive(derive_more::Debug)]
pub enum Streams<'caller> {
    Inherited,
    #[debug("Copied")]
    Copied {
        input: Option<&'caller [u8]>,
        stdout: &'caller mut (dyn AsyncWrite + Unpin),
        stderr: &'caller mut (dyn AsyncWrite + Unpin),
    },
}

#[must_use]
#[derive(derive_more::Debug)]
#[debug("Process({command})")]
pub struct Process<Error> {
    command: String,
    completion: Option<ReusableBoxFuture<'static, Result<(ExitStatus, Capture), Error>>>,
    input: Option<Pin<Box<dyn AsyncWrite + Send + Sync>>>,
    output: Pin<Box<dyn AsyncRead + Send + Sync>>,
    refused: Box<dyn Fn(CommandError) -> Error + Send + Sync>,
    read_waker: Waker,
    write_waker: Waker,
    check_exit_status: bool,
}

impl Process<io::Error> {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let mut group = Group::spawn(command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()))?;
        let input = group.leader.stdin.take().ok_or(ErrorKind::NotConnected)?;
        let (exited, output, mut errors) = pipes(&mut group.leader)?;
        let completion = async move {
            let mut stderr = Capture::default();
            let status = drain_output(wait(&mut group.leader, exited), copy(&mut errors, &mut stderr)).await?;
            Ok((status, stderr))
        };
        let words = iter::once(command.as_std().get_program()).chain(command.as_std().get_args());
        Ok(Self::new(line(words), input, output, completion, io::Error::other))
    }
}

impl<Error: core::error::Error + Send + Sync + 'static> Process<Error> {
    pub fn new(
        command: String,
        input: impl AsyncWrite + Send + Sync + 'static,
        output: impl AsyncRead + Send + Sync + 'static,
        completion: impl Future<Output = Result<(ExitStatus, Capture), Error>> + Send + 'static,
        refused: impl Fn(CommandError) -> Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            command,
            completion: Some(ReusableBoxFuture::new(completion)),
            input: Some(Box::pin(input)),
            output: Box::pin(output),
            refused: Box::new(refused),
            read_waker: Waker::noop().clone(),
            write_waker: Waker::noop().clone(),
            check_exit_status: false,
        }
    }

    pub fn map_err<Mapped: core::error::Error + Send + Sync + 'static>(self, map: impl Fn(Error) -> Mapped + Clone + Send + Sync + 'static) -> Process<Mapped> {
        let failed = map.clone();
        let completion = self.completion.map(|completion| ReusableBoxFuture::new(async move { completion.await.map_err(failed) }));
        Process { completion, refused: Box::new(move |failure| map((self.refused)(failure))), ..self }
    }

    pub fn fail_on_exit_status(self) -> Self { Self { check_exit_status: true, ..self } }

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
        let Self { completion, input: writer, output, .. } = self;
        let completion = completion.take().ok_or_else(|| io::Error::from(ErrorKind::NotConnected))?;
        let receiving = async {
            let mut stdout = Vec::new();
            let read = async { output.read_to_end(&mut stdout).await.map_err(Error::from) };
            let (status, stderr) = drain_output(completion, read).await?;
            Ok(CommandOutput { status, stdout, stderr: stderr.finish().into() })
        };
        relay_input_until(input, writer.take(), receiving).await
    }

    fn poll_completion(&mut self) -> Poll<()> {
        let Some(completion) = &mut self.completion else { return Poll::Ready(()) };
        let halves = [&self.read_waker, &self.write_waker].map(Waker::clone);
        let waker = waker_fn(move || halves.iter().for_each(Waker::wake_by_ref));
        let ended = ready!(completion.poll(&mut Context::from_waker(&waker)));
        completion.set(async { ended });
        drop(self.input.take().inspect(|_| self.write_waker.wake_by_ref()));
        Poll::Ready(())
    }

    fn poll_close(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let Some(input) = &mut self.input else { return Poll::Ready(Ok(())) };
        let closed = ready!(input.as_mut().poll_shutdown(cx));
        self.input = None;
        self.write_waker.wake_by_ref();
        Poll::Ready(closed)
    }

    fn poll_input(&mut self, cx: &Context<'_>) -> Option<Pin<&mut (dyn AsyncWrite + Send + Sync + 'static)>> {
        self.write_waker.clone_from(cx.waker());
        _ = self.poll_completion();
        self.input.as_mut().map(Pin::as_mut)
    }
}

impl<Error: core::error::Error + Send + Sync + 'static> AsyncRead for Process<Error> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, target: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        self.read_waker.clone_from(cx.waker());
        let ended = self.poll_completion();
        let previous_length = target.filled().len();
        ready!(self.output.as_mut().poll_read(cx, target))?;
        if !self.check_exit_status || target.filled().len() > previous_length || target.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        drop(ready!(self.poll_close(cx)));
        ready!(ended);
        let Some(mut completion) = self.completion.take() else { return Poll::Ready(Ok(())) };
        let checked = ready!(completion.poll(cx)).and_then(|(status, stderr)| {
            let output = CommandOutput { status, stdout: Vec::new(), stderr: stderr.finish().into() };
            output.success(|| self.command.clone()).map_err(&self.refused)
        });
        Poll::Ready(checked.map(drop).map_err(io::Error::other))
    }
}

impl<Error: core::error::Error + Send + Sync + 'static> AsyncWrite for Process<Error> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> { self.poll_input(cx).ok_or(ErrorKind::BrokenPipe)?.poll_write(cx, bytes) }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { self.poll_input(cx).map_or(Poll::Ready(Ok(())), |input| input.poll_flush(cx)) }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.write_waker.clone_from(cx.waker());
        _ = self.poll_completion();
        self.poll_close(cx)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COMMANDS]

pub async fn run<Stop>(command: Command, streams: Streams<'_>, grace: Duration, stopped: impl Future<Output = Stop>) -> Result<Result<ExitStatus, Stop>, TerminalError> {
    let mut stopped = pin!(stopped);
    tokio::select! {
        biased;
        reason = &mut stopped => return Ok(Err(reason)),
        () = ready(()) => (),
    }
    match streams {
        Streams::Inherited => foreground::run(command, grace, stopped).await,
        Streams::Copied { input, stdout, stderr } => group::run(command, input, (stdout, stderr), grace, stopped).await.map_err(during("run the command")),
    }
}

#[must_use]
pub fn line(words: impl IntoIterator<Item: AsRef<OsStr>>) -> String {
    let words = words.into_iter().collect::<Vec<_>>();
    let quoted = Quoter::new().allow_nul(true).join(words.iter().map(|word| word.as_ref().as_encoded_bytes()));
    String::from_utf8_lossy_owned(quoted.unwrap_or_default())
}

fn spawn(command: &mut Command) -> io::Result<Child> {
    command.spawn().map_err(|source| {
        let (program, folder) = (command.as_std().get_program().display(), command.as_std().get_current_dir());
        let within = fmt::from_fn(|out| folder.map_or(Ok(()), |folder| write!(out, " in `{}`", folder.display())));
        io::Error::new(source.kind(), format!("could not start `{program}`{within}: {source}"))
    })
}

fn watchdog(script: &str, supervised: &Command, grace: Duration) -> Command {
    let mut command = Command::new("sh");
    let elevation = if is_elevated(supervised) { "sudo -n" } else { "" };
    command.args(["-c", script, "sh", &grace.as_secs_f64().to_string(), elevation]).current_dir("/").process_group(0);
    command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    command
}

fn is_elevated(command: &Command) -> bool { Path::new(command.as_std().get_program()).ends_with("sudo") }

fn pid(child: &Child) -> Option<Pid> { child.id().and_then(|id| Pid::from_raw(id.cast_signed())) }

// --- [PIPES]

#[must_use]
pub fn is_closed(source: &io::Error) -> bool { matches!(source.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::NotConnected) }

pub fn ignore_closed(written: io::Result<()>) -> io::Result<()> { written.or_else(|source| is_closed(&source).ok_or(source)) }

async fn drain_output<Received, Copied, Error>(receiving: impl Future<Output = Result<Received, Error>>, copying: impl Future<Output = Result<Copied, Error>>) -> Result<Received, Error> {
    let (mut receiving, mut copying) = (pin!(receiving), pin!(copying));
    tokio::select! {
        biased;
        received = &mut receiving => {
            let received = received?;
            copying.await.map(|_| received)
        }
        copied = &mut copying => {
            copied?;
            receiving.await
        }
    }
}

async fn relay_input_until<Received, Error: From<io::Error>>(
    input: impl AsyncRead,
    writer: Option<impl AsyncWrite>,
    receiving: impl Future<Output = Result<Received, Error>>,
) -> Result<Received, Error> {
    let Some(writer) = writer else { return receiving.await };
    let sending = async {
        copy_input(input, writer).await.map_err(|failure| failure.source)?;
        pending().await
    };
    tokio::select! {
        biased;
        received = receiving => received,
        failed = sending => failed,
    }
}
