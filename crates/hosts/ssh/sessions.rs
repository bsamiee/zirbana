use core::{mem::DropGuard, time::Duration};
use std::{ffi::OsStr, io, sync::Arc};

use nix::sys::signal::Signal;
use russh::client::{Config, Msg};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Sig};
use tokio::io::{AsyncRead, AsyncWrite, duplex, sink};
use tokio::{runtime::Handle, sync::OwnedSemaphorePermit, time::timeout};
use zirbana_terminal::process::{CommandOutput, ExitStatus, Process, line};
use zirbana_terminal::{TerminalError, capture::Capture, console::OutputStreams};

use crate::client::{CancellableStream, Client};
use crate::errors::{NoExitStatus, SshError};

// --- [TYPES] ---------------------------------------------------------------------------

enum ChannelState {
    Open,
    Running,
    Closed,
}

pub(crate) struct Session {
    read: ChannelReadHalf,
    pub(crate) write: Arc<ChannelWriteHalf<Msg>>,
    pub(crate) terminal_pending: bool,
    state: ChannelState,
    connection: Client,
    runtime: Handle,
    _slot: OwnedSemaphorePermit,
}

impl Session {
    pub(crate) async fn request(&mut self, operation: &'static str, send: impl AsyncFnOnce(&ChannelWriteHalf<Msg>) -> Result<(), russh::Error>) -> Result<(), SshError> {
        send(&self.write).await.map_err(|source| self.connection.failure(operation, source))?;
        self.state = ChannelState::Running;
        Ok(())
    }

    pub(crate) async fn read_output(
        &mut self,
        output: &mut OutputStreams<impl AsyncWrite + Unpin, impl AsyncWrite + Unpin>,
        broken_pipe: Option<ExitStatus>,
    ) -> Result<Result<ExitStatus, NoExitStatus>, TerminalError> {
        let mut completion = Err(NoExitStatus::Missing);
        let mut eof = false;
        loop {
            let message = self.read.wait().await;
            let has_data = matches!(message, Some(ChannelMsg::Data { .. } | ChannelMsg::ExtendedData { .. }));
            match message {
                Some(ChannelMsg::Data { data }) => output.stdout(&data).await?,
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => output.stderr(&data).await?,
                Some(ChannelMsg::Eof) => {
                    eof = true;
                    output.close_stdout();
                }
                Some(ChannelMsg::Success) => self.terminal_pending = false,
                Some(ChannelMsg::Failure) if core::mem::take(&mut self.terminal_pending) => break Ok(Err(NoExitStatus::Terminal)),
                Some(ChannelMsg::Failure) => {
                    self.state = ChannelState::Open;
                    break Ok(Err(NoExitStatus::Refused));
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => completion = completion.or(Ok(ExitStatus::Exited(exit_status))),
                Some(ChannelMsg::ExitSignal { signal_name, error_message, .. }) => {
                    completion = completion.or_else(|_| signalled(signal_name));
                    output.stderr(error_message.as_bytes()).await?;
                }
                Some(ChannelMsg::Close) | None => {
                    self.state = ChannelState::Closed;
                    break Ok(match message {
                        None if !eof => Err(NoExitStatus::Missing),
                        _ => completion,
                    });
                }
                Some(_) => (),
            }
            if let Some(status) = broken_pipe
                && has_data
                && output.has_closed_stream()
            {
                return Ok(Ok(status));
            }
        }
    }

    pub(crate) fn missing_status(&self, command: String, reason: NoExitStatus, stderr: &[u8]) -> SshError {
        let source = self.connection.0.state.failure.get().filter(|_| reason == NoExitStatus::Missing).cloned();
        SshError::NoExitStatus { host: self.connection.host().to_owned(), command, reason, stderr: String::from_utf8_lossy(stderr.trim_ascii_end()).into_owned(), source }
    }

    fn spawn_cleanup(self) {
        if !self.connection.is_closed() {
            let (connection, runtime) = (self.connection.clone(), self.runtime.clone());
            drop(connection.0.session_cleanup.spawn_on(self.close(), &runtime));
        }
    }

    async fn close(mut self) {
        const TERMINATION_GRACE: Duration = Duration::from_secs(5);
        if matches!(self.state, ChannelState::Running) {
            drop(self.write.signal(Sig::TERM).await);
            drop(self.write.eof().await);
            drop(timeout(TERMINATION_GRACE, self.read_output(&mut OutputStreams::new(sink(), sink()), None)).await);
        }
        if !matches!(self.state, ChannelState::Closed) {
            drop(self.write.close().await);
        }
        drop(self.connection.ping().await);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COMMANDS]

impl Client {
    pub async fn run(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: impl AsyncRead) -> Result<CommandOutput, SshError> { self.process(command).await?.output(input).await }

    pub async fn exec(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: impl AsyncRead) -> Result<Vec<u8>, SshError> { self.process(command).await?.success(input).await }

    pub async fn process(&self, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Process<SshError>, SshError> {
        let line = quote_command(command)?;
        start_command(self.session().await?, line).await
    }

    pub async fn hold(&self, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Process<SshError>, SshError> {
        const REQUIRED_SLOTS: u32 = 2;
        let line = quote_command(command)?;
        let session = match self.0.session_slots.clone().try_acquire_many_owned(REQUIRED_SLOTS).ok().and_then(|mut slots| slots.split(1)) {
            Some(slot) => self.open_session(slot).await?,
            None => self.reconnect().await?.session().await?,
        };
        start_command(session, line).await
    }

    pub async fn subsystem(&self, name: &str) -> Result<Process<SshError>, SshError> {
        let mut session = self.session().await?;
        session.request("request a subsystem", async |write| write.request_subsystem(true, name).await).await?;
        Ok(into_process(session, format!("subsystem {name}")))
    }
}

async fn start_command(mut session: DropGuard<Session, fn(Session)>, line: Vec<u8>) -> Result<Process<SshError>, SshError> {
    let name = String::from_utf8_lossy(&line).into_owned();
    session.request("request command execution", async |write| write.exec(true, line).await).await?;
    Ok(into_process(session, name))
}

fn into_process(mut session: DropGuard<Session, fn(Session)>, command: String) -> Process<SshError> {
    let input = CancellableStream::new(session.write.make_writer(), session.connection.0.state.clone());
    let (output, sink) = duplex(Config::default().maximum_packet_size as usize);
    let (host, name) = (session.connection.host().to_owned(), command.clone());
    let ending = async move {
        let mut stderr = Capture::default();
        let relayed = session.read_output(&mut OutputStreams::new(sink, &mut stderr), None).await;
        match relayed.map_err(|source| SshError::ShellIo { host: session.connection.host().to_owned(), source })? {
            Ok(status) => Ok((status, stderr)),
            Err(reason) => Err(session.missing_status(name, reason, &Vec::<u8>::from(stderr.finish()))),
        }
    };
    Process::new(command, input, output, ending, move |source| SshError::Command { host: host.clone(), source })
}

pub(crate) fn quote_command(arguments: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Vec<u8>, SshError> {
    let words = arguments.into_iter().collect::<Vec<_>>();
    let joined = shlex::bytes::try_join(words.iter().map(|word| word.as_ref().as_encoded_bytes()));
    let has_program = words.first().is_some_and(|program| !program.as_ref().is_empty());
    joined.ok().filter(|_| has_program).ok_or_else(|| SshError::Argument { found: line(&words) })
}

fn signalled(signal: Sig) -> Result<ExitStatus, NoExitStatus> {
    let name = match signal {
        Sig::Custom(name) => name,
        named => format!("{named:?}"),
    };
    format!("SIG{name}").parse::<Signal>().map(|native| ExitStatus::Signalled(native as i32)).map_err(|_| NoExitStatus::Signal(name))
}

// --- [CHANNELS]

impl Client {
    pub(crate) async fn session(&self) -> Result<DropGuard<Session, fn(Session)>, SshError> {
        let waiting = self.0.session_slots.clone().acquire_owned();
        let slot = self.0.state.ended.run_until_cancelled(waiting).await.and_then(Result::ok).ok_or_else(|| self.failure("open a session", russh::Error::Disconnect))?;
        self.open_session(slot).await
    }

    async fn open_session(&self, slot: OwnedSemaphorePermit) -> Result<DropGuard<Session, fn(Session)>, SshError> {
        let connection = self.clone();
        let opening = self.0.session_cleanup.spawn(async move {
            let (read, write) = connection.0.handle.channel_open_session().await?.split();
            let session = Session { read, write: Arc::new(write), terminal_pending: false, state: ChannelState::Open, connection, runtime: Handle::current(), _slot: slot };
            let cleanup: fn(Session) = Session::spawn_cleanup;
            Ok::<_, russh::Error>(DropGuard::new(session, cleanup))
        });
        opening.await.map_err(io::Error::from)?.map_err(|source| self.failure("open a session", source))
    }
}
