use core::iter;
use core::mem::DropGuard;
use core::pin::pin;
use std::error::Report;
use std::ffi::OsStr;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;

use futures::channel::oneshot;
use futures::future::{Either, select};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use russh::ChannelMsg;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::io::StreamReader;
use zirbana_document::Scope;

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
    exchange(connection, &quote(command), input).await
}

pub async fn succeeded<I>(connection: &Connection, command: I, input: &[u8]) -> Result<Vec<u8>, SshError>
where I: IntoIterator<Item: AsRef<OsStr>> {
    let line = quote(command);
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
    let line = quote(command);
    let channel = connection.handle.channel_open_session().await?;
    channel.exec(true, line.as_slice()).await?;
    let (reader, write) = channel.split();
    let writer = write.make_writer();
    let (sender, ended) = oneshot::channel();
    let guard = DropGuard::new(write, |write| {
        #[cfg_attr(dylint_lib = "taraz", expect(detached_task, reason = "A drop cannot wait, and the close it sends ends once the session takes it"))]
        tokio::spawn(async move { write.close().await.unwrap_or_else(|error| tracing::debug!(error = %Report::new(&error), "a channel of a streamed command closed in failure")) });
    });
    let state = (reader, Vec::<u8>::new(), connection.host.clone(), Arc::<str>::from(String::from_utf8_lossy(&line)), Some(sender), guard);
    let output = stream::unfold(state, async |(mut read, mut err, host, text, mut ending, closing)| {
        let output = match read.wait().await? {
            ChannelMsg::Data { data } => Some(Ok(data)),
            ChannelMsg::ExtendedData { data, ext: 1 } => {
                err.extend_from_slice(&data);
                None
            }
            ChannelMsg::ExitStatus { exit_status: status @ 1.. } =>
                Some(Err(SshError::Exited { host: host.to_string(), command: text.to_string(), status, said: String::from_utf8_lossy(&err).into_owned() })),
            ChannelMsg::ExitSignal { signal_name, core_dumped: _, error_message: _, lang_tag: _ } =>
                Some(Err(SshError::Signalled { host: host.to_string(), command: text.to_string(), signal: signal_name })),
            ChannelMsg::Failure => Some(Err(SshError::Unended { host: host.to_string(), command: text.to_string(), reason: Unended::Refused })),
            _ => None,
        };
        let carried = output.transpose().map_err(|failed| match ending.take() {
            Some(waiting) => waiting.send(failed),
            None => Err(failed),
        });
        Some((carried.transpose(), (read, err, host, text, ending, closing)))
    })
    .filter_map(core::future::ready)
    .map_err(|delivery| delivery.map_or_else(io::Error::other, |()| io::ErrorKind::ConnectionAborted.into()));
    Ok((tokio::io::join(StreamReader::new(Box::pin(output)), writer), ended))
}

#[expect(clippy::expect_used, reason = "A word holds no NUL: a definition's text holding one is refused at its decode, the engine's own words hold none, and no path a host names can hold one")]
fn quote<I>(command: I) -> Vec<u8>
where I: IntoIterator<Item: AsRef<OsStr>> {
    let words = command.into_iter().collect::<Vec<_>>();
    shlex::bytes::try_join(words.iter().map(|word| word.as_ref().as_encoded_bytes())).expect("a command line joins words that hold no NUL")
}

async fn exchange(connection: &Connection, line: &[u8], input: &[u8]) -> Result<CommandOutput, SshError> {
    let channel = connection.handle.channel_open_session().await?;
    channel.exec(true, line).await?;
    let (read, write) = channel.split();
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
        Either::Right((Err(unsent), _unreceived)) => {
            write.close().await.unwrap_or_else(|error| tracing::debug!(error = %Report::new(&error), "a channel whose input failed closed in failure"));
            Err(unsent.into())
        }
    }
}
