use core::mem::DropGuard;
use core::ops::ControlFlow;
use core::time::Duration;
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::sync::Arc;

use futures::FutureExt;
use nix::sys::signal::Signal;
use russh::client::{Config, Msg};
use russh::{Channel, ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Sig};
use tokio::io::{AsyncRead, AsyncWrite, duplex, sink};
use tokio::runtime::Handle;
use tokio::sync::OwnedSemaphorePermit;
use tokio::time::timeout;
use zirbana_terminal::TerminalError;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::console::OutputStreams;
use zirbana_terminal::process::{CommandOutput, ExitStatus, Process, line};

use crate::client::{CancellableStream, Client};
use crate::errors::{NoExitStatus, SshError};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Session {
    read: ChannelReadHalf,
    pub(crate) write: Arc<ChannelWriteHalf<Msg>>,
    refusals: VecDeque<NoExitStatus>,
    is_running: bool,
    connection: Client,
    runtime: Handle,
    _place: OwnedSemaphorePermit,
}

impl Session {
    pub(crate) async fn request(&mut self, operation: &'static str, refusal: NoExitStatus, sending: impl Future<Output = Result<(), russh::Error>>) -> Result<(), SshError> {
        sending.await.map_err(|source| self.connection.failure(operation, source))?;
        self.is_running = refusal == NoExitStatus::Refused;
        self.refusals.push_back(refusal);
        Ok(())
    }

    pub(crate) async fn relay(
        &mut self,
        output: &mut OutputStreams<impl AsyncWrite + Unpin, impl AsyncWrite + Unpin>,
        unread: ControlFlow<ExitStatus>,
    ) -> Result<Result<ExitStatus, NoExitStatus>, TerminalError> {
        let mut completion = Err(NoExitStatus::Missing);
        loop {
            let message = self.read.wait().await;
            let is_printed = matches!(message, Some(ChannelMsg::Data { .. } | ChannelMsg::ExtendedData { .. }));
            match message {
                Some(ChannelMsg::Data { data }) => output.stdout(&data).await?,
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => output.stderr(&data).await?,
                Some(ChannelMsg::Eof) => output.close_stdout(),
                Some(ChannelMsg::Success) => drop(self.refusals.pop_front()),
                Some(ChannelMsg::Failure) => {
                    let refusal = self.refusals.pop_front().unwrap_or(NoExitStatus::Refused);
                    self.is_running &= refusal != NoExitStatus::Refused;
                    return Ok(Err(refusal));
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => completion = completion.or(Ok(ExitStatus::Exited(exit_status))),
                Some(ChannelMsg::ExitSignal { signal_name, error_message, .. }) => {
                    completion = completion.or_else(|_| signalled(signal_name));
                    output.stderr(error_message.as_bytes()).await?;
                }
                None if !output.has_closed_stream() => return Ok(Err(NoExitStatus::Missing)),
                Some(ChannelMsg::Close) | None => return Ok(completion),
                Some(_) => (),
            }
            if let ControlFlow::Break(status) = unread
                && is_printed
                && output.has_closed_stream()
            {
                return Ok(Ok(status));
            }
        }
    }

    pub(crate) fn unended(&self, command: String, reason: NoExitStatus, stderr: &[u8]) -> SshError {
        let source = self.connection.0.state.failure.get().filter(|_| reason == NoExitStatus::Missing).cloned();
        SshError::NoExitStatus { host: self.connection.host().to_owned(), command, reason, stderr: String::from_utf8_lossy(stderr.trim_ascii_end()).into_owned(), source }
    }

    fn abandon(self) {
        let (connection, runtime) = (self.connection.clone(), self.runtime.clone());
        drop(connection.0.closing.spawn_on(self.end(), &runtime));
    }

    async fn end(mut self) {
        const GRACE: Duration = Duration::from_secs(5);
        if self.is_running {
            drop(self.write.signal(Sig::TERM).await);
            drop(self.write.eof().await);
            drop(timeout(GRACE, self.relay(&mut OutputStreams::new(sink(), sink()), ControlFlow::Continue(()))).await);
        }
        drop(self.write.close().await);
        drop(self.connection.ping().await);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COMMANDS]

impl Client {
    pub async fn run(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: impl AsyncRead) -> Result<CommandOutput, SshError> { self.process(command).await?.output(input).await }

    pub async fn exec(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: impl AsyncRead) -> Result<Vec<u8>, SshError> { self.process(command).await?.success(input).await }

    pub async fn process(&self, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Process<SshError>, SshError> {
        let line = quoted(command)?;
        started(self.session().await?, line).await
    }

    pub async fn hold(&self, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Process<SshError>, SshError> {
        const HELD_AND_FREE: u32 = 2;
        let line = quoted(command)?;
        let session = match self.0.places.clone().try_acquire_many_owned(HELD_AND_FREE).ok().and_then(|mut places| places.split(1)) {
            Some(place) => self.occupied(place).await?,
            None => self.reconnect().await?.session().await?,
        };
        started(session, line).await
    }

    pub async fn subsystem(&self, name: &str) -> Result<Process<SshError>, SshError> {
        let mut session = self.session().await?;
        let write = session.write.clone();
        session.request("request a subsystem", NoExitStatus::Refused, write.request_subsystem(true, name)).await?;
        Ok(process(session, format!("subsystem {name}")))
    }
}

async fn started(mut session: DropGuard<Session, fn(Session)>, line: Vec<u8>) -> Result<Process<SshError>, SshError> {
    let (name, write) = (String::from_utf8_lossy(&line).into_owned(), session.write.clone());
    session.request("request command execution", NoExitStatus::Refused, write.exec(true, line)).await?;
    Ok(process(session, name))
}

fn process(mut session: DropGuard<Session, fn(Session)>, command: String) -> Process<SshError> {
    let input = CancellableStream::new(session.write.make_writer(), session.connection.0.state.clone());
    let (output, sink) = duplex(Config::default().maximum_packet_size as usize);
    let (host, name) = (session.connection.host().to_owned(), command.clone());
    let ending = async move {
        let mut stderr = Capture::default();
        let relayed = session.relay(&mut OutputStreams::new(sink, &mut stderr), ControlFlow::Continue(())).await;
        match relayed.map_err(|source| SshError::ShellIo { host: session.connection.host().to_owned(), source })? {
            Ok(status) => Ok((status, stderr)),
            Err(reason) => Err(session.unended(name, reason, &Vec::<u8>::from(stderr.finish()))),
        }
    };
    Process::new(command, input, output, ending, move |source| SshError::Command { host: host.clone(), source })
}

pub(crate) fn quoted(arguments: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Vec<u8>, SshError> {
    let words = arguments.into_iter().collect::<Vec<_>>();
    let joined = shlex::bytes::try_join(words.iter().map(|word| word.as_ref().as_encoded_bytes()));
    let is_named = words.first().is_some_and(|program| !program.as_ref().is_empty());
    joined.ok().filter(|_| is_named).ok_or_else(|| SshError::Argument { found: line(&words) })
}

fn signalled(signal: Sig) -> Result<ExitStatus, NoExitStatus> {
    let name = match signal {
        Sig::Custom(name) => name,
        named => format!("{named:?}"),
    };
    format!("SIG{name}").parse::<Signal>().map(|native| ExitStatus::Signalled(native as i32)).map_err(|_| NoExitStatus::Signal(name))
}

// --- [SESSIONS]

impl Client {
    pub(crate) async fn session(&self) -> Result<DropGuard<Session, fn(Session)>, SshError> {
        let waiting = self.0.places.clone().acquire_owned();
        let place = self.0.state.ended.run_until_cancelled(waiting).await.and_then(Result::ok).ok_or_else(|| self.failure("open a session", russh::Error::Disconnect))?;
        self.occupied(place).await
    }

    async fn occupied(&self, place: OwnedSemaphorePermit) -> Result<DropGuard<Session, fn(Session)>, SshError> {
        let connection = self.clone();
        let opening = tokio::spawn(async move {
            let (read, write) = connection.opened().await?.split();
            if connection.0.places.available_permits() > 0 {
                let ahead = connection.clone();
                connection.0.spare.lock().await.get_or_insert_with(|| tokio::spawn(async move { ahead.0.handle.channel_open_session().await }));
            }
            let session = Session { read, write: Arc::new(write), refusals: VecDeque::new(), is_running: false, connection, runtime: Handle::current(), _place: place };
            Ok(DropGuard::new(session, Session::abandon as fn(Session)))
        });
        opening.await.unwrap_or(Err(russh::Error::Disconnect)).map_err(|source| self.failure("open a session", source))
    }

    async fn opened(&self) -> Result<Channel<Msg>, russh::Error> {
        match self.opened_ahead().await {
            Some(channel) => Ok(channel),
            None => match self.0.handle.channel_open_session().await {
                Err(refused) => self.opened_ahead().await.ok_or(refused),
                opened => opened,
            },
        }
    }

    async fn opened_ahead(&self) -> Option<Channel<Msg>> {
        let opening = self.0.spare.lock().await.take()?;
        let mut channel = opening.await.ok()?.ok()?;
        channel.wait().now_or_never().is_none().then_some(channel)
    }
}
