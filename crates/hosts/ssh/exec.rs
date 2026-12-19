use core::iter;
use core::mem::DropGuard;
use core::pin::pin;
use std::ffi::OsStr;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use futures::channel::oneshot;
use futures::future::{Either, select};
use futures::{TryStreamExt, stream};
use russh::client::Msg;
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::io::StreamReader;
use zirbana_document::Scope;

use crate::connection::closing;
use crate::{Connection, SshError, Unended};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const RAISED: [&str; 4] = ["sh", "-c", r#"test "$(id -u)" -eq 0 && exec "$@"; exec sudo -n "$@""#, "sh"];
pub const STAGED: &str = "mkdir -p \"${1%/*}\" && staged=$(mktemp \"${1%/*}/.${1##*/}.XXXXXX\") && trap 'rm -f \"$staged\"' EXIT && cat > \"$staged\" && \
    test \"$(wc -c < \"$staged\")\" -eq \"$3\" && chmod \"$2\" \"$staged\" && sync && mv -f \"$staged\" \"$1\" && sync";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct CommandOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: u32,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn ran<I>(connection: &Connection, command: I, input: &[u8]) -> Result<CommandOutput, SshError>
where I: IntoIterator<Item: AsRef<OsStr>> {
    exchange(connection, &quote(command)?, input).await
}

pub async fn succeeded<I>(connection: &Connection, command: I, input: &[u8]) -> Result<Vec<u8>, SshError>
where I: IntoIterator<Item: AsRef<OsStr>> {
    let line = quote(command)?;
    match exchange(connection, &line, input).await? {
        CommandOutput { stdout, stderr: _, status: 0 } => Ok(stdout),
        CommandOutput { stdout: _, stderr, status } =>
            Err(SshError::Exited { host: connection.host().to_owned(), command: String::from_utf8_lossy_owned(line), status, said: String::from_utf8_lossy_owned(stderr) }),
    }
}

pub async fn written(connection: &Connection, path: &Path, mode: &Permissions, scope: Scope, bytes: &[u8]) -> Result<(), SshError> {
    let (octal, size) = (format!("{:o}", mode.mode() & 0o7777), bytes.len().to_string());
    let raise: &[&str] = match scope {
        Scope::User => &[],
        Scope::System => &RAISED,
    };
    let words = [OsStr::new("sh"), OsStr::new("-c"), OsStr::new(STAGED), OsStr::new("sh"), path.as_os_str(), OsStr::new(&octal), OsStr::new(&size)];
    succeeded(connection, iter::chain(raise.iter().map(OsStr::new), words), bytes).await.map(drop)
}

pub async fn exec_stdio<I>(connection: &Connection, command: I) -> Result<(impl AsyncRead + AsyncWrite + Unpin + Send + use<I>, oneshot::Receiver<SshError>), SshError>
where I: IntoIterator<Item: AsRef<OsStr>> {
    let line = quote(command)?;
    let (mut reader, write) = session(connection).await?;
    write.exec(true, line.as_slice()).await?;
    let writer = write.make_writer();
    let (sender, ended) = oneshot::channel();
    let (packets, mut output) = mpsc::channel(1);
    let host = connection.host.clone();
    let monitoring = tokio::spawn(async move {
        let mut packets = Some(packets);
        let mut stderr = Vec::new();
        let mut status = None;
        let mut signal = None;
        let mut reason = Unended::Statusless;
        while let Some(message) = reader.wait().await {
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
                ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                ChannelMsg::ExitSignal { signal_name, .. } => signal = Some(signal_name),
                ChannelMsg::Failure => {
                    reason = Unended::Refused;
                    break;
                }
                ChannelMsg::Close => break,
                _ => (),
            }
        }
        let description = || String::from_utf8_lossy_owned(line);
        let failure = match (status, signal) {
            (Some(0), _) => return,
            (Some(status), _) => SshError::Exited { host: host.to_string(), command: description(), status, said: String::from_utf8_lossy_owned(stderr) },
            (None, Some(signal)) => SshError::Signalled { host: host.to_string(), command: description(), signal },
            (None, None) => SshError::Unended { host: host.to_string(), command: description(), reason },
        };
        let failed = sender.send(failure);
        if let Some(packets) = packets {
            let error = failed.map_or_else(io::Error::other, |()| io::ErrorKind::ConnectionAborted.into());
            drop(packets.send(Err(error)).await);
        }
    });
    let monitoring = DropGuard::new(monitoring, |task: JoinHandle<()>| task.abort());
    let read = stream::poll_fn(move |cx| {
        let _owned = (&monitoring, &write);
        output.poll_recv(cx)
    });
    Ok((tokio::io::join(StreamReader::new(read), writer), ended))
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

async fn exchange(connection: &Connection, line: &[u8], input: &[u8]) -> Result<CommandOutput, SshError> {
    let (read, write) = session(connection).await?;
    write.exec(true, line).await?;
    let (host, command) = (|| connection.host().to_owned(), || String::from_utf8_lossy(line).into_owned());
    let sending = async {
        write.data(input).await?;
        write.eof().await
    };
    let receiving = async {
        let (stdout, stderr, status, signal) = stream::unfold(read, async |mut reader| Some((Ok(reader.wait().await?), reader)))
            .try_fold((Vec::new(), Vec::new(), None, None), async |(mut stdout, mut stderr, status, signal), message| match message {
                ChannelMsg::Data { data } => {
                    stdout.extend_from_slice(&data);
                    Ok((stdout, stderr, status, signal))
                }
                ChannelMsg::ExtendedData { data, ext: 1 } => {
                    stderr.extend_from_slice(&data);
                    Ok((stdout, stderr, status, signal))
                }
                ChannelMsg::ExitStatus { exit_status } => Ok((stdout, stderr, Some(exit_status), signal)),
                ChannelMsg::ExitSignal { signal_name, core_dumped: _, error_message: _, lang_tag: _ } => Ok((stdout, stderr, status, Some(signal_name))),
                ChannelMsg::Failure => Err(SshError::Unended { host: host(), command: command(), reason: Unended::Refused }),
                _ => Ok((stdout, stderr, status, signal)),
            })
            .await?;
        match (status, signal) {
            (Some(status), _) => Ok(CommandOutput { stdout, stderr, status }),
            (None, Some(signal)) => Err(SshError::Signalled { host: host(), command: command(), signal }),
            (None, None) => Err(SshError::Unended { host: host(), command: command(), reason: Unended::Statusless }),
        }
    };
    match select(pin!(receiving), pin!(sending)).await {
        Either::Left((answered, _unsent)) => answered,
        Either::Right((Ok(()), receiving)) => receiving.await,
        Either::Right((Err(unsent), receiving)) => match receiving.await {
            Err(SshError::Unended { reason: Unended::Statusless, .. }) => Err(unsent.into()),
            answered => answered,
        },
    }
}
