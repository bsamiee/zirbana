use core::mem::DropGuard;
use core::net::SocketAddr;
use core::pin::pin;
use core::time::Duration;
use core::{fmt, future, iter};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::error::Report;
use std::ffi::{OsStr, OsString};
use std::fs::Permissions;
use std::os::unix::ffi::OsStringExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;
use std::{io, panic, process};

use futures::channel::oneshot;
use futures::future::{Either, select};
use futures::stream;
use russh::client::{self, AuthResult, ChannelOpenHandle, Handle, Msg, Session};
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{Channel, ChannelMsg, ChannelOpenFailure, ChannelStream, Preferred};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio::time;
use tokio::time::error::Elapsed;
use tokio_util::io::StreamReader;
use zirbana_document::Ssh;
use zirbana_types::Scope;

use crate::{At, Call, DriverError, Unended, Unforwarded};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const RAISED: [&str; 4] = ["sh", "-c", r#"test "$(id -u)" -eq 0 && exec "$@"; exec sudo -n "$@""#, "sh"];
pub(crate) const STAGED: &str = "mkdir -p \"${1%/*}\" && staged=$(mktemp \"${1%/*}/.${1##*/}.XXXXXX\") && trap 'rm -f \"$staged\"' EXIT && cat > \"$staged\" && \
    test \"$(wc -c < \"$staged\")\" -eq \"$3\" && chmod \"$2\" \"$staged\" && sync && mv -f \"$staged\" \"$1\" && sync";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct Ran {
    pub out: Vec<u8>,
    pub err: Vec<u8>,
    pub status: u32,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Clone)]
pub struct Machine {
    pub(crate) host: Arc<str>,
    pub(crate) user: Arc<str>,
    key: Arc<PrivateKey>,
    kept: PublicKey,
    handle: Arc<Handle<Remote>>,
    forwards: Arc<Mutex<BTreeMap<u32, SocketAddr>>>,
}

impl fmt::Debug for Machine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct("Machine").field("host", &self.host).field("user", &self.user).finish_non_exhaustive() }
}

struct Remote {
    host: Arc<str>,
    kept: PublicKey,
    forwards: Arc<Mutex<BTreeMap<u32, SocketAddr>>>,
    relays: JoinSet<()>,
}

impl client::Handler for Remote {
    type Error = DriverError;

    fn check_server_key(&mut self, server_public_key: &PublicKeyOrCertificate) -> impl Future<Output = Result<bool, DriverError>> + Send {
        let presented = match server_public_key {
            PublicKeyOrCertificate::PublicKey { key, hash_alg: _ } => key.key_data(),
            PublicKeyOrCertificate::Certificate(certificate) => certificate.public_key(),
        };
        let refused = || DriverError::HostKey { host: self.host.to_string(), kept: Box::new(self.kept.fingerprint(HashAlg::Sha256)), presented: Box::new(presented.fingerprint(HashAlg::Sha256)) };
        future::ready((presented == self.kept.key_data()).ok_or_else(refused).map(|()| true))
    }

    fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<Msg>,
        _connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> impl Future<Output = Result<(), DriverError>> + Send {
        let Some(local) = self.forwards.lock().get(&connected_port).copied() else { return future::ready(Ok(())) };
        while let Some(joined) = self.relays.try_join_next() {
            if let Err(failed) = joined
                && failed.is_panic()
            {
                panic::resume_unwind(failed.into_panic());
            }
        }
        self.relays.spawn(async move {
            let relayed = match TcpStream::connect(local).await {
                Ok(mut stream) => {
                    reply.accept().await;
                    tokio::io::copy_bidirectional(&mut channel.into_stream(), &mut stream).await.map(drop)
                }
                Err(refused) => {
                    reply.reject(ChannelOpenFailure::ConnectFailed).await;
                    Err(refused)
                }
            };
            relayed.unwrap_or_else(|error| tracing::warn!(%local, error = %Report::new(&error), "a forwarded connection ended in failure"));
        });
        future::ready(Ok(()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn connected(ssh: &Ssh, key: Arc<PrivateKey>, host_key: PublicKey) -> Result<Machine, DriverError> { connecting(ssh.host.as_ref().into(), ssh.user.as_ref().into(), key, host_key).await }

pub async fn again(machine: &Machine) -> Result<Machine, DriverError> { connecting(Arc::clone(&machine.host), Arc::clone(&machine.user), Arc::clone(&machine.key), machine.kept.clone()).await }

async fn connecting(host: Arc<str>, user: Arc<str>, key: Arc<PrivateKey>, kept: PublicKey) -> Result<Machine, DriverError> {
    const CONNECT: Duration = Duration::from_secs(30);
    let preferred = Preferred { key: Cow::Owned(vec![kept.algorithm()]), ..Preferred::default() };
    let config = client::Config { keepalive_interval: Some(Duration::from_secs(15)), keepalive_max: 3, nodelay: true, preferred, ..client::Config::default() };
    let forwards = Arc::<Mutex<BTreeMap<u32, SocketAddr>>>::default();
    let remote = Remote { host: Arc::clone(&host), kept: kept.clone(), forwards: Arc::clone(&forwards), relays: JoinSet::new() };
    let authenticated = async {
        let mut handle = client::connect(Arc::new(config), (&*host, 22), remote).await?;
        let answer = handle.authenticate_publickey(&*user, PrivateKeyWithHashAlg::new(Arc::clone(&key), None)).await?;
        Ok::<_, DriverError>((handle, answer))
    };
    let (handle, answer) = match time::timeout(CONNECT, authenticated).await {
        Ok(authenticated) => authenticated?,
        Err(Elapsed { .. }) => return Err(DriverError::Stalled { call: Call::Ssh { host: host.to_string() }, within: CONNECT }),
    };
    match answer {
        AuthResult::Success => Ok(Machine { host, user, key, kept, handle: Arc::new(handle), forwards }),
        AuthResult::Failure { remaining_methods: _, partial_success: _ } => Err(DriverError::Login { host: host.to_string(), user: user.to_string() }),
    }
}

pub async fn ran(machine: &Machine, command: &[u8], input: &[u8]) -> Result<Ran, DriverError> {
    let channel = machine.handle.channel_open_session().await?;
    channel.exec(true, command).await?;
    let (mut read, write) = channel.split();
    let (host, line) = (|| machine.host.to_string(), || String::from_utf8_lossy(command).into_owned());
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
                ChannelMsg::Failure => return Err(DriverError::Unended { host: host(), command: line(), reason: Unended::Refused }),
                _ => {}
            }
        }
        match (status, signal) {
            (Some(status), _) => Ok(Ran { out, err, status }),
            (None, Some(signal)) => Err(DriverError::Signalled { at: At::Host(host()), command: line(), signal: format!("{signal:?}") }),
            (None, None) => Err(DriverError::Unended { host: host(), command: line(), reason: Unended::Statusless }),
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

pub async fn succeeded(machine: &Machine, command: &[u8], input: &[u8]) -> Result<Vec<u8>, DriverError> {
    match ran(machine, command, input).await? {
        Ran { out, err: _, status: 0 } => Ok(out),
        Ran { out: _, err, status } => Err(DriverError::Exited {
            at: At::Host(machine.host.to_string()),
            command: String::from_utf8_lossy(command).into_owned(),
            status: i64::from(status),
            said: String::from_utf8_lossy_owned(err),
        }),
    }
}

#[expect(clippy::expect_used, reason = "A word holds no NUL: a definition's text holding one is refused at its decode, the engine's own words hold none, and no path a host names can hold one")]
pub(crate) fn spoken<'word, W>(words: W) -> OsString
where W: IntoIterator<Item = &'word OsStr> {
    let line = shlex::bytes::try_join(words.into_iter().map(OsStr::as_encoded_bytes));
    OsString::from_vec(line.expect("a command line joins words that hold no NUL"))
}

pub(crate) fn spelled(command: &process::Command) -> String { spoken(iter::chain([command.get_program()], command.get_args())).display().to_string() }

pub async fn written(machine: &Machine, path: &Path, mode: &Permissions, scope: Scope, bytes: &[u8]) -> Result<(), DriverError> {
    let (octal, size) = (format!("{:o}", mode.mode() & 0o7777), bytes.len().to_string());
    let raise: &[&str] = match scope {
        Scope::User => &[],
        Scope::System => &RAISED,
    };
    let words = [OsStr::new("sh"), OsStr::new("-c"), OsStr::new(STAGED), OsStr::new("sh"), path.as_os_str(), OsStr::new(&octal), OsStr::new(&size)];
    let line = spoken(iter::chain(raise.iter().map(OsStr::new), words));
    succeeded(machine, line.as_encoded_bytes(), bytes).await.map(drop)
}

pub async fn forwarded(machine: &Machine, port: u32, local: SocketAddr) -> Result<u32, DriverError> {
    if machine.forwards.lock().get(&port) == Some(&local) {
        return Ok(port);
    }
    let refused = |reason| DriverError::Forward { host: machine.host.to_string(), port, reason };
    let probed = match (machine.handle.tcpip_forward("127.0.0.1", port).await, port) {
        (Ok(bound), 0) | (Ok(_), bound) => {
            machine.forwards.lock().insert(bound, local);
            return Ok(bound);
        }
        (Err(russh::Error::RequestDenied), 1..) => machine.handle.channel_open_direct_tcpip("127.0.0.1", port, "127.0.0.1", 0).await,
        (Err(russh::Error::RequestDenied), 0) => return Err(refused(Unforwarded::Disallowed)),
        (Err(error), _) => return Err(error.into()),
    };
    match probed {
        Ok(held) => {
            held.close().await?;
            Err(refused(Unforwarded::Held))
        }
        Err(russh::Error::ChannelOpenFailure(_)) => Err(refused(Unforwarded::Disallowed)),
        Err(error) => Err(error.into()),
    }
}

pub(crate) async fn dial_stdio(machine: &Machine) -> Result<(impl AsyncRead + AsyncWrite + Unpin + Send + use<>, oneshot::Receiver<DriverError>), DriverError> {
    const DIAL: &str = "docker system dial-stdio";
    let channel = machine.handle.channel_open_session().await?;
    channel.exec(true, DIAL).await?;
    let (reader, write) = channel.split();
    let writer = write.make_writer();
    let (sender, ended) = oneshot::channel();
    let guard = DropGuard::new(write, |write| {
        #[cfg_attr(dylint_lib = "rasm_lints", expect(detached_task, reason = "A drop cannot wait, and the close it sends ends once the session takes it"))]
        tokio::spawn(async move { write.close().await.unwrap_or_else(|error| tracing::debug!(error = %Report::new(&error), "a channel of `dial-stdio` closed in failure")) });
    });
    let output = stream::unfold((reader, Vec::new(), Arc::clone(&machine.host), Some(sender), guard), async |(mut read, mut err, host, ending, closing)| {
        let failed = loop {
            match read.wait().await? {
                ChannelMsg::Data { data } => return Some((Ok(data), (read, err, host, ending, closing))),
                ChannelMsg::ExtendedData { data, ext: 1 } => err.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status: status @ 1.. } => {
                    break DriverError::Exited { at: At::Host(host.to_string()), command: DIAL.to_owned(), status: i64::from(status), said: String::from_utf8_lossy(&err).into_owned() };
                }
                ChannelMsg::ExitSignal { signal_name, core_dumped: _, error_message: _, lang_tag: _ } => {
                    break DriverError::Signalled { at: At::Host(host.to_string()), command: DIAL.to_owned(), signal: format!("{signal_name:?}") };
                }
                ChannelMsg::Failure => break DriverError::Unended { host: host.to_string(), command: DIAL.to_owned(), reason: Unended::Refused },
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

pub(crate) async fn direct(machine: &Machine, address: SocketAddr) -> Result<ChannelStream<Msg>, russh::Error> {
    let channel = machine.handle.channel_open_direct_tcpip(address.ip().to_string(), address.port().into(), "127.0.0.1", 0).await?;
    Ok(channel.into_stream())
}
