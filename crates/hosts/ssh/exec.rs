use core::mem::DropGuard;
use core::pin::pin;
use std::ffi::OsStr;
use std::io;

use futures::channel::oneshot;
use futures::future::{Either, select};
use futures::stream;
use russh::client::Msg;
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Sig};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::io::StreamReader;

use crate::connection::closing;
use crate::error::Unended;
use crate::connection::Connection;
use crate::error::SshError;

// --- [CONSTANTS] -----------------------------------------------------------------------

const RAISED: [&str; 4] = ["sh", "-c", r#"test "$(id -u)" -eq 0 && exec "$@"; exec sudo -n "$@""#, "sh"];
// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct CommandOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Privilege {
    Login,
    Root,
}

#[derive(Default)]
pub(crate) enum Completion {
    #[default]
    Open,
    Status(u32),
    Signal(Sig),
}

impl Completion {
    pub(crate) fn record(self, message: ChannelMsg) -> Self {
        match (self, message) {
            (Self::Open, ChannelMsg::ExitStatus { exit_status }) => Self::Status(exit_status),
            (Self::Open, ChannelMsg::ExitSignal { signal_name, .. }) => Self::Signal(signal_name),
            (previous, _) => previous,
        }
    }

    pub(crate) fn result(self, host: &str, command: impl FnOnce() -> String, stderr: &[u8]) -> Result<u32, SshError> {
        match self {
            Self::Status(code) => Ok(code),
            Self::Signal(signal) => Err(SshError::Signalled { host: host.to_owned(), command: command(), signal, said: String::from_utf8_lossy(stderr).into_owned() }),
            Self::Open => Err(SshError::Unended { host: host.to_owned(), command: command(), reason: Unended::Statusless, said: String::from_utf8_lossy(stderr).into_owned() }),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Privilege {
    pub fn arguments<T: AsRef<OsStr>>(self, command: impl IntoIterator<Item = T>) -> impl Iterator<Item = std::ffi::OsString> {
        let prefix: &[&str] = match self {
            Self::Login => &[],
            Self::Root => &RAISED,
        };
        prefix.iter().copied().map(std::ffi::OsString::from).chain(command.into_iter().map(|word| word.as_ref().to_owned()))
    }
}

impl CommandOutput {
    pub fn require_success(self, host: &str, command: impl FnOnce() -> String) -> Result<Self, SshError> {
        match self.status {
            0 => Ok(self),
            status => Err(SshError::Exited { host: host.to_owned(), command: command(), status, said: String::from_utf8_lossy_owned(self.stderr) }),
        }
    }
}

impl Connection {
    pub async fn run(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: &[u8], privilege: Privilege) -> Result<CommandOutput, SshError> {
        exchange(self, &quote(privilege.arguments(command))?, input).await
    }

    pub async fn exec(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: &[u8], privilege: Privilege) -> Result<Vec<u8>, SshError> {
        let line = quote(privilege.arguments(command))?;
        exchange(self, &line, input).await?.require_success(self.host(), || String::from_utf8_lossy_owned(line)).map(|output| output.stdout)
    }

    pub async fn exec_stdio<I>(&self, command: I) -> Result<(impl AsyncRead + AsyncWrite + Unpin + Send + use<I>, oneshot::Receiver<Result<(), SshError>>), SshError>
    where I: IntoIterator<Item: AsRef<OsStr>> {
        let line = quote(command)?;
        let (mut reader, write) = command_session(self, &line).await?;
        let writer = write.make_writer();
        let (sender, ended) = oneshot::channel();
        let (packets, mut output) = mpsc::channel(1);
        let host = self.host.clone();
        let monitoring = tokio::spawn(async move {
            let mut packets = Some(packets);
            let mut stderr = Vec::new();
            let mut completion = Completion::Open;
            let describe = || String::from_utf8_lossy(&line).into_owned();
            let completed = loop {
                let Some(message) = reader.wait().await else { break completion.result(&host, describe, &stderr) };
                match message {
                    ChannelMsg::Data { data: packet } => {
                        if let Some(outbound) = packets.as_ref()
                            && outbound.send(Ok::<_, io::Error>(packet)).await.is_err()
                        {
                            return;
                        }
                    }
                    ChannelMsg::ExtendedData { data, ext: 1 } => stderr.extend_from_slice(&data),
                    ChannelMsg::Eof => drop(packets.take()),
                    ChannelMsg::Failure => break Err(SshError::Unended { host: host.to_string(), command: describe(), reason: Unended::Refused, said: String::from_utf8_lossy(&stderr).into_owned() }),
                    ChannelMsg::Close => break completion.result(&host, describe, &stderr),
                    message => completion = completion.record(message),
                }
            };
            drop(sender.send(completed.and_then(|status| match status {
                0 => Ok(()),
                status => Err(SshError::Exited { host: host.to_string(), command: String::from_utf8_lossy_owned(line), status, said: String::from_utf8_lossy_owned(stderr) }),
            })));
        });
        let monitoring = DropGuard::new(monitoring, |task: JoinHandle<()>| task.abort());
        let read = stream::poll_fn(move |cx| {
            let _owned = (&monitoring, &write);
            output.poll_recv(cx)
        });
        Ok((tokio::io::join(StreamReader::new(read), writer), ended))
    }

}

pub(crate) fn quote<I>(command: I) -> Result<Vec<u8>, SshError>
where I: IntoIterator<Item: AsRef<OsStr>> {
    let words = command.into_iter().collect::<Vec<_>>();
    Ok(shlex::bytes::try_join(words.iter().map(|word| word.as_ref().as_encoded_bytes()))?)
}

pub(crate) async fn session(connection: &Connection) -> Result<(ChannelReadHalf, DropGuard<ChannelWriteHalf<Msg>, impl FnOnce(ChannelWriteHalf<Msg>) + use<>>), SshError> {
    let (read, write) = connection.channel(async move |handle| handle.channel_open_session().await).await?.split();
    Ok((read, closing(write)))
}

async fn command_session(connection: &Connection, line: &[u8]) -> Result<(ChannelReadHalf, DropGuard<ChannelWriteHalf<Msg>, impl FnOnce(ChannelWriteHalf<Msg>) + use<>>), SshError> {
    let (read, write) = session(connection).await?;
    write.exec(true, line).await?;
    Ok((read, write))
}

async fn exchange(connection: &Connection, line: &[u8], input: &[u8]) -> Result<CommandOutput, SshError> {
    let (mut read, write) = command_session(connection, line).await?;
    let (host, command) = (|| connection.host().to_owned(), || String::from_utf8_lossy(line).into_owned());
    let sending = async {
        match input {
            [] => (),
            [_, ..] => write.data(input).await?,
        }
        write.eof().await
    };
    let receiving = async {
        let (mut stdout, mut stderr, mut completion) = (Vec::new(), Vec::new(), Completion::Open);
        while let Some(message) = read.wait().await {
            match message {
                ChannelMsg::Data { data } => stdout.extend_from_slice(&data),
                ChannelMsg::ExtendedData { data, ext: 1 } => stderr.extend_from_slice(&data),
                ChannelMsg::Close => break,
                ChannelMsg::Failure => return Err(SshError::Unended { host: host(), command: command(), reason: Unended::Refused, said: String::from_utf8_lossy_owned(stderr) }),
                message => completion = completion.record(message),
            }
        }
        completion.result(connection.host(), command, &stderr).map(|status| CommandOutput { stdout, stderr, status })
    };
    match select(pin!(receiving), pin!(sending)).await {
        Either::Left((answered, _unsent)) => answered,
        Either::Right((Ok(()), receiving)) => receiving.await,
        Either::Right((Err(unsent), receiving)) => match receiving.await {
            Err(SshError::Unended { reason: Unended::Statusless, ref said, .. }) if said.is_empty() => Err(unsent.into()),
            answered => answered,
        },
    }
}
