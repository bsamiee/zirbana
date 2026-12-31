use core::{iter, mem::DropGuard, time::Duration};
use std::ffi::{OsStr, OsString};
use std::{io, sync::Arc};

use nix::sys::signal::Signal;
use russh::client::{Config, Msg};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Pty, Sig};
use rustix::termios::{InputModes, LocalModes, OutputModes, SpecialCodeIndex, Winsize};
use tokio::io::{AsyncRead, sink};
use tokio::{runtime::Handle, sync::OwnedSemaphorePermit, time::timeout};
use tokio_util::io::simplex;
use zirbana_terminal::console::{Console, OutputStream};
use zirbana_terminal::process::{CommandOutput, ExitStatus, Process, is_closed, line};
use zirbana_terminal::{TerminalError, capture::Capture, raw_mode::Terminal};

use crate::client::Client;
use crate::errors::{NoExitStatus, SshError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Display)]
enum Program {
    #[display("login shell")]
    Shell,
    #[display("{}", String::from_utf8_lossy(_0))]
    Command(Vec<u8>),
    #[display("subsystem {_0}")]
    Subsystem(String),
}

impl Program {
    fn command(words: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Self, SshError> {
        let words = words.into_iter().collect::<Vec<_>>();
        let quoted = shlex::bytes::try_join(words.iter().map(|word| word.as_ref().as_encoded_bytes()));
        let has_name = words.first().is_some_and(|name| !name.as_ref().is_empty());
        quoted.ok().filter(|_| has_name).map(Self::Command).ok_or_else(|| SshError::Argument { found: line(&words) })
    }
}

struct Session {
    read: ChannelReadHalf,
    write: Arc<ChannelWriteHalf<Msg>>,
    is_running: bool,
    client: Client,
    runtime: Handle,
    _slot: OwnedSemaphorePermit,
}

impl Session {
    async fn request_terminal(&mut self, name: &str, [columns, rows, width, height]: [u32; 4], modes: &[(Pty, u32)]) -> Result<(), NoExitStatus> {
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

    async fn start(&mut self, program: &Program) -> Result<(), SshError> {
        let requested = match program {
            Program::Shell => self.write.request_shell(true).await,
            Program::Command(line) => self.write.exec(true, line.as_slice()).await,
            Program::Subsystem(name) => self.write.request_subsystem(true, name.as_str()).await,
        };
        self.is_running = true;
        self.client.0.transport.check(requested).await
    }

    async fn relay(&mut self, console: &mut Console<'_>) -> Result<Result<ExitStatus, NoExitStatus>, TerminalError> {
        let ended = match relay(&mut self.read, console).await {
            Err(left) if is_closed(&left.source) => return Ok(Ok(ExitStatus::Signalled(Signal::SIGPIPE as i32))),
            ended => ended?,
        };
        self.is_running = false;
        Ok(ended)
    }

    fn failure(&self, program: &Program, reason: NoExitStatus, stderr: &[u8]) -> SshError {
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
                drop(timeout(TERMINATION_GRACE, self.relay(&mut Console::new(sink(), sink()))).await);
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

    pub async fn attach(&self, command: Option<&[OsString]>, console: Console<'_>, terminal_name: &str) -> Result<ExitStatus, SshError> {
        let program = command.map_or(Ok(Program::Shell), Program::command)?;
        let terminal = console.terminal.as_ref().map(|terminal| terminal.size().map(|size| (dimensions(size), terminal_modes(terminal)))).transpose()?;
        let mut session = self.session().await?;
        if let Some((size, modes)) = terminal {
            session.request_terminal(terminal_name, size, &modes).await.map_err(|reason| session.failure(&program, reason, &[]))?;
        }
        session.start(&program).await?;
        let write = session.write.clone();
        let resize = async |window| {
            let [columns, rows, width, height] = dimensions(window);
            drop(write.window_change(columns, rows, width, height).await);
        };
        console.interact(write.make_writer(), async |console| session.relay(console).await?.map_err(|reason| session.failure(&program, reason, &[])), resize).await
    }
}

async fn launch(mut session: DropGuard<Session, fn(Session)>, program: Program) -> Result<Process<SshError>, SshError> {
    session.start(&program).await?;
    let (command, input, transport) = (program.to_string(), session.write.make_writer(), session.client.0.transport.clone());
    let (sink, output) = simplex::new(Config::default().maximum_packet_size as usize);
    let ending = async move {
        let mut stderr = Capture::default();
        let relayed = session.relay(&mut Console::new(sink, &mut stderr)).await?;
        match relayed {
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

// --- [TERMINALS]

fn dimensions(Winsize { ws_row, ws_col, ws_xpixel, ws_ypixel }: Winsize) -> [u32; 4] { [ws_col, ws_row, ws_xpixel, ws_ypixel].map(u32::from) }

fn terminal_modes(terminal: &Terminal) -> Vec<(Pty, u32)> {
    macro_rules! modes {
        ($value:expr, $modes:ident: $($name:ident)+) => {
            [$((Pty::$name, $value($modes::$name))),+]
        };
    }
    let settings = &terminal.settings;
    let special = modes!(
        |index| u32::from(terminal.special_code(index).unwrap_or(u8::MAX)), SpecialCodeIndex: VINTR VQUIT VERASE VKILL VEOF VEOL VEOL2 VSTART VSTOP VSUSP VREPRINT VWERASE VLNEXT VDISCARD
    );
    let input = modes!(|mode| u32::from(settings.input_modes.contains(mode)), InputModes: IGNPAR PARMRK INPCK ISTRIP INLCR IGNCR ICRNL IXON IXANY IXOFF IMAXBEL IUTF8);
    let local = modes!(|mode| u32::from(settings.local_modes.contains(mode)), LocalModes: ISIG ICANON ECHO ECHOE ECHOK ECHONL NOFLSH TOSTOP IEXTEN ECHOCTL ECHOKE);
    let output = modes!(|mode| u32::from(settings.output_modes.contains(mode)), OutputModes: OPOST ONLCR OCRNL ONOCR ONLRET);
    let speed = [(Pty::TTY_OP_ISPEED, settings.input_speed()), (Pty::TTY_OP_OSPEED, settings.output_speed())];
    iter::chain(special, input).chain(local).chain(output).chain(speed).collect()
}

// --- [CHANNELS]

pub(crate) async fn relay(read: &mut ChannelReadHalf, console: &mut Console<'_>) -> Result<Result<ExitStatus, NoExitStatus>, TerminalError> {
    let (mut status, mut is_drained) = (Err(NoExitStatus::Missing), false);
    loop {
        match read.wait().await {
            Some(ChannelMsg::Data { data }) => console.write(OutputStream::Stdout, data).await?,
            Some(ChannelMsg::ExtendedData { data, ext: 1 }) => console.write(OutputStream::Stderr, data).await?,
            Some(ChannelMsg::ExitStatus { exit_status }) => status = Ok(ExitStatus::Exited(exit_status)),
            Some(ChannelMsg::ExitSignal { signal_name, error_message, .. }) => {
                console.write(OutputStream::Stderr, error_message).await.or_else(|left| is_closed(&left.source).ok_or(left))?;
                status = signalled(signal_name);
            }
            Some(ChannelMsg::Eof) => {
                console.stdout = None;
                is_drained = true;
            }
            Some(ChannelMsg::Failure) => break Ok(Err(NoExitStatus::Refused)),
            Some(ChannelMsg::Close) => break Ok(status),
            None => break Ok(is_drained.ok_or(NoExitStatus::Missing).and(status)),
            Some(_) => (),
        }
    }
}

impl Client {
    async fn session(&self) -> Result<DropGuard<Session, fn(Session)>, SshError> {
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
