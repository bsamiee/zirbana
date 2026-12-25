use core::future::poll_fn;
use core::mem::DropGuard;
use core::num::NonZero;
use core::pin::{Pin, pin};
use core::task::{Context, Poll, Waker};
use core::time::Duration;
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::sync::nonpoison::Mutex;
use std::sync::{Arc, Weak};

use nix::sys::signal::Signal;
use russh::client::{Config, Msg};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Sig};
use tokio::io::{AsyncRead, AsyncWrite, duplex, sink};
use tokio::runtime::Handle;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;
use tokio_util::task::TaskTracker;
use zirbana_terminal::TerminalError;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::console::OutputStreams;
use zirbana_terminal::process::{CommandOutput, ExitStatus, Process, line};

use crate::client::{CancellableStream, Client, Inner, SessionState};
use crate::errors::{NoExitStatus, SshError};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Sessions {
    limit: Option<Arc<Semaphore>>,
    spare: Mutex<Option<Pin<Box<dyn Future<Output = Result<DropGuard<Session, fn(Session)>, russh::Error>> + Send>>>>,
    closing: TaskTracker,
}

impl Sessions {
    pub(crate) fn new(limit: Option<NonZero<usize>>) -> Self {
        let limit = limit.map(|limit| Arc::new(Semaphore::new(limit.get().min(Semaphore::MAX_PERMITS))));
        Self { limit, spare: Mutex::default(), closing: TaskTracker::new() }
    }

    pub(crate) async fn closed(&self) {
        self.closing.close();
        self.closing.wait().await;
    }
}

pub(crate) struct Session {
    read: ChannelReadHalf,
    pub(crate) write: Arc<ChannelWriteHalf<Msg>>,
    refusals: VecDeque<NoExitStatus>,
    is_running: bool,
    permit: Option<OwnedSemaphorePermit>,
    state: Arc<SessionState>,
    connection: Weak<Inner>,
    closing: TaskTracker,
    runtime: Handle,
}

impl Session {
    pub(crate) async fn request(&mut self, operation: &'static str, refusal: NoExitStatus, sending: impl Future<Output = Result<(), russh::Error>>) -> Result<(), SshError> {
        sending.await.map_err(|source| self.state.context(operation, source))?;
        self.is_running = refusal == NoExitStatus::Refused;
        self.refusals.push_back(refusal);
        Ok(())
    }

    pub(crate) async fn relay(&mut self, output: &mut OutputStreams<impl AsyncWrite + Unpin, impl AsyncWrite + Unpin>) -> Result<Result<ExitStatus, NoExitStatus>, TerminalError> {
        let (mut completion, mut is_drained) = (Err(NoExitStatus::Missing), false);
        loop {
            match self.read.wait().await {
                Some(ChannelMsg::Data { data }) => output.stdout(&data).await?,
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => output.stderr(&data).await?,
                Some(ChannelMsg::Eof) => {
                    is_drained = true;
                    output.close_stdout();
                }
                Some(ChannelMsg::Success) => drop(self.refusals.pop_front()),
                Some(ChannelMsg::Failure) => {
                    let refusal = self.refusals.pop_front().unwrap_or(NoExitStatus::Refused);
                    self.is_running &= refusal != NoExitStatus::Refused;
                    return Ok(Err(refusal));
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => {
                    self.is_running = false;
                    completion = completion.or(Ok(ExitStatus::Exited(exit_status)));
                }
                Some(ChannelMsg::ExitSignal { signal_name, error_message, .. }) => {
                    self.is_running = false;
                    completion = completion.or_else(|_| signalled(signal_name));
                    output.stderr(error_message.as_bytes()).await?;
                }
                None if !is_drained => return Ok(Err(NoExitStatus::Missing)),
                Some(ChannelMsg::Close) | None => {
                    self.is_running = false;
                    return Ok(completion);
                }
                Some(_) => (),
            }
        }
    }

    pub(crate) fn unended(&self, command: String, reason: NoExitStatus, stderr: &[u8]) -> SshError {
        let source = self.state.failure.get().filter(|_| reason == NoExitStatus::Missing).cloned();
        SshError::NoExitStatus { host: self.state.host.to_string(), command, reason, stderr: String::from_utf8_lossy(stderr.trim_ascii_end()).into_owned(), source }
    }

    fn is_closed(&mut self) -> bool {
        let waiting = pin!(self.read.wait()).poll(&mut Context::from_waker(Waker::noop()));
        matches!(waiting, Poll::Ready(Some(ChannelMsg::Close) | None))
    }

    fn abandon(self) {
        let (closing, runtime) = (self.closing.clone(), self.runtime.clone());
        drop(closing.spawn_on(self.end(), &runtime));
    }

    async fn end(mut self) {
        const GRACE: Duration = Duration::from_secs(5);
        if self.is_running {
            drop(self.write.signal(Sig::TERM).await);
            drop(self.write.eof().await);
            drop(timeout(GRACE, self.relay(&mut OutputStreams::new(sink(), sink()))).await);
        }
        drop(self.write.close().await);
        if self.permit.is_some()
            && let Some(connection) = self.connection.upgrade()
        {
            drop(Client(connection).ping().await);
        }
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
        let session = match self.0.sessions.limit.clone().map(|limit| limit.try_acquire_many_owned(HELD_AND_FREE)).transpose() {
            Ok(places) => self.opening(places.and_then(|mut places| places.split(1))).await.map_err(|source| self.failure("open a session", source))?,
            Err(_) => self.reconnect().await?.session().await?,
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
    let input = CancellableStream::new(session.write.make_writer(), session.state.ended.clone());
    let (output, sink) = duplex(Config::default().maximum_packet_size as usize);
    let (host, name) = (session.state.host.clone(), command.clone());
    let ending = async move {
        let mut stderr = Capture::default();
        let relayed = session.relay(&mut OutputStreams::new(sink, &mut stderr)).await;
        match relayed.map_err(|source| SshError::ShellIo { host: session.state.host.to_string(), source })? {
            Ok(status) => Ok((status, stderr)),
            Err(reason) => Err(session.unended(name, reason, &Vec::<u8>::from(stderr.finish()))),
        }
    };
    Process::new(command, input, output, ending, move |source| SshError::Command { host: host.to_string(), source })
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
        let failed = |source| self.failure("open a session", source);
        let Sessions { limit, spare, .. } = &self.0.sessions;
        let session = loop {
            let mut acquiring = pin!(async {
                match limit {
                    Some(limit) => limit.clone().acquire_owned().await.map(Some),
                    None => Ok(None),
                }
            });
            let reserving = poll_fn(|cx| {
                let mut waiting = spare.lock();
                match waiting.take() {
                    Some(opening) => Poll::Ready(Ok((opening, true))),
                    None => acquiring.as_mut().poll(cx).map_ok(|permit| (self.opening(permit), false)),
                }
            });
            let reserved = self.0.state.ended.run_until_cancelled(reserving).await;
            let (opening, is_spare) = reserved.and_then(Result::ok).ok_or_else(|| failed(russh::Error::Disconnect))?;
            match opening.await {
                Ok(mut session) =>
                    if !is_spare || !session.is_closed() {
                        break session;
                    },
                Err(russh::Error::ChannelOpenFailure(_)) if is_spare || spare.lock().is_some() => (),
                Err(source) => return Err(failed(source)),
            }
        };
        let mut next = spare.lock();
        if next.is_none()
            && let Ok(permit) = limit.clone().map(Semaphore::try_acquire_owned).transpose()
        {
            *next = Some(self.opening(permit));
        }
        Ok(session)
    }

    fn opening(&self, permit: Option<OwnedSemaphorePermit>) -> Pin<Box<dyn Future<Output = Result<DropGuard<Session, fn(Session)>, russh::Error>> + Send>> {
        let Self(connection) = self.clone();
        let opening = tokio::spawn(async move {
            connection.handle.channel_open_session().await.map(|channel| {
                let (read, write) = channel.split();
                let session = Session {
                    read,
                    write: Arc::new(write),
                    refusals: VecDeque::new(),
                    is_running: false,
                    permit,
                    state: connection.state.clone(),
                    connection: Arc::downgrade(&connection),
                    closing: connection.sessions.closing.clone(),
                    runtime: Handle::current(),
                };
                DropGuard::new(session, Session::abandon as fn(Session))
            })
        });
        Box::pin(async move { opening.await.unwrap_or(Err(russh::Error::Disconnect)) })
    }
}
