use core::str::FromStr;
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::sync::Arc;

use bytes::Bytes;
use nix::sys::signal::Signal;
use russh::client::{Config, Msg};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Sig};
use tokio::io::{AsyncRead, AsyncWriteExt, duplex};
use tokio::sync::OwnedSemaphorePermit;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::process::{CommandOutput, ExitStatus, Process};

use crate::client::{CancellableStream, Client};
use crate::errors::{NoExitStatus, SshError};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) enum Event {
    Stdout(Bytes),
    Stderr(Bytes),
    OutputEnded,
    Closed(Result<ExitStatus, NoExitStatus>),
}

pub(crate) struct Session {
    read: ChannelReadHalf,
    pub(crate) write: Arc<ChannelWriteHalf<Msg>>,
    connection: Client,
    permit: Option<OwnedSemaphorePermit>,
    requests: VecDeque<NoExitStatus>,
    completion: Result<ExitStatus, NoExitStatus>,
    closed: bool,
    runtime: tokio::runtime::Handle,
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.closed && !self.connection.is_closed() {
            let (write, permit) = (self.write.clone(), self.permit.take());
            self.runtime.spawn(async move {
                drop(write.signal(Sig::TERM).await);
                let result = write.close().await;
                drop(permit);
                result.unwrap_or_else(|error| tracing::debug!(%error, "could not close an abandoned SSH session"));
            });
        }
    }
}

impl Session {
    pub(crate) async fn request(&mut self, operation: &'static str, refusal: NoExitStatus, sending: impl Future<Output = Result<(), russh::Error>>) -> Result<(), SshError> {
        self.requests.push_back(refusal);
        sending.await.map_err(|source| self.connection.failure(operation, source))
    }

    pub(crate) async fn event(&mut self) -> Event {
        loop {
            let (ended, message) = match self.read.wait().await {
                Some(ChannelMsg::Data { data }) => return Event::Stdout(data),
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => return Event::Stderr(data),
                Some(ChannelMsg::Eof) => return Event::OutputEnded,
                Some(ChannelMsg::Success) => {
                    self.requests.pop_front();
                    continue;
                }
                Some(ChannelMsg::Failure) => return Event::Closed(Err(self.requests.pop_front().unwrap_or(NoExitStatus::Refused))),
                Some(ChannelMsg::ExitStatus { exit_status }) => (Ok(ExitStatus::Exited(exit_status)), String::new()),
                Some(ChannelMsg::ExitSignal { signal_name, error_message, .. }) => (signalled(signal_name), error_message),
                Some(ChannelMsg::Close) | None => {
                    self.closed = true;
                    drop(self.permit.take());
                    return Event::Closed(core::mem::replace(&mut self.completion, Err(NoExitStatus::Missing)));
                }
                Some(_) => continue,
            };
            if self.completion == Err(NoExitStatus::Missing) {
                self.completion = ended;
            }
            if !message.is_empty() {
                return Event::Stderr(message.into());
            }
        }
    }

    fn process(mut self, command: String) -> Process<SshError> {
        let input = CancellableStream::new(self.write.make_writer(), self.connection.0.state.ended.clone());
        let (output, mut sink) = duplex(Config::default().maximum_packet_size as usize);
        let (host, name) = (self.connection.host().to_owned(), command.clone());
        let ending = async move {
            let mut stderr = Capture::default();
            let ended = loop {
                match self.event().await {
                    Event::Stdout(data) => drop(sink.write_all(&data).await),
                    Event::Stderr(data) => stderr.push(&data),
                    Event::OutputEnded => drop(sink.shutdown().await),
                    Event::Closed(ended) => break ended,
                }
            };
            match ended {
                Ok(status) => Ok((status, stderr)),
                Err(reason) => Err(self.connection.unended(name, reason, String::from_utf8_lossy_owned(stderr.finish().into()))),
            }
        };
        Process::new(command, input, output, ending, move |source| SshError::Command { host: host.clone(), source })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn run(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: impl AsyncRead) -> Result<CommandOutput, SshError> { self.process(command).await?.output(input).await }

    pub async fn exec(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: impl AsyncRead) -> Result<Vec<u8>, SshError> { self.process(command).await?.success(input).await }

    pub async fn process(&self, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Process<SshError>, SshError> {
        let line = quoted(command)?;
        let mut session = self.session().await?;
        let write = session.write.clone();
        session.request("request command execution", NoExitStatus::Refused, write.exec(true, line.as_slice())).await?;
        Ok(session.process(describe(&line)))
    }

    pub async fn subsystem(&self, name: &str) -> Result<Process<SshError>, SshError> {
        let mut session = self.session().await?;
        let write = session.write.clone();
        session.request("request a subsystem", NoExitStatus::Refused, write.request_subsystem(true, name)).await?;
        Ok(session.process(format!("subsystem {name}")))
    }

    pub(crate) async fn session(&self) -> Result<Session, SshError> {
        let failed = |source| self.failure("open a session", source);
        let permit = match &self.0.sessions {
            Some(limit) => tokio::select! {
                () = self.0.state.ended.cancelled() => Err(failed(russh::Error::Disconnect)),
                permit = limit.clone().acquire_owned() => permit.map(Some).map_err(|_| failed(russh::Error::Disconnect)),
            }?,
            None => None,
        };
        let (channel, permit) = self.channel(permit, async |connection| connection.0.handle.channel_open_session().await).await.map_err(failed)?;
        let (read, write) = channel.split();
        Ok(Session {
            read,
            write: Arc::new(write),
            connection: self.clone(),
            permit,
            requests: VecDeque::new(),
            completion: Err(NoExitStatus::Missing),
            closed: false,
            runtime: tokio::runtime::Handle::current(),
        })
    }

    pub(crate) fn unended(&self, command: String, reason: NoExitStatus, stderr: String) -> SshError {
        let source = self.0.state.failure.get().filter(|_| reason == NoExitStatus::Missing).cloned();
        SshError::NoExitStatus { host: self.host().to_owned(), command, reason, stderr, source }
    }
}

pub(crate) fn quoted(arguments: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Vec<u8>, SshError> {
    let words = arguments.into_iter().collect::<Vec<_>>();
    let named = words.first().is_some_and(|program| !program.as_ref().is_empty());
    let line = shlex::bytes::try_join(words.iter().map(|word| word.as_ref().as_encoded_bytes())).ok().filter(|_| named);
    line.ok_or_else(|| SshError::Argument { found: words.iter().map(|word| word.as_ref().display().to_string()).collect::<Vec<_>>().join(" ") })
}

pub(crate) fn describe(command: &[u8]) -> String { String::from_utf8_lossy(command).into_owned() }

fn signalled(signal: Sig) -> Result<ExitStatus, NoExitStatus> {
    let name = match signal {
        Sig::Custom(name) if name == "IOT" => "ABRT".to_owned(),
        Sig::Custom(name) => name,
        named => format!("{named:?}"),
    };
    Signal::from_str(&format!("SIG{name}")).map(|native| ExitStatus::Signalled(native as i32)).map_err(|_| NoExitStatus::Signal(name))
}
