use core::{mem::DropGuard, ops::ControlFlow, time::Duration};
use std::{ffi::OsStr, io, sync::Arc};

use futures::future::Either;
use nix::sys::signal::Signal;
use russh::client::{Config, Msg};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Pty, Sig};
use tokio::io::{AsyncRead, sink};
use tokio::{runtime::Handle, sync::OwnedSemaphorePermit, time::timeout};
use tokio_util::io::simplex;
use zirbana_terminal::process::{CommandOutput, ExitStatus, Process, line};
use zirbana_terminal::{TerminalError, capture::Capture, console::Console};

use crate::client::Client;
use crate::errors::{NoExitStatus, SshError};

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

pub(crate) struct Session {
    read: ChannelReadHalf,
    pub(crate) write: Arc<ChannelWriteHalf<Msg>>,
    is_running: bool,
    client: Client,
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
        self.is_running = true;
        self.client.0.transport.check(requested).await
    }

    pub(crate) async fn relay(&mut self, console: &mut Console<'_>, broken_pipe: Option<ExitStatus>) -> Result<Result<ExitStatus, NoExitStatus>, TerminalError> {
        let relayed = relay(&mut self.read, console, broken_pipe).await?;
        self.is_running = relayed.is_break();
        match relayed {
            ControlFlow::Break(left) => Ok(Ok(left)),
            ControlFlow::Continue(ended) => Ok(ended),
        }
    }

    pub(crate) fn failure(&self, program: &Program, reason: NoExitStatus, stderr: &[u8]) -> SshError {
        let transport = &self.client.0.transport;
        let source = (reason == NoExitStatus::Missing && transport.ended.is_cancelled()).then(|| Box::new(transport.disconnection()));
        SshError::NoExitStatus { host: transport.host.to_string(), command: program.to_string(), reason, stderr: String::from_utf8_lossy(stderr.trim_ascii_end()).into_owned(), source }
    }

    fn spawn_cleanup(self) {
        let (tasks, runtime) = (self.client.0.session_cleanup.clone(), self.runtime.clone());
        drop(tasks.spawn_on(self.close(), &runtime));
    }

    async fn close(mut self) {
        const TERMINATION_GRACE: Duration = Duration::from_secs(5);
        let limit = self.client.config().timeout.saturating_add(TERMINATION_GRACE);
        let ending = async {
            if self.is_running {
                drop(self.write.signal(Sig::TERM).await);
                drop(self.write.eof().await);
                drop(timeout(TERMINATION_GRACE, self.relay(&mut Console::new(sink(), sink()), None)).await);
            }
            drop(self.write.close().await);
            drop(self.client.0.handle.send_ping().await);
        };
        drop(timeout(limit, ending).await);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COMMANDS]

impl Client {
    pub async fn run(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: impl AsyncRead) -> Result<CommandOutput, SshError> { self.process(command).await?.output(input).await }

    pub async fn exec(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: impl AsyncRead) -> Result<Vec<u8>, SshError> { self.process(command).await?.success(input).await }

    pub async fn process(&self, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Process<SshError>, SshError> {
        let program = Program::command(command)?;
        launch(self.session().await?, program).await
    }

    pub async fn hold(&self, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Process<SshError>, SshError> {
        const WITH_A_SPARE: u32 = 2;
        let program = Program::command(command)?;
        let slots = self.0.session_slots.clone().try_acquire_many_owned(WITH_A_SPARE);
        let session = match slots.ok().and_then(|mut slots| slots.split(1)) {
            Some(slot) => self.open_session(slot).await?,
            None => self.duplicate().await?.session().await?,
        };
        launch(session, program).await
    }

    pub async fn subsystem(&self, name: &str) -> Result<Process<SshError>, SshError> { launch(self.session().await?, Program::Subsystem(name.to_owned())).await }
}

async fn launch(mut session: DropGuard<Session, fn(Session)>, program: Program) -> Result<Process<SshError>, SshError> {
    session.start(&program).await?;
    let (command, input, transport) = (program.to_string(), session.write.make_writer(), session.client.0.transport.clone());
    let (sink, output) = simplex::new(Config::default().maximum_packet_size as usize);
    let ending = async move {
        let mut stderr = Capture::default();
        let relayed = session.relay(&mut Console::new(sink, &mut stderr), None).await;
        match relayed.map_err(|source| SshError::ShellIo { host: session.client.config().host.to_string(), source })? {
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

pub(crate) async fn relay(read: &mut ChannelReadHalf, console: &mut Console<'_>, broken_pipe: Option<ExitStatus>) -> Result<ControlFlow<ExitStatus, Result<ExitStatus, NoExitStatus>>, TerminalError> {
    let (mut status, mut is_drained) = (Err(NoExitStatus::Missing), false);
    loop {
        match read.wait().await {
            Some(ChannelMsg::Data { data }) => console.write(Either::Left(data)).await?,
            Some(ChannelMsg::ExtendedData { data, ext: 1 }) => console.write(Either::Right(data)).await?,
            Some(ChannelMsg::ExitStatus { exit_status }) => status = Ok(ExitStatus::Exited(exit_status)),
            Some(ChannelMsg::ExitSignal { signal_name, error_message, .. }) => {
                console.write(Either::Right(error_message)).await?;
                status = signalled(signal_name);
            }
            Some(ChannelMsg::Eof) => {
                console.stdout = None;
                is_drained = true;
            }
            Some(ChannelMsg::Failure) => break Ok(ControlFlow::Continue(Err(NoExitStatus::Refused))),
            Some(ChannelMsg::Close) => break Ok(ControlFlow::Continue(status)),
            None => break Ok(ControlFlow::Continue(is_drained.ok_or(NoExitStatus::Missing).and(status))),
            Some(_) => (),
        }
        if let Some(ending) = broken_pipe.filter(|_| !is_drained && console.has_closed_stream()) {
            break Ok(ControlFlow::Break(ending));
        }
    }
}

impl Client {
    pub(crate) async fn session(&self) -> Result<DropGuard<Session, fn(Session)>, SshError> {
        match self.0.transport.ended.run_until_cancelled(self.0.session_slots.clone().acquire_owned()).await {
            Some(Ok(slot)) => self.open_session(slot).await,
            Some(Err(_)) | None => Err(self.0.transport.disconnected().await),
        }
    }

    async fn open_session(&self, slot: OwnedSemaphorePermit) -> Result<DropGuard<Session, fn(Session)>, SshError> {
        let client = self.clone();
        let opening = self.0.session_cleanup.spawn(async move {
            let (read, write) = client.open_channel(None).await?.split();
            let session = Session { read, write: Arc::new(write), is_running: false, client, runtime: Handle::current(), _slot: slot };
            let cleanup: fn(Session) = Session::spawn_cleanup;
            Ok::<_, SshError>(DropGuard::new(session, cleanup))
        });
        opening.await.map_err(io::Error::from)?
    }
}
