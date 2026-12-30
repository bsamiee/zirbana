use core::mem::DropGuard;
use core::{ops::ControlFlow, time::Duration};
use std::{ffi::OsStr, io, sync::Arc};

use nix::sys::signal::Signal;
use russh::client::{Config, Msg};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Pty, Sig};
use tokio::io::{AsyncRead, AsyncWrite, duplex, sink};
use tokio::{runtime::Handle, sync::OwnedSemaphorePermit, time::timeout};
use zirbana_terminal::process::{CommandOutput, ExitStatus, Process, line};
use zirbana_terminal::{TerminalError, capture::Capture, console::OutputStreams};

use crate::connection::Connection;
use crate::errors::{NoExitStatus, SshError};
use crate::transport::CancellableStream;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Display)]
pub(crate) enum Program {
    #[display("login shell")]
    Shell,
    #[display("{}", String::from_utf8_lossy(_0))]
    Command(Vec<u8>),
    #[display("subsystem {_0}")]
    Subsystem(String),
}

impl Program {
    pub(crate) fn command(words: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Self, SshError> {
        let words = words.into_iter().collect::<Vec<_>>();
        let quoted = shlex::bytes::try_join(words.iter().map(|word| word.as_ref().as_encoded_bytes()));
        let has_name = words.first().is_some_and(|name| !name.as_ref().is_empty());
        quoted.ok().filter(|_| has_name).map(Self::Command).ok_or_else(|| SshError::Argument { found: line(&words) })
    }
}

enum Stage {
    Running(Result<ExitStatus, NoExitStatus>),
    Drained(Result<ExitStatus, NoExitStatus>),
}

impl Stage {
    fn exited(self, status: Result<ExitStatus, NoExitStatus>) -> Self {
        match self {
            Self::Running(_) => Self::Running(status),
            Self::Drained(_) => Self::Drained(status),
        }
    }

    fn into_status(self) -> Result<ExitStatus, NoExitStatus> {
        let (Self::Running(status) | Self::Drained(status)) = self;
        status
    }

    fn next(self, message: Option<ChannelMsg>) -> ControlFlow<Result<ExitStatus, NoExitStatus>, Self> {
        match (message, self) {
            (Some(ChannelMsg::Eof), stage) => ControlFlow::Continue(Self::Drained(stage.into_status())),
            (Some(ChannelMsg::ExitStatus { exit_status }), stage) => ControlFlow::Continue(stage.exited(Ok(ExitStatus::Exited(exit_status)))),
            (Some(ChannelMsg::ExitSignal { signal_name, .. }), stage) => ControlFlow::Continue(stage.exited(signalled(signal_name))),
            (Some(ChannelMsg::Failure), _) => ControlFlow::Break(Err(NoExitStatus::Refused)),
            (Some(ChannelMsg::Close), stage) | (None, stage @ Self::Drained(_)) => ControlFlow::Break(stage.into_status()),
            (None, Self::Running(_)) => ControlFlow::Break(Err(NoExitStatus::Missing)),
            (Some(_), stage) => ControlFlow::Continue(stage),
        }
    }
}

pub(crate) struct Session {
    read: ChannelReadHalf,
    pub(crate) write: Arc<ChannelWriteHalf<Msg>>,
    program: Option<Stage>,
    connection: Connection,
    runtime: Handle,
    _slot: OwnedSemaphorePermit,
}

impl Session {
    pub(crate) async fn request_terminal(&mut self, name: &str, [columns, rows, width, height]: [u32; 4], modes: &[(Pty, u32)]) -> Result<(), NoExitStatus> {
        drop(self.write.request_pty(true, name, columns, rows, width, height, modes).await);
        loop {
            match self.read.wait().await {
                Some(ChannelMsg::Success) => break Ok(()),
                Some(ChannelMsg::Failure) => break Err(NoExitStatus::Terminal),
                Some(ChannelMsg::Close) | None => break Err(NoExitStatus::Missing),
                Some(_) => (),
            }
        }
    }

    pub(crate) async fn start(&mut self, program: &Program) -> Result<(), SshError> {
        let requested = match program {
            Program::Shell => self.write.request_shell(true).await,
            Program::Command(line) => self.write.exec(true, line.as_slice()).await,
            Program::Subsystem(name) => self.write.request_subsystem(true, name.as_str()).await,
        };
        self.program = Some(Stage::Running(Err(NoExitStatus::Missing)));
        self.connection.0.transport.check(requested).await
    }

    pub(crate) async fn relay(
        &mut self,
        output: &mut OutputStreams<impl AsyncWrite + Unpin, impl AsyncWrite + Unpin>,
        broken_pipe: Option<ExitStatus>,
    ) -> Result<Result<ExitStatus, NoExitStatus>, TerminalError> {
        loop {
            let message = self.read.wait().await;
            match &message {
                Some(ChannelMsg::Data { data }) => output.stdout.write(data).await?,
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => output.stderr.write(data).await?,
                Some(ChannelMsg::ExitSignal { error_message, .. }) => output.stderr.write(error_message.as_bytes()).await?,
                Some(ChannelMsg::Eof) => output.stdout.close(),
                Some(_) | None => (),
            }
            match self.program.take().map(|stage| stage.next(message)) {
                Some(ControlFlow::Continue(stage)) => self.program = Some(stage),
                Some(ControlFlow::Break(ended)) => break Ok(ended),
                None => break Ok(Err(NoExitStatus::Missing)),
            }
            if let Some(ending) = broken_pipe.filter(|_| matches!(self.program, Some(Stage::Running(_))) && output.has_closed_stream()) {
                break Ok(Ok(ending));
            }
        }
    }

    pub(crate) fn failure(&self, program: &Program, reason: NoExitStatus, stderr: &[u8]) -> SshError {
        let transport = &self.connection.0.transport;
        let source = (reason == NoExitStatus::Missing && transport.ended.is_cancelled()).then(|| Box::new(transport.disconnection()));
        SshError::NoExitStatus { host: transport.host.to_string(), command: program.to_string(), reason, stderr: String::from_utf8_lossy(stderr.trim_ascii_end()).into_owned(), source }
    }

    fn spawn_cleanup(self) {
        let (tasks, runtime) = (self.connection.0.session_cleanup.clone(), self.runtime.clone());
        drop(tasks.spawn_on(self.close(), &runtime));
    }

    async fn close(mut self) {
        const TERMINATION_GRACE: Duration = Duration::from_secs(5);
        let limit = self.connection.config().timeout.saturating_add(TERMINATION_GRACE);
        let ending = async {
            if self.program.is_some() {
                drop(self.write.signal(Sig::TERM).await);
                drop(self.write.eof().await);
                drop(timeout(TERMINATION_GRACE, self.relay(&mut OutputStreams::new(sink(), sink()), None)).await);
            }
            drop(self.write.close().await);
            drop(self.connection.0.handle.send_ping().await);
        };
        drop(timeout(limit, ending).await);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COMMANDS]

impl Connection {
    pub async fn run(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: impl AsyncRead) -> Result<CommandOutput, SshError> { self.process(command).await?.output(input).await }

    pub async fn exec(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: impl AsyncRead) -> Result<Vec<u8>, SshError> { self.process(command).await?.success(input).await }

    pub async fn process(&self, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Process<SshError>, SshError> {
        let program = Program::command(command)?;
        launch(self.session().await?, program).await
    }

    pub async fn subsystem(&self, name: &str) -> Result<Process<SshError>, SshError> { launch(self.session().await?, Program::Subsystem(name.to_owned())).await }
}

pub(crate) async fn launch(mut session: DropGuard<Session, fn(Session)>, program: Program) -> Result<Process<SshError>, SshError> {
    session.start(&program).await?;
    let (command, transport) = (program.to_string(), session.connection.0.transport.clone());
    let input = CancellableStream::new(session.write.make_writer(), transport.clone());
    let (output, sink) = duplex(Config::default().maximum_packet_size as usize);
    let ending = async move {
        let mut stderr = Capture::default();
        let relayed = session.relay(&mut OutputStreams::new(sink, &mut stderr), None).await;
        match relayed.map_err(|source| SshError::ShellIo { host: session.connection.host().to_owned(), source })? {
            Ok(status) => Ok((status, stderr)),
            Err(reason) => Err(session.failure(&program, reason, &Vec::<u8>::from(stderr.finish()))),
        }
    };
    Ok(Process::new(command, input, output, ending, move |source| SshError::Command { host: transport.host.to_string(), source }))
}

fn signalled(signal: Sig) -> Result<ExitStatus, NoExitStatus> {
    let name = match signal {
        Sig::Custom(name) => name,
        named => format!("{named:?}"),
    };
    format!("SIG{name}").parse::<Signal>().map(|native| ExitStatus::Signalled(native as i32)).map_err(|_| NoExitStatus::Signal(name))
}

// --- [CHANNELS]

impl Connection {
    pub(crate) async fn session(&self) -> Result<DropGuard<Session, fn(Session)>, SshError> {
        match self.0.transport.ended.run_until_cancelled(self.0.session_slots.clone().acquire_owned()).await {
            Some(Ok(slot)) => self.open_session(slot).await,
            Some(Err(_)) | None => Err(self.0.transport.disconnected().await),
        }
    }

    pub(crate) fn spare_session(&self) -> Option<OwnedSemaphorePermit> {
        const REQUIRED_SLOTS: u32 = 2;
        self.0.session_slots.clone().try_acquire_many_owned(REQUIRED_SLOTS).ok().and_then(|mut slots| slots.split(1))
    }

    pub(crate) async fn open_session(&self, slot: OwnedSemaphorePermit) -> Result<DropGuard<Session, fn(Session)>, SshError> {
        let connection = self.clone();
        let opening = self.0.session_cleanup.spawn(async move {
            let (read, write) = connection.0.handle.channel_open_session().await?.split();
            let session = Session { read, write: Arc::new(write), program: None, connection, runtime: Handle::current(), _slot: slot };
            let cleanup: fn(Session) = Session::spawn_cleanup;
            Ok::<_, russh::Error>(DropGuard::new(session, cleanup))
        });
        let opened = opening.await.map_err(io::Error::from)?;
        match opened {
            Err(russh::Error::ChannelOpenFailure(reason)) => Err(SshError::Session { host: self.host().to_owned(), reason }),
            opened => self.0.transport.check(opened).await,
        }
    }
}
