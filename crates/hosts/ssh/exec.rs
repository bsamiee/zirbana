use core::iter;
use core::mem::DropGuard;
use core::pin::pin;
use std::error::Report;
use std::ffi::{OsStr, OsString};
use std::fs::Permissions;
use std::os::unix::ffi::OsStringExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;
use std::{io, process};

use futures::channel::oneshot;
use futures::future::{Either, select};
use futures::stream;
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
    pub out: Vec<u8>,
    pub err: Vec<u8>,
    pub status: u32,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn ran(connection: &Connection, command: &[u8], input: &[u8]) -> Result<CommandOutput, SshError> {
    let channel = connection.handle.channel_open_session().await?;
    channel.exec(true, command).await?;
    let (mut read, write) = channel.split();
    let (host, line) = (|| connection.host.to_string(), || String::from_utf8_lossy(command).into_owned());
    let sending = async {
        write.data(input).await?;
        write.eof().await
    };
    let receiving = async {
        let (mut out, mut err, mut status, mut signal) = (Vec::new(), Vec::new(), None, None);
        while let Some(message) = read.wait().await {
            match message {
                ChannelMsg::Data { data } => out.extend_from_slice(&data),
                ChannelMsg::ExtendedData { data, ext: 1 } => err.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                ChannelMsg::ExitSignal { signal_name, core_dumped: _, error_message: _, lang_tag: _ } => signal = Some(signal_name),
                ChannelMsg::Failure => return Err(SshError::Unended { host: host(), command: line(), reason: Unended::Refused }),
                _ => {}
            }
        }
        match (status, signal) {
            (Some(status), _) => Ok(CommandOutput { out, err, status }),
            (None, Some(signal)) => Err(SshError::Signalled { host: host(), command: line(), signal: format!("{signal:?}") }),
            (None, None) => Err(SshError::Unended { host: host(), command: line(), reason: Unended::Statusless }),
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

pub async fn succeeded(connection: &Connection, command: &[u8], input: &[u8]) -> Result<Vec<u8>, SshError> {
    match ran(connection, command, input).await? {
        CommandOutput { out, err: _, status: 0 } => Ok(out),
        CommandOutput { out: _, err, status } =>
            Err(SshError::Exited { host: connection.host.to_string(), command: String::from_utf8_lossy(command).into_owned(), status: i64::from(status), said: String::from_utf8_lossy_owned(err) }),
    }
}

#[expect(clippy::expect_used, reason = "A word holds no NUL: a definition's text holding one is refused at its decode, the engine's own words hold none, and no path a host names can hold one")]
pub fn spoken<'word, W>(words: W) -> OsString
where W: IntoIterator<Item = &'word OsStr> {
    let line = shlex::bytes::try_join(words.into_iter().map(OsStr::as_encoded_bytes));
    OsString::from_vec(line.expect("a command line joins words that hold no NUL"))
}

#[must_use]
pub fn spelled(command: &process::Command) -> String { spoken(iter::chain([command.get_program()], command.get_args())).display().to_string() }

pub async fn written(connection: &Connection, path: &Path, mode: &Permissions, scope: Scope, bytes: &[u8]) -> Result<(), SshError> {
    let (octal, size) = (format!("{:o}", mode.mode() & 0o7777), bytes.len().to_string());
    let raise: &[&str] = match scope {
        Scope::User => &[],
        Scope::System => &RAISED,
    };
    let words = [OsStr::new("sh"), OsStr::new("-c"), OsStr::new(STAGED), OsStr::new("sh"), path.as_os_str(), OsStr::new(&octal), OsStr::new(&size)];
    let line = spoken(iter::chain(raise.iter().map(OsStr::new), words));
    succeeded(connection, line.as_encoded_bytes(), bytes).await.map(drop)
}

pub async fn exec_stdio(connection: &Connection, command: &'static str) -> Result<(impl AsyncRead + AsyncWrite + Unpin + Send + use<>, oneshot::Receiver<SshError>), SshError> {
    let channel = connection.handle.channel_open_session().await?;
    channel.exec(true, command).await?;
    let (reader, write) = channel.split();
    let writer = write.make_writer();
    let (sender, ended) = oneshot::channel();
    let guard = DropGuard::new(write, |write| {
        #[cfg_attr(dylint_lib = "rasm_lints", expect(detached_task, reason = "A drop cannot wait, and the close it sends ends once the session takes it"))]
        tokio::spawn(async move { write.close().await.unwrap_or_else(|error| tracing::debug!(error = %Report::new(&error), "a channel of a streamed command closed in failure")) });
    });
    let output = stream::unfold((reader, Vec::new(), Arc::clone(&connection.host), Some(sender), guard), async |(mut read, mut err, host, ending, closing)| {
        let failed = loop {
            match read.wait().await? {
                ChannelMsg::Data { data } => return Some((Ok(data), (read, err, host, ending, closing))),
                ChannelMsg::ExtendedData { data, ext: 1 } => err.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status: status @ 1.. } => {
                    break SshError::Exited { host: host.to_string(), command: command.to_owned(), status: i64::from(status), said: String::from_utf8_lossy(&err).into_owned() };
                }
                ChannelMsg::ExitSignal { signal_name, core_dumped: _, error_message: _, lang_tag: _ } => {
                    break SshError::Signalled { host: host.to_string(), command: command.to_owned(), signal: format!("{signal_name:?}") };
                }
                ChannelMsg::Failure => break SshError::Unended { host: host.to_string(), command: command.to_owned(), reason: Unended::Refused },
                _ => {}
            }
        };
        let carried = match ending {
            Some(waiting) => waiting.send(failed).map_or_else(io::Error::other, |()| io::Error::from(io::ErrorKind::ConnectionAborted)),
            None => io::Error::other(failed),
        };
        Some((Err(carried), (read, err, host, None, closing)))
    });
    Ok((tokio::io::join(StreamReader::new(Box::pin(output)), writer), ended))
}
