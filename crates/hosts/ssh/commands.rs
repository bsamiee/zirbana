use core::str::FromStr;
use core::time::Duration;
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::sync::Arc;

use nix::sys::signal::Signal;
use russh::client::{Config, Msg};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Sig};
use tokio::io::{AsyncRead, AsyncWrite, duplex};
use tokio::sync::OwnedSemaphorePermit;
use tokio::time::timeout;
use zirbana_terminal::TerminalError;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::console::OutputStreams;
use zirbana_terminal::process::{CommandOutput, ExitStatus, Process};

use crate::client::{CancellableStream, Client};
use crate::errors::{NoExitStatus, SshError};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Session {
    read: Option<ChannelReadHalf>,
    pub(crate) write: Arc<ChannelWriteHalf<Msg>>,
    connection: Client,
    permit: Option<OwnedSemaphorePermit>,
    requests: VecDeque<NoExitStatus>,
    is_running: bool,
    runtime: tokio::runtime::Handle,
}

impl Drop for Session {
    fn drop(&mut self) {
        const GRACE: Duration = Duration::from_secs(5);
        if self.connection.is_closed() {
            return;
        }
        let (read, permit, write, connection, is_running) = (self.read.take(), self.permit.take(), self.write.clone(), self.connection.clone(), self.is_running);
        self.runtime.spawn(async move {
            if let Some(mut read) = read {
                if is_running {
                    drop(write.signal(Sig::TERM).await);
                    drop(write.eof().await);
                    let ending = async { while !matches!(read.wait().await, Some(ChannelMsg::Close) | None) {} };
                    drop(timeout(GRACE, ending).await);
                }
                write.close().await.unwrap_or_else(|error| tracing::debug!(%error, "could not close an abandoned SSH session"));
            }
            connection.settle(permit).await;
        });
    }
}

impl Session {
    pub(crate) async fn request(&mut self, operation: &'static str, refusal: NoExitStatus, sending: impl Future<Output = Result<(), russh::Error>>) -> Result<(), SshError> {
        sending.await.map_err(|source| self.connection.failure(operation, source))?;
        self.requests.push_back(refusal);
        self.is_running = true;
        Ok(())
    }

    pub(crate) async fn relay(&mut self, output: &mut OutputStreams<impl AsyncWrite + Unpin, impl AsyncWrite + Unpin>) -> Result<Result<ExitStatus, NoExitStatus>, TerminalError> {
        let mut completion = Err(NoExitStatus::Missing);
        loop {
            let Some(read) = &mut self.read else { return Ok(completion) };
            match read.wait().await {
                Some(ChannelMsg::Data { data }) => output.stdout(&data).await?,
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => output.stderr(&data).await?,
                Some(ChannelMsg::Eof) => output.close_stdout(),
                Some(ChannelMsg::Success) => drop(self.requests.pop_front()),
                Some(ChannelMsg::Failure) => return Ok(Err(self.requests.pop_front().unwrap_or(NoExitStatus::Refused))),
                Some(ChannelMsg::ExitStatus { exit_status }) => completion = completion.or(Ok(ExitStatus::Exited(exit_status))),
                Some(ChannelMsg::ExitSignal { signal_name, error_message, .. }) => {
                    completion = completion.or_else(|_| signalled(signal_name));
                    output.stderr(error_message.as_bytes()).await?;
                }
                Some(ChannelMsg::Close) | None => {
                    self.read = None;
                    return Ok(completion);
                }
                Some(_) => (),
            }
        }
    }

    fn process(mut self, command: String) -> Process<SshError> {
        let input = CancellableStream::new(self.write.make_writer(), self.connection.0.state.ended.clone());
        let (output, sink) = duplex(Config::default().maximum_packet_size as usize);
        let (host, name) = (self.connection.host().to_owned(), command.clone());
        let ending = async move {
            let mut stderr = Capture::default();
            let relayed = self.relay(&mut OutputStreams::new(sink, &mut stderr)).await;
            match relayed.map_err(|source| SshError::ShellIo { host: self.connection.host().to_owned(), source })? {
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
        Ok(Session { read: Some(read), write: Arc::new(write), connection: self.clone(), permit, requests: VecDeque::new(), is_running: false, runtime: tokio::runtime::Handle::current() })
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
