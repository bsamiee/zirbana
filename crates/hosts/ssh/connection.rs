use core::mem::DropGuard;
use core::num::NonZero;
use core::pin::pin;
use core::{fmt, future};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::error::Report;
use std::io;
use std::sync::nonpoison::Mutex;
use std::sync::{Arc, OnceLock};

use russh::client::{self, AuthResult, ChannelOpenHandle, Handle, Msg, Session};
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate, decode_secret_key};
use russh::{Channel, ChannelOpenFailure, ChannelWriteHalf, Preferred};
use rustix::net::sockopt;
use secrecy::{ExposeSecret, SecretString};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use zirbana_document::Ssh;

use crate::SshError;
use crate::forward::{Route, relay};

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Clone)]
pub struct Connection {
    pub(crate) host: Arc<str>,
    user: Arc<str>,
    port: NonZero<u16>,
    key: Arc<PrivateKey>,
    kept: PublicKey,
    pub(crate) handle: Arc<Handle<Handler>>,
    pub(crate) forwards: Arc<Mutex<BTreeMap<u32, Route>>>,
    pub(crate) ended: CancellationToken,
}

impl Connection {
    pub async fn open(ssh: &Ssh, key: &SecretString, host_key: Option<&PublicKey>) -> Result<Self, SshError> {
        let key = identity(key, ssh.host.as_ref(), ssh.user.as_ref())?;
        connecting(ssh.host.as_ref().into(), ssh.user.as_ref().into(), ssh.port, Arc::new(key), host_key.cloned()).await
    }

    #[must_use]
    pub fn host(&self) -> &str { &self.host }

    #[must_use]
    pub fn user(&self) -> &str { &self.user }

    #[must_use]
    pub const fn host_key(&self) -> &PublicKey { &self.kept }

    pub(crate) async fn channel<F>(&self, open: impl FnOnce(Arc<Handle<Handler>>) -> F) -> Result<Channel<Msg>, russh::Error>
    where F: Future<Output = Result<Channel<Msg>, russh::Error>> + Send + 'static {
        let (ready, opened) = oneshot::channel();
        let pending = open(self.handle.clone());
        let runtime = tokio::runtime::Handle::current();
        tokio::spawn(async move {
            if ready.is_closed() {
                return;
            }
            let guarded = pending.await.map(|confirmed| {
                DropGuard::new(confirmed, move |abandoned: Channel<Msg>| {
                    let (read, write) = abandoned.split();
                    drop(read);
                    runtime.spawn(async move { drop(write.close().await) });
                })
            });
            drop(ready.send(guarded));
        });
        opened.await.map_err(|_| russh::Error::Disconnect)?.map(DropGuard::dismiss)
    }
}

impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct("Connection").field("host", &self.host).field("user", &self.user).field("port", &self.port).finish_non_exhaustive() }
}

pub(crate) struct Handler {
    host: Arc<str>,
    known: Option<PublicKey>,
    observed: Arc<OnceLock<PublicKey>>,
    forwards: Arc<Mutex<BTreeMap<u32, Route>>>,
    relays: JoinSet<()>,
    _lifetime: tokio_util::sync::DropGuard,
}

impl client::Handler for Handler {
    type Error = SshError;

    fn check_server_key(&mut self, server_public_key: &PublicKeyOrCertificate) -> impl Future<Output = Result<bool, SshError>> + Send {
        let presented = match server_public_key {
            PublicKeyOrCertificate::PublicKey { key, hash_alg: _ } => key.key_data(),
            PublicKeyOrCertificate::Certificate(certificate) => certificate.public_key(),
        };
        future::ready(match self.observed.get().or(self.known.as_ref()) {
            Some(kept) if presented != kept.key_data() =>
                Err(SshError::HostKey { host: self.host.to_string(), kept: Box::new(kept.fingerprint(HashAlg::Sha256)), presented: Box::new(presented.fingerprint(HashAlg::Sha256)) }),
            Some(_) | None => {
                self.observed.get_or_init(|| PublicKey::new(presented.clone(), ""));
                Ok(true)
            }
        })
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
    ) -> impl Future<Output = Result<(), SshError>> + Send {
        let route = self.forwards.lock().get(&connected_port).cloned();
        async move {
            let Some(Route { local, ended }) = route else {
                reply.reject(ChannelOpenFailure::ConnectFailed).await;
                return Ok(());
            };
            while let Some(finished) = self.relays.try_join_next() {
                finished.unwrap_or_else(|error| tracing::warn!(%error, "a forwarded connection task ended in failure"));
            }
            let relay = async move {
                let stopped = pin!(ended.cancelled());
                let dialing = pin!(TcpStream::connect(local));
                match futures::future::select(stopped, dialing).await {
                    futures::future::Either::Left(_) => reply.reject(ChannelOpenFailure::ConnectFailed).await,
                    futures::future::Either::Right((Err(refused), _)) => {
                        reply.reject(ChannelOpenFailure::ConnectFailed).await;
                        tracing::warn!(%local, error = %Report::new(&refused), "a forwarded connection could not reach its destination");
                    }
                    futures::future::Either::Right((Ok(stream), _)) => {
                        reply.accept().await;
                        if let Err(error) = relay(channel, stream, &ended).await {
                            tracing::warn!(%local, error = %Report::new(&error), "a forwarded connection ended in failure");
                        }
                    }
                }
            };
            self.relays.spawn(relay);
            Ok(())
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn closing(write: ChannelWriteHalf<Msg>) -> DropGuard<ChannelWriteHalf<Msg>, impl FnOnce(ChannelWriteHalf<Msg>)> {
    let runtime = tokio::runtime::Handle::current();
    DropGuard::new(write, move |write| {
        runtime.spawn(async move { write.close().await.unwrap_or_else(|error| tracing::debug!(error = %Report::new(&error), "an SSH channel closed in failure")) });
    })
}

fn identity(key: &SecretString, host: &str, user: &str) -> Result<PrivateKey, SshError> {
    decode_secret_key(key.expose_secret(), None).map_err(|source| SshError::PrivateKey { host: host.to_owned(), user: user.to_owned(), source: Box::new(source) })
}

pub fn public_key(key: &SecretString, host: &str, user: &str) -> Result<PublicKey, SshError> { Ok(identity(key, host, user)?.public_key().clone()) }

pub async fn connected(ssh: &Ssh, key: Arc<PrivateKey>, host_key: PublicKey) -> Result<Connection, SshError> {
    connecting(ssh.host.as_ref().into(), ssh.user.as_ref().into(), ssh.port, key, Some(host_key)).await
}

pub async fn again(connection: &Connection) -> Result<Connection, SshError> {
    connecting(connection.host.clone(), connection.user.clone(), connection.port, connection.key.clone(), Some(connection.kept.clone())).await
}

async fn connecting(host: Arc<str>, user: Arc<str>, port: NonZero<u16>, key: Arc<PrivateKey>, known: Option<PublicKey>) -> Result<Connection, SshError> {
    let mut preferred = Preferred::default();
    if let Some(algorithm) = known.as_ref().map(PublicKey::algorithm) {
        preferred.key = Cow::Owned(match algorithm {
            russh::keys::Algorithm::Rsa { .. } => preferred.key.iter().filter(|choice| matches!(choice, russh::keys::Algorithm::Rsa { .. })).cloned().collect(),
            algorithm => vec![algorithm],
        });
    }
    let config = client::Config { preferred, ..client::Config::default() };
    let forwards = Arc::<Mutex<BTreeMap<u32, Route>>>::default();
    let observed = Arc::new(OnceLock::new());
    let ended = CancellationToken::new();
    let remote = Handler { host: host.clone(), known, observed: observed.clone(), forwards: forwards.clone(), relays: JoinSet::new(), _lifetime: ended.clone().drop_guard() };
    let opened = async {
        let stream = TcpStream::connect((&*host, port.get())).await?;
        stream.set_nodelay(true)?;
        sockopt::set_socket_keepalive(&stream, true)?;
        Ok::<_, io::Error>(stream)
    };
    let stream = opened.await.map_err(|source| SshError::Unreached { host: host.to_string(), port, source })?;
    let mut handle = client::connect_stream(Arc::new(config), stream, remote).await?;
    let kept = observed.get().cloned().ok_or_else(|| SshError::Unidentified { host: host.to_string() })?;
    let signing = if key.algorithm().is_rsa() { Some(handle.best_supported_rsa_hash().await?.flatten().unwrap_or(HashAlg::Sha512)) } else { None };
    match handle.authenticate_publickey(&*user, PrivateKeyWithHashAlg::new(key.clone(), signing)).await? {
        AuthResult::Success => Ok(Connection { host, user, port, key, kept, handle: Arc::new(handle), forwards, ended }),
        AuthResult::Failure { remaining_methods: _, partial_success: _ } => Err(SshError::Login { host: host.to_string(), user: user.to_string() }),
    }
}
