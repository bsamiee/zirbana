use core::mem::DropGuard;
use core::net::SocketAddr;
use core::pin::pin;
use core::time::Duration;
use core::{fmt, future};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::error::Report;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;
use std::{io, panic};

use futures::future::{Either, select};
use futures::stream;
use russh::client::{self, AuthResult, ChannelOpenHandle, Handle, Msg, Session};
use russh::keys::ssh_key::Fingerprint;
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{Channel, ChannelMsg, ChannelOpenFailure, ChannelStream, Preferred, Sig};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio::time;
use tokio_util::io::StreamReader;
use zirbana_document::Ssh;

#[derive(Debug, thiserror::Error)]
pub enum MachineError {
    #[error("`{host}` presented the host key {presented}, where the store keeps {kept}")]
    HostKey { host: String, kept: Box<Fingerprint>, presented: Box<Fingerprint> },
    #[error("`{host}` {step}")]
    Refused { host: String, step: Step },
    #[error("`{command}` on `{host}` {failed}")]
    Command { host: String, command: String, failed: Failed },
    #[error(transparent)]
    Quote(#[from] shlex::QuoteError),
    #[error(transparent)]
    Ssh(#[from] russh::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum Step {
    #[error("answered and authenticated no SSH connection within {} seconds", CONNECT.as_secs())]
    Connect,
    #[error("refused `{user}` by the key the secret store holds for it")]
    Key { user: String },
    #[error("refused a remote forward of its loopback port {port}: its SSH server needs `AllowTcpForwarding yes`")]
    Forward { port: u32 },
}

#[derive(Debug, thiserror::Error)]
pub enum Failed {
    #[error("exited {status}: {err}")]
    Exited { status: u32, err: String },
    #[error("ended by the signal {signal:?}")]
    Signalled { signal: Sig },
    #[error("ended with no exit status")]
    Unended,
    #[error("was refused by the SSH server")]
    Unrun,
}

const CONNECT: Duration = Duration::from_secs(30);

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
    type Error = MachineError;

    fn check_server_key(&mut self, server_public_key: &PublicKeyOrCertificate) -> impl Future<Output = Result<bool, MachineError>> + Send {
        let presented = match server_public_key {
            PublicKeyOrCertificate::PublicKey { key, hash_alg: _ } => key.key_data(),
            PublicKeyOrCertificate::Certificate(certificate) => certificate.public_key(),
        };
        let refused = || MachineError::HostKey { host: self.host.to_string(), kept: Box::new(self.kept.fingerprint(HashAlg::Sha256)), presented: Box::new(presented.fingerprint(HashAlg::Sha256)) };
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
    ) -> impl Future<Output = Result<(), MachineError>> + Send {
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

pub async fn connected(ssh: &Ssh, key: Arc<PrivateKey>, host_key: PublicKey) -> Result<Machine, MachineError> {
    connecting(ssh.host.as_ref().into(), ssh.user.as_deref().unwrap_or("root").into(), key, host_key).await
}

pub async fn again(machine: &Machine) -> Result<Machine, MachineError> { connecting(Arc::clone(&machine.host), Arc::clone(&machine.user), Arc::clone(&machine.key), machine.kept.clone()).await }

async fn connecting(host: Arc<str>, user: Arc<str>, key: Arc<PrivateKey>, kept: PublicKey) -> Result<Machine, MachineError> {
    let preferred = Preferred { key: Cow::Owned(vec![kept.algorithm()]), ..Preferred::default() };
    let config = client::Config { keepalive_interval: Some(Duration::from_secs(15)), keepalive_max: 3, nodelay: true, preferred, ..client::Config::default() };
    let forwards = Arc::<Mutex<BTreeMap<u32, SocketAddr>>>::default();
    let remote = Remote { host: Arc::clone(&host), kept: kept.clone(), forwards: Arc::clone(&forwards), relays: JoinSet::new() };
    let authenticated = async {
        let mut handle = client::connect(Arc::new(config), (&*host, 22), remote).await?;
        let answer = handle.authenticate_publickey(&*user, PrivateKeyWithHashAlg::new(Arc::clone(&key), None)).await?;
        Ok::<_, MachineError>((handle, answer))
    };
    match time::timeout(CONNECT, authenticated).await.map_err(|_elapsed| MachineError::Refused { host: host.to_string(), step: Step::Connect })?? {
        (handle, AuthResult::Success) => Ok(Machine { host, user, key, kept, handle: Arc::new(handle), forwards }),
        (_, AuthResult::Failure { remaining_methods: _, partial_success: _ }) => Err(MachineError::Refused { host: host.to_string(), step: Step::Key { user: user.to_string() } }),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    pub out: Vec<u8>,
    pub err: Vec<u8>,
    pub status: u32,
}

pub async fn ran(machine: &Machine, command: &str, input: impl AsyncRead + Unpin) -> Result<Ran, MachineError> {
    let channel = machine.handle.channel_open_session().await?;
    channel.exec(true, command).await?;
    let (mut read, write) = channel.split();
    let failed = |failed| MachineError::Command { host: machine.host.to_string(), command: command.to_owned(), failed };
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
                ChannelMsg::Failure => return Err(failed(Failed::Unrun)),
                _ => {}
            }
        }
        match (status, signal) {
            (Some(status), _) => Ok(Ran { out, err, status }),
            (None, Some(signal)) => Err(failed(Failed::Signalled { signal })),
            (None, None) => Err(failed(Failed::Unended)),
        }
    };
    match select(pin!(receiving), pin!(sending)).await {
        Either::Left((ran, _unsent)) => ran,
        Either::Right((sent, receiving)) => {
            let ran = receiving.await;
            sent?;
            ran
        }
    }
}

pub async fn written(machine: &Machine, path: &str, mode: u32, root: bool, bytes: impl AsyncRead + Unpin) -> Result<(), MachineError> {
    let (staged, sudo) = (format!("{path}.tmp"), if root { ["sudo", "-n"].as_slice() } else { &[] });
    let install = shlex::try_join(sudo.iter().copied().chain(["install", "-D", "-m", &format!("{mode:04o}"), "/dev/stdin", &staged]))?;
    let command = format!("{install} && {}", shlex::try_join(sudo.iter().copied().chain(["mv", "-f", &staged, path]))?);
    succeeded(machine, &command, ran(machine, &command, bytes).await?).map(drop)
}

pub(crate) fn succeeded(machine: &Machine, command: &str, ran: Ran) -> Result<Ran, MachineError> {
    if ran.status == 0 {
        return Ok(ran);
    }
    let failed = Failed::Exited { status: ran.status, err: String::from_utf8_lossy(&ran.err).into_owned() };
    Err(MachineError::Command { host: machine.host.to_string(), command: command.to_owned(), failed })
}

pub async fn forwarded(machine: &Machine, port: u32, local: SocketAddr) -> Result<u32, MachineError> {
    if machine.forwards.lock().get(&port) == Some(&local) {
        return Ok(port);
    }
    let refused = || MachineError::Refused { host: machine.host.to_string(), step: Step::Forward { port } };
    loop {
        match (machine.handle.tcpip_forward("127.0.0.1", port).await, port) {
            (Ok(bound), 0) | (Ok(_), bound) => {
                machine.forwards.lock().insert(bound, local);
                return Ok(bound);
            }
            (Err(russh::Error::RequestDenied), 1..) => match machine.handle.channel_open_direct_tcpip("127.0.0.1", port, "127.0.0.1", 0).await {
                Ok(held) => {
                    held.close().await?;
                    time::sleep(Duration::from_secs(1)).await;
                }
                Err(russh::Error::ChannelOpenFailure(_)) => return Err(refused()),
                Err(error) => return Err(error.into()),
            },
            (Err(russh::Error::RequestDenied), 0) => return Err(refused()),
            (Err(error), _) => return Err(error.into()),
        }
    }
}

pub(crate) async fn dial_stdio(machine: &Machine) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + use<>, russh::Error> {
    const DIAL: &str = "docker system dial-stdio";
    let channel = machine.handle.channel_open_session().await?;
    channel.exec(true, DIAL).await?;
    let (reader, write) = channel.split();
    let writer = write.make_writer();
    let guard = DropGuard::new(write, |write| {
        #[cfg_attr(dylint_lib = "rasm_lints", expect(detached_task, reason = "A drop cannot wait, and the close it sends ends once the session takes it"))]
        tokio::spawn(async move { write.close().await.unwrap_or_else(|error| tracing::debug!(error = %Report::new(&error), "a channel of `dial-stdio` closed in failure")) });
    });
    let output = stream::unfold((reader, Vec::new(), Arc::clone(&machine.host), guard), async |(mut read, mut err, host, closing)| {
        let failed = loop {
            match read.wait().await? {
                ChannelMsg::Data { data } => return Some((Ok(data), (read, err, host, closing))),
                ChannelMsg::ExtendedData { data, ext: 1 } => err.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status: status @ 1.. } => break Failed::Exited { status, err: String::from_utf8_lossy(&err).into_owned() },
                ChannelMsg::ExitSignal { signal_name, core_dumped: _, error_message: _, lang_tag: _ } => break Failed::Signalled { signal: signal_name },
                ChannelMsg::Failure => break Failed::Unrun,
                _ => {}
            }
        };
        let failed = io::Error::other(MachineError::Command { host: host.to_string(), command: DIAL.to_owned(), failed });
        Some((Err(failed), (read, err, host, closing)))
    });
    Ok(tokio::io::join(StreamReader::new(Box::pin(output)), writer))
}

pub(crate) async fn direct(machine: &Machine, address: SocketAddr) -> Result<ChannelStream<Msg>, russh::Error> {
    let channel = machine.handle.channel_open_direct_tcpip(address.ip().to_string(), address.port().into(), "127.0.0.1", 0).await?;
    Ok(channel.into_stream())
}
