use core::fmt;
use core::pin::Pin;
use core::task::{Context, Poll, ready};
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::io;
use std::sync::Arc;

use bytes::{Buf, Bytes};
use russh::client::{Config, Msg};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Sig};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::OwnedSemaphorePermit;
use tokio_util::sync::{ReusableBoxFuture, WaitForCancellationFutureOwned};

use crate::connection::Connection;
use crate::errors::{SignalExit, SshError, Unended};

const RAISED: [&str; 4] = ["sh", "-c", r#"test "$(id -u)" -eq 0 && exec "$@"; exec sudo -n "$@""#, "sh"];

#[derive(Debug, PartialEq, Eq)]
pub struct CommandOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Privilege {
    #[default]
    Login,
    Root,
}

impl Privilege {
    pub fn arguments<T: AsRef<OsStr>>(self, command: impl IntoIterator<Item = T>) -> impl Iterator<Item = OsString> {
        self.prefix().iter().copied().map(OsString::from).chain(command.into_iter().map(|word| word.as_ref().to_owned()))
    }

    const fn prefix(self) -> &'static [&'static str] {
        match self {
            Self::Login => &[],
            Self::Root => &RAISED,
        }
    }
}

impl CommandOutput {
    pub fn require_success(self, host: &str, command: impl FnOnce() -> String) -> Result<Self, SshError> {
        match self.status {
            0 => Ok(self),
            status => Err(exited(host, command(), status, &self.stderr)),
        }
    }
}

impl Connection {
    pub async fn run(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: &[u8], privilege: Privilege) -> Result<CommandOutput, SshError> {
        self.exchange(&self.command(command, privilege)?, async |write| write.data_bytes(Bytes::copy_from_slice(input)).await).await
    }

    pub async fn exec(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: &[u8], privilege: Privilege) -> Result<Vec<u8>, SshError> {
        let command = self.command(command, privilege)?;
        self.exchange(&command, async |write| write.data_bytes(Bytes::copy_from_slice(input)).await).await?.require_success(self.host(), || describe(&command)).map(|output| output.stdout)
    }

    pub async fn process(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, privilege: Privilege) -> Result<Process, SshError> {
        let command = self.command(command, privilege)?;
        let (read, channel) = self.command_session(&command).await?;
        Ok(Process::opened(read, channel, describe(&command)))
    }

    pub async fn subsystem(&self, name: &str) -> Result<Process, SshError> {
        let (mut read, mut channel) = self.session().await?;
        channel.interrupt = true;
        channel.write.request_subsystem(true, name).await.map_err(|source| self.failure("request a subsystem", source))?;
        let name = format!("subsystem {name}");
        acknowledge(&mut read, &mut channel, &name, Unended::Refused).await?;
        Ok(Process::opened(read, channel, name))
    }

    pub(crate) fn command(&self, arguments: impl IntoIterator<Item: AsRef<OsStr>>, privilege: Privilege) -> Result<Vec<u8>, SshError> {
        let mut words = arguments.into_iter().peekable();
        words.peek().filter(|word| !word.as_ref().is_empty()).ok_or(SshError::EmptyCommand)?;
        let prefix = match self.user() {
            "root" => &[][..],
            _ => privilege.prefix(),
        };
        let words = words.collect::<Vec<_>>();
        Ok(shlex::bytes::try_join(prefix.iter().map(|word| word.as_bytes()).chain(words.iter().map(|word| word.as_ref().as_encoded_bytes())))?)
    }

    pub(crate) async fn session(&self) -> Result<(SessionReader, ChannelGuard), SshError> {
        let permit = match self.sessions() {
            Some(limit) => tokio::select! {
                () = self.ended().cancelled() => Err(self.failure("open a session", russh::Error::Disconnect)),
                permit = limit.clone().acquire_owned() => permit.map(Some).map_err(|_| self.failure("open a session", russh::Error::Disconnect)),
            }?,
            None => None,
        };
        let (channel, permit) = self.channel(permit, async |connection| connection.handle().channel_open_session().await).await.map_err(|source| self.failure("open a session", source))?;
        let (read, write) = channel.split();
        let read = SessionReader { read, pending: VecDeque::new() };
        Ok((read, ChannelGuard { write: Arc::new(write), connection: self.clone(), permit, interrupt: false, closed: false, runtime: tokio::runtime::Handle::current() }))
    }

    async fn command_session(&self, command: &[u8]) -> Result<(SessionReader, ChannelGuard), SshError> {
        let (mut read, mut channel) = self.session().await?;
        channel.interrupt = true;
        channel.write.exec(true, command).await.map_err(|source| self.failure("request command execution", source))?;
        acknowledge(&mut read, &mut channel, &describe(command), Unended::Refused).await?;
        Ok((read, channel))
    }

    pub(crate) async fn exchange(&self, command: &[u8], input: impl AsyncFnOnce(&ChannelWriteHalf<Msg>) -> Result<(), russh::Error>) -> Result<CommandOutput, SshError> {
        let (mut read, mut channel) = self.command_session(command).await?;
        let write = channel.write.clone();
        let sending = async {
            match input(&write).await {
                Ok(()) => write.eof().await,
                Err(source) => Err(source),
            }
        };
        let mut receiving = core::pin::pin!(async {
            let (mut stdout, mut stderr, mut completion) = (Vec::new(), Vec::new(), Completion::Open);
            loop {
                match read.wait().await {
                    Some(ChannelMsg::Data { data }) => stdout.extend_from_slice(&data),
                    Some(ChannelMsg::ExtendedData { data, ext: 1 }) => stderr.extend_from_slice(&data),
                    Some(ChannelMsg::Close) | None => {
                        channel.closed = true;
                        break completion.result(&channel.connection, || describe(command), &stderr).map(|status| CommandOutput { stdout, stderr, status });
                    }
                    message => completion = completion.record(message),
                }
            }
        });
        tokio::select! {
            biased;
            outcome = &mut receiving => outcome,
            sent = sending => match sent {
                Ok(()) => receiving.await,
                Err(source) if !self.is_closed() => Err(self.failure("send command input", source)),
                Err(source) => match receiving.await {
                    Err(SshError::Unended { reason: Unended::Statusless, said, .. }) if said.is_empty() => Err(self.failure("send command input", source)),
                    outcome => outcome,
                },
            }
        }
    }
}

pub(crate) struct ChannelGuard {
    pub(crate) write: Arc<ChannelWriteHalf<Msg>>,
    pub(crate) connection: Connection,
    permit: Option<OwnedSemaphorePermit>,
    pub(crate) interrupt: bool,
    pub(crate) closed: bool,
    runtime: tokio::runtime::Handle,
}

impl Drop for ChannelGuard {
    fn drop(&mut self) {
        if !self.closed && !self.connection.is_closed() {
            let (write, interrupt, permit) = (self.write.clone(), self.interrupt, self.permit.take());
            self.runtime.spawn(async move {
                if interrupt {
                    drop(write.signal(Sig::TERM).await);
                }
                let result = write.close().await;
                drop(permit);
                result.unwrap_or_else(|error| tracing::debug!(%error, "could not close an abandoned SSH session"));
            });
        }
    }
}

pub(crate) struct SessionReader {
    read: ChannelReadHalf,
    pending: VecDeque<ChannelMsg>,
}

impl SessionReader {
    pub(crate) async fn wait(&mut self) -> Option<ChannelMsg> {
        match self.pending.pop_front() {
            Some(message) => Some(message),
            None => self.read.wait().await,
        }
    }
}

pub(crate) async fn acknowledge(read: &mut SessionReader, channel: &mut ChannelGuard, command: &str, refusal: Unended) -> Result<(), SshError> {
    let limit = Config::default().channel_buffer_size;
    loop {
        match read.read.wait().await {
            Some(ChannelMsg::Success) => break Ok(()),
            Some(ChannelMsg::Failure) => {
                channel.interrupt = false;
                let stderr: Vec<_> = read
                    .pending
                    .iter()
                    .filter_map(|message| match message {
                        ChannelMsg::ExtendedData { data, ext: 1 } => Some(data),
                        _ => None,
                    })
                    .flatten()
                    .copied()
                    .collect();
                break Err(unended(&channel.connection, command.to_owned(), refusal, &stderr));
            }
            Some(ChannelMsg::Close) | None => {
                channel.closed = true;
                break Err(channel.connection.failure("receive the SSH channel request reply", russh::Error::Disconnect));
            }
            Some(ChannelMsg::WindowAdjusted { .. }) => (),
            Some(message) if read.pending.len() < limit => read.pending.push_back(message),
            Some(_) => break Err(channel.connection.failure("receive the SSH channel request reply", russh::Error::Inconsistent)),
        }
    }
}

pub(crate) enum Completion {
    Open,
    Status(u32),
    Signal(SignalExit),
    Refused,
}

impl Completion {
    pub(crate) fn record(self, message: Option<ChannelMsg>) -> Self {
        match (self, message) {
            (Self::Open, Some(ChannelMsg::ExitStatus { exit_status })) => Self::Status(exit_status),
            (Self::Open, Some(ChannelMsg::ExitSignal { signal_name, core_dumped, error_message, lang_tag })) =>
                Self::Signal(SignalExit { signal: signal_name, core_dumped, message: error_message, language: lang_tag }),
            (Self::Open, Some(ChannelMsg::Failure)) => Self::Refused,
            (previous, _) => previous,
        }
    }

    pub(crate) fn result(&self, connection: &Connection, command: impl FnOnce() -> String, stderr: &[u8]) -> Result<u32, SshError> {
        let host = connection.host();
        match self {
            Self::Status(status) => Ok(*status),
            Self::Signal(exit) => Err(SshError::Signalled { host: host.to_owned(), command: command(), exit: Box::new(exit.clone()), said: String::from_utf8_lossy(stderr).into_owned() }),
            Self::Refused => Err(unended(connection, command(), Unended::Refused, stderr)),
            Self::Open => Err(unended(connection, command(), Unended::Statusless, stderr)),
        }
    }
}

pub(crate) fn describe(command: &[u8]) -> String { String::from_utf8_lossy(command).into_owned() }

fn exited(host: &str, command: String, status: u32, stderr: &[u8]) -> SshError { SshError::Exited { host: host.to_owned(), command, status, said: String::from_utf8_lossy(stderr).into_owned() } }

fn unended(connection: &Connection, command: String, reason: Unended, stderr: &[u8]) -> SshError {
    let source = match reason {
        Unended::Statusless => connection.disconnect_cause(),
        Unended::Refused | Unended::Terminal => None,
    };
    SshError::Unended { host: connection.host().to_owned(), command, reason, said: String::from_utf8_lossy(stderr).into_owned(), source }
}

#[must_use]
pub struct Process {
    channel: ChannelGuard,
    input: ProcessInput,
    reading: ReusableBoxFuture<'static, (SessionReader, Option<ChannelMsg>)>,
    command: String,
    stderr: VecDeque<u8>,
    diagnostic_limit: usize,
    output: Bytes,
    completion: Completion,
    output_ended: bool,
    checked: bool,
    reported: bool,
    shutdown_error: Option<io::Error>,
}

enum ProcessInput {
    Open { write: Pin<Box<dyn AsyncWrite + Send>>, ended: Pin<Box<WaitForCancellationFutureOwned>> },
    Closing(Pin<Box<dyn Future<Output = Result<(), russh::Error>> + Send>>),
    Closed,
}

impl fmt::Debug for Process {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Process").field("host", &self.channel.connection.host()).field("checked_eof", &self.checked).finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputChunk {
    Stdout(Bytes),
    Stderr(Bytes),
}

impl Process {
    fn opened(read: SessionReader, channel: ChannelGuard, command: String) -> Self {
        let input = ProcessInput::Open {
            write: Box::pin(channel.write.make_writer()),
            ended: Box::pin(channel.connection.ended().clone().cancelled_owned()),
        };
        Self {
            channel,
            input,
            reading: ReusableBoxFuture::new(receive(read)),
            command,
            stderr: VecDeque::new(),
            diagnostic_limit: Config::default().maximum_packet_size as usize,
            output: Bytes::new(),
            completion: Completion::Open,
            output_ended: false,
            checked: false,
            reported: false,
            shutdown_error: None,
        }
    }

    pub fn checked_eof(self) -> Self { Self { checked: true, ..self } }

    pub async fn signal(&self, signal: Sig) -> Result<(), SshError> { self.channel.write.signal(signal).await.map_err(|source| self.channel.connection.failure("signal the remote process", source)) }

    pub async fn next_output(&mut self) -> Option<OutputChunk> {
        core::future::poll_fn(|cx| {
            loop {
                match (self.output.is_empty(), self.channel.closed) {
                    (false, _) => break Poll::Ready(Some(OutputChunk::Stdout(core::mem::take(&mut self.output)))),
                    (true, true) => break Poll::Ready(None),
                    (true, false) =>
                        if let Some(chunk) = ready!(self.poll_message(cx)) {
                            break Poll::Ready(Some(chunk));
                        },
                }
            }
        })
        .await
    }

    pub async fn wait(mut self) -> Result<u32, SshError> {
        let status = core::future::poll_fn(|cx| self.poll_closing(cx)).await?;
        match self.shutdown_error.take() {
            Some(source) if status == 0 => Err(SshError::Input { host: self.channel.connection.host().to_owned(), command: self.command, source }),
            _ => Ok(status),
        }
    }

    pub async fn wait_success(mut self) -> Result<(), SshError> {
        let status = core::future::poll_fn(|cx| self.poll_closing(cx)).await?;
        let failure = self.shutdown_error.take();
        self.success(status).and_then(|()| match failure {
            Some(source) => Err(SshError::Input { host: self.channel.connection.host().to_owned(), command: self.command, source }),
            None => Ok(()),
        })
    }

    fn poll_closing(&mut self, cx: &mut Context<'_>) -> Poll<Result<u32, SshError>> {
        let finished = self.poll_finished(cx);
        if self.channel.closed {
            self.input = ProcessInput::Closed;
            return finished;
        }
        if !matches!(self.input, ProcessInput::Closed)
            && let Poll::Ready(result) = Pin::new(&mut *self).poll_shutdown(cx)
        {
            self.shutdown_error = result.err();
        }
        Poll::Pending
    }

    fn success(&mut self, status: u32) -> Result<(), SshError> {
        match status {
            0 => Ok(()),
            status => Err(exited(self.channel.connection.host(), self.command.clone(), status, self.stderr.make_contiguous())),
        }
    }

    fn poll_finished(&mut self, cx: &mut Context<'_>) -> Poll<Result<u32, SshError>> {
        while !self.channel.closed {
            drop(ready!(self.poll_message(cx)));
        }
        Poll::Ready(self.completion.result(&self.channel.connection, || self.command.clone(), self.stderr.make_contiguous()))
    }

    fn poll_message(&mut self, cx: &mut Context<'_>) -> Poll<Option<OutputChunk>> {
        let (read, message) = ready!(self.reading.poll(cx));
        self.reading.set(receive(read));
        let chunk = match message {
            Some(ChannelMsg::Data { data }) => Some(OutputChunk::Stdout(data)),
            Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                let size = self.diagnostic_limit;
                let first = data.len().saturating_sub(size);
                let overflow = (self.stderr.len() + data.len().min(size)).saturating_sub(size);
                self.stderr.drain(..overflow);
                self.stderr.extend(data.iter().copied().skip(first));
                Some(OutputChunk::Stderr(data))
            }
            Some(ChannelMsg::Eof) => {
                self.output_ended = true;
                None
            }
            Some(ChannelMsg::Close) | None => {
                self.output_ended = true;
                self.channel.closed = true;
                None
            }
            message => {
                self.completion = core::mem::replace(&mut self.completion, Completion::Open).record(message);
                None
            }
        };
        Poll::Ready(chunk)
    }
}

async fn receive(mut read: SessionReader) -> (SessionReader, Option<ChannelMsg>) {
    let message = read.wait().await;
    (read, message)
}

impl AsyncRead for Process {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, target: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        loop {
            match (target.remaining(), self.output.len(), self.output_ended, self.checked, self.reported) {
                (0, _, _, _, _) | (_, 0, true, false, _) | (_, 0, true, _, true) => break Poll::Ready(Ok(())),
                (remaining, available @ 1.., _, _, _) => {
                    target.put_slice(&self.output.copy_to_bytes(remaining.min(available)));
                    break Poll::Ready(Ok(()));
                }
                (_, _, false, _, _) => match ready!(self.poll_message(cx)) {
                    Some(OutputChunk::Stdout(data)) => self.output = data,
                    Some(OutputChunk::Stderr(_)) | None => (),
                },
                (_, _, true, true, false) => {
                    let completion = ready!(self.poll_closing(cx));
                    let failure = self.shutdown_error.take();
                    self.reported = true;
                    break Poll::Ready(completion.and_then(|status| self.success(status)).map_err(io::Error::other).and(failure.map_or(Ok(()), Err)));
                }
            }
        }
    }
}

impl AsyncWrite for Process {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        let closed = self.channel.closed || self.channel.connection.is_closed();
        match (bytes, &mut self.input, closed) {
            ([], _, _) => Poll::Ready(Ok(0)),
            (_, ProcessInput::Open { write, ended }, false) => match write.as_mut().poll_write(cx, bytes) {
                Poll::Pending => match ended.as_mut().poll(cx) {
                    Poll::Ready(()) => Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
                    Poll::Pending => Poll::Pending,
                },
                Poll::Ready(sent) => Poll::Ready(sent),
            },
            (_, _, _) => Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.input {
            ProcessInput::Open { write, .. } => write.as_mut().poll_flush(cx),
            ProcessInput::Closing(_) | ProcessInput::Closed => Poll::Ready(Ok(())),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.channel.closed {
            self.input = ProcessInput::Closed;
        }
        loop {
            match &mut self.input {
                ProcessInput::Open { .. } => {
                    let write = self.channel.write.clone();
                    self.input = ProcessInput::Closing(Box::pin(async move { write.eof().await }));
                }
                ProcessInput::Closing(sent) => {
                    let result = ready!(sent.as_mut().poll(cx)).map_err(|source| io::Error::other(self.channel.connection.failure("close process input", source)));
                    self.input = ProcessInput::Closed;
                    break Poll::Ready(result);
                }
                ProcessInput::Closed => break Poll::Ready(Ok(())),
            }
        }
    }
}
