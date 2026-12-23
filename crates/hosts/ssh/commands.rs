use core::fmt;
use core::future::poll_fn;
use core::pin::Pin;
use core::task::{Context, Poll, ready};
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::io;
use std::sync::Arc;

use bytes::{Buf, Bytes};
use russh::client::{Config, Msg};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Sig};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::OwnedSemaphorePermit;
use tokio_util::sync::{ReusableBoxFuture, WaitForCancellationFutureOwned};

use crate::client::Client;
use crate::errors::{ExitSignal, NoExitStatus, SshError};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [COMMANDS]

#[derive(Debug, PartialEq, Eq)]
pub struct CommandOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: u32,
}

impl CommandOutput {
    fn require_success(self, host: &str, command: impl FnOnce() -> String) -> Result<Self, SshError> {
        match self.status {
            0 => Ok(self),
            status => Err(SshError::Exited { host: host.to_owned(), command: command(), status, stderr: String::from_utf8_lossy_owned(self.stderr) }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputChunk {
    Stdout(Bytes),
    Stderr(Bytes),
}

// --- [PROCESSES]

#[must_use]
pub struct Process {
    input: Option<Pin<Box<dyn AsyncWrite + Send>>>,
    ended: Pin<Box<WaitForCancellationFutureOwned>>,
    reading: ReusableBoxFuture<'static, (Session, Event)>,
    write: Arc<ChannelWriteHalf<Msg>>,
    connection: Client,
    command: String,
    output: Bytes,
    stderr: VecDeque<u8>,
    output_ended: bool,
    checked: bool,
    closing_input: bool,
    completion: Option<Completion>,
    shutdown_error: Option<io::Error>,
}

impl fmt::Debug for Process {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Process").field("host", &self.connection.host()).field("fail_on_exit_status", &self.checked).finish_non_exhaustive()
    }
}

impl AsyncRead for Process {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, target: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if self.closing_input && target.remaining() != 0 {
            self.poll_input_end(cx);
        }
        loop {
            match (target.remaining(), self.output.len(), self.output_ended, self.checked) {
                (0, ..) | (_, 0, true, false) => break Poll::Ready(Ok(())),
                (remaining, available @ 1.., ..) => {
                    target.put_slice(&self.output.copy_to_bytes(remaining.min(available)));
                    break Poll::Ready(Ok(()));
                }
                (_, _, false, _) =>
                    if let Some(OutputChunk::Stdout(data)) = ready!(self.poll_event(cx)) {
                        self.output = data;
                    },
                (_, _, true, true) => {
                    let status = ready!(self.poll_closed(cx));
                    self.checked = false;
                    self.success(status.map_err(io::Error::other)?).map_err(io::Error::other)?;
                    break Poll::Ready(self.input_result().map_err(io::Error::other));
                }
            }
        }
    }
}

impl AsyncWrite for Process {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        let open = !self.closing_input && self.completion.is_none() && !self.connection.is_closed();
        match &mut self.input {
            _ if bytes.is_empty() => Poll::Ready(Ok(0)),
            Some(write) if open => match write.as_mut().poll_write(cx, bytes) {
                Poll::Pending => self.ended.as_mut().poll(cx).map(|()| Err(io::ErrorKind::BrokenPipe.into())),
                sent @ Poll::Ready(_) => sent,
            },
            _ => Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> { Poll::Ready(Ok(())) }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let closed = match &mut self.input {
            Some(write) => ready!(write.as_mut().poll_shutdown(cx)),
            None => Ok(()),
        };
        self.input = None;
        Poll::Ready(closed)
    }
}

impl Process {
    fn opened(session: Session, command: String) -> Self {
        let (write, connection) = (session.write.clone(), session.connection.clone());
        Self {
            input: Some(Box::pin(write.make_writer())),
            ended: Box::pin(connection.ended().clone().cancelled_owned()),
            reading: ReusableBoxFuture::new(session.advance()),
            write,
            connection,
            command,
            output: Bytes::new(),
            stderr: VecDeque::new(),
            output_ended: false,
            checked: false,
            closing_input: false,
            completion: None,
            shutdown_error: None,
        }
    }

    pub fn fail_on_exit_status(self) -> Self { Self { checked: true, ..self } }

    pub fn without_input(self) -> Self { Self { closing_input: true, ..self } }

    pub async fn signal(&self, signal: Sig) -> Result<(), SshError> { self.write.signal(signal).await.map_err(|source| self.connection.failure("signal the remote process", source)) }

    pub async fn next_output(&mut self) -> Option<OutputChunk> {
        poll_fn(|cx| {
            if self.closing_input {
                self.poll_input_end(cx);
            }
            while self.output.is_empty() && self.completion.is_none() {
                if let Some(chunk) = ready!(self.poll_event(cx)) {
                    return Poll::Ready(Some(chunk));
                }
            }
            Poll::Ready((!self.output.is_empty()).then(|| OutputChunk::Stdout(core::mem::take(&mut self.output))))
        })
        .await
    }

    pub async fn wait(mut self) -> Result<u32, SshError> {
        match poll_fn(|cx| self.poll_closed(cx)).await? {
            0 => self.input_result().map(|()| 0),
            status => Ok(status),
        }
    }

    pub async fn wait_success(mut self) -> Result<(), SshError> {
        let status = poll_fn(|cx| self.poll_closed(cx)).await?;
        self.success(status)?;
        self.input_result()
    }

    fn input_result(&mut self) -> Result<(), SshError> {
        self.shutdown_error.take().map_or(Ok(()), |source| Err(SshError::Input { host: self.connection.host().to_owned(), command: self.command.clone(), source }))
    }

    fn success(&mut self, status: u32) -> Result<(), SshError> {
        match status {
            0 => Ok(()),
            status =>
                Err(SshError::Exited { host: self.connection.host().to_owned(), command: self.command.clone(), status, stderr: String::from_utf8_lossy(self.stderr.make_contiguous()).into_owned() }),
        }
    }

    fn poll_closed(&mut self, cx: &mut Context<'_>) -> Poll<Result<u32, SshError>> {
        self.poll_input_end(cx);
        while self.completion.is_none() {
            drop(ready!(self.poll_event(cx)));
        }
        let stderr = self.stderr.make_contiguous();
        Poll::Ready(self.completion.as_ref().unwrap_or(&Completion::Open).result(&self.connection, || self.command.clone(), stderr))
    }

    fn poll_input_end(&mut self, cx: &mut Context<'_>) {
        if self.completion.is_none()
            && self.input.is_some()
            && !self.connection.is_closed()
            && let Poll::Ready(closed) = Pin::new(&mut *self).poll_shutdown(cx)
        {
            self.shutdown_error = closed.err();
        }
    }

    fn poll_event(&mut self, cx: &mut Context<'_>) -> Poll<Option<OutputChunk>> {
        let (session, event) = ready!(self.reading.poll(cx));
        self.reading.set(session.advance());
        Poll::Ready(match event {
            Event::Output(chunk) => {
                if let OutputChunk::Stderr(data) = &chunk {
                    let limit = Config::default().maximum_packet_size as usize;
                    let kept = data.get(data.len().saturating_sub(limit)..).unwrap_or_default();
                    self.stderr.drain(..(self.stderr.len() + kept.len()).saturating_sub(limit));
                    self.stderr.extend(kept);
                }
                Some(chunk)
            }
            Event::OutputEnded => {
                self.output_ended = true;
                None
            }
            Event::Closed(completion) => {
                self.output_ended = true;
                self.completion.get_or_insert(completion);
                None
            }
        })
    }
}

// --- [SESSIONS]

pub(crate) enum Event {
    Output(OutputChunk),
    OutputEnded,
    Closed(Completion),
}

pub(crate) struct Session {
    read: ChannelReadHalf,
    pending: VecDeque<ChannelMsg>,
    completion: Completion,
    pub(crate) write: Arc<ChannelWriteHalf<Msg>>,
    pub(crate) connection: Client,
    permit: Option<OwnedSemaphorePermit>,
    pub(crate) interrupt: bool,
    closed: bool,
    runtime: tokio::runtime::Handle,
}

impl Drop for Session {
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

impl Session {
    pub(crate) async fn acknowledge(&mut self, command: &str, refusal: NoExitStatus) -> Result<(), SshError> {
        const REPLY: &str = "receive the SSH channel request reply";
        let limit = Config::default().channel_buffer_size;
        loop {
            match self.read.wait().await {
                Some(ChannelMsg::Success) => break Ok(()),
                Some(ChannelMsg::Failure) => {
                    self.interrupt = false;
                    let stderr = self.pending.iter().filter_map(|message| if let ChannelMsg::ExtendedData { data, ext: 1 } = message { Some(data.as_ref()) } else { None });
                    break Err(unended(&self.connection, command.to_owned(), refusal, &stderr.collect::<Vec<_>>().concat()));
                }
                Some(ChannelMsg::Close) | None => {
                    self.closed = true;
                    break Err(self.connection.failure(REPLY, russh::Error::Disconnect));
                }
                Some(ChannelMsg::WindowAdjusted { .. }) => (),
                Some(message) if self.pending.len() < limit => self.pending.push_back(message),
                Some(_) => break Err(self.connection.failure(REPLY, russh::Error::Inconsistent)),
            }
        }
    }

    pub(crate) async fn event(&mut self) -> Event {
        loop {
            let message = match self.pending.pop_front() {
                Some(message) => Some(message),
                None => self.read.wait().await,
            };
            let ended = match message {
                Some(ChannelMsg::Data { data }) => return Event::Output(OutputChunk::Stdout(data)),
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => return Event::Output(OutputChunk::Stderr(data)),
                Some(ChannelMsg::Eof) => return Event::OutputEnded,
                Some(ChannelMsg::Close) | None => {
                    self.closed = true;
                    drop(self.permit.take());
                    return Event::Closed(core::mem::replace(&mut self.completion, Completion::Open));
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => Completion::Status(exit_status),
                Some(ChannelMsg::ExitSignal { signal_name, core_dumped, error_message, lang_tag }) =>
                    Completion::Signal(ExitSignal { signal: signal_name, core_dumped, message: error_message, language: lang_tag }),
                Some(ChannelMsg::Failure) => Completion::Refused,
                Some(_) => continue,
            };
            if matches!(self.completion, Completion::Open) {
                self.completion = ended;
            }
        }
    }

    async fn advance(mut self) -> (Self, Event) {
        let event = self.event().await;
        (self, event)
    }
}

pub(crate) enum Completion {
    Open,
    Status(u32),
    Signal(ExitSignal),
    Refused,
}

impl Completion {
    pub(crate) fn result(&self, connection: &Client, command: impl FnOnce() -> String, stderr: &[u8]) -> Result<u32, SshError> {
        match self {
            Self::Status(status) => Ok(*status),
            Self::Signal(exit) =>
                Err(SshError::Signalled { host: connection.host().to_owned(), command: command(), exit: Box::new(exit.clone()), stderr: String::from_utf8_lossy(stderr).into_owned() }),
            Self::Refused => Err(unended(connection, command(), NoExitStatus::Refused, stderr)),
            Self::Open => Err(unended(connection, command(), NoExitStatus::Missing, stderr)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn run(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: impl AsyncRead + Unpin) -> Result<CommandOutput, SshError> { self.exchange(&quoted(command)?, input).await }

    pub async fn exec(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: impl AsyncRead + Unpin) -> Result<Vec<u8>, SshError> {
        let command = quoted(command)?;
        self.exchange(&command, input).await?.require_success(self.host(), || describe(&command)).map(|output| output.stdout)
    }

    pub async fn process(&self, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Process, SshError> {
        let command = quoted(command)?;
        Ok(Process::opened(self.command_session(&command).await?, describe(&command)))
    }

    pub async fn subsystem(&self, name: &str) -> Result<Process, SshError> {
        let mut session = self.session().await?;
        session.interrupt = true;
        session.write.request_subsystem(true, name).await.map_err(|source| self.failure("request a subsystem", source))?;
        let name = format!("subsystem {name}");
        session.acknowledge(&name, NoExitStatus::Refused).await?;
        Ok(Process::opened(session, name))
    }

    pub(crate) async fn session(&self) -> Result<Session, SshError> {
        let disconnected = || self.failure("open a session", russh::Error::Disconnect);
        let permit = match self.sessions() {
            Some(limit) => tokio::select! {
                () = self.ended().cancelled() => Err(disconnected()),
                permit = limit.clone().acquire_owned() => permit.map(Some).map_err(|_| disconnected()),
            }?,
            None => None,
        };
        let (channel, permit) = self.channel(permit, async |connection| connection.handle().channel_open_session().await).await.map_err(|source| self.failure("open a session", source))?;
        let (read, write) = channel.split();
        let runtime = tokio::runtime::Handle::current();
        Ok(Session { read, pending: VecDeque::new(), completion: Completion::Open, write: Arc::new(write), connection: self.clone(), permit, interrupt: false, closed: false, runtime })
    }

    async fn command_session(&self, command: &[u8]) -> Result<Session, SshError> {
        let mut session = self.session().await?;
        session.interrupt = true;
        session.write.exec(true, command).await.map_err(|source| self.failure("request command execution", source))?;
        session.acknowledge(&describe(command), NoExitStatus::Refused).await?;
        Ok(session)
    }

    async fn exchange(&self, command: &[u8], input: impl AsyncRead + Unpin) -> Result<CommandOutput, SshError> {
        let mut session = self.command_session(command).await?;
        let write = session.write.clone();
        let sending = async {
            write.data(input).await?;
            write.eof().await
        };
        let mut receiving = core::pin::pin!(async {
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            loop {
                match session.event().await {
                    Event::Output(OutputChunk::Stdout(data)) => stdout.extend_from_slice(&data),
                    Event::Output(OutputChunk::Stderr(data)) => stderr.extend_from_slice(&data),
                    Event::OutputEnded => (),
                    Event::Closed(completion) => break completion.result(self, || describe(command), &stderr).map(|status| CommandOutput { stdout, stderr, status }),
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
                    Err(SshError::NoExitStatus { reason: NoExitStatus::Missing, stderr, .. }) if stderr.is_empty() => Err(self.failure("send command input", source)),
                    outcome => outcome,
                },
            }
        }
    }
}

pub(crate) fn quoted(arguments: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Vec<u8>, SshError> {
    let words = arguments.into_iter().collect::<Vec<_>>();
    let named = words.first().is_some_and(|program| !program.as_ref().is_empty());
    let line = shlex::bytes::try_join(words.iter().map(|word| word.as_ref().as_encoded_bytes())).ok().filter(|_| named);
    line.ok_or_else(|| SshError::Argument { found: words.iter().map(|word| word.as_ref().display().to_string()).collect::<Vec<_>>().join(" ") })
}

pub(crate) fn describe(command: &[u8]) -> String { String::from_utf8_lossy(command).into_owned() }

fn unended(connection: &Client, command: String, reason: NoExitStatus, stderr: &[u8]) -> SshError {
    let source = match reason {
        NoExitStatus::Missing => connection.disconnect_cause(),
        NoExitStatus::Refused | NoExitStatus::Terminal => None,
    };
    SshError::NoExitStatus { host: connection.host().to_owned(), command, reason, stderr: String::from_utf8_lossy(stderr).into_owned(), source }
}
