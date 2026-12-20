use core::mem::DropGuard;
use core::num::NonZero;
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

use crate::error::SshError;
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
    pub(crate) forwards: Arc<Mutex<BTreeMap<u32, Arc<Route>>>>,
    pub(crate) forwarding: Arc<tokio::sync::Mutex<()>>,
    pub(crate) ended: CancellationToken,
}

impl Connection {
    pub async fn reconnect(&self) -> Result<Self, SshError> {
        connecting(self.host.clone(), self.user.clone(), self.port, self.key.clone(), Some(self.kept.clone())).await
    }

    pub async fn open(host: &str, port: NonZero<u16>, user: &str, key: &SecretString, host_key: Option<&PublicKey>) -> Result<Self, SshError> {
        Self::authenticated(host, port, user, Arc::new(identity(key, host, user)?), host_key).await
    }

    pub async fn authenticated(host: &str, port: NonZero<u16>, user: &str, key: Arc<PrivateKey>, host_key: Option<&PublicKey>) -> Result<Self, SshError> {
        connecting(host.into(), user.into(), port, key, host_key.cloned()).await
    }

    #[must_use]
    pub fn host(&self) -> &str { &self.host }

    #[must_use]
    pub fn user(&self) -> &str { &self.user }

    #[must_use]
    pub const fn host_key(&self) -> &PublicKey { &self.kept }

    #[must_use]
    pub fn is_closed(&self) -> bool { self.ended.is_cancelled() || self.handle.is_closed() }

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
    forwards: Arc<Mutex<BTreeMap<u32, Arc<Route>>>>,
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
            let Some(route) = route else {
                reply.reject(ChannelOpenFailure::ConnectFailed).await;
                return Ok(());
            };
            while let Some(finished) = self.relays.try_join_next() {
                finished.unwrap_or_else(|error| tracing::warn!(%error, "a forwarded connection task ended in failure"));
            }
            self.relays.spawn(async move {
                let Route { local, ended } = route.as_ref();
                let Some(local) = *local else {
                    reply.reject(ChannelOpenFailure::ConnectFailed).await;
                    return;
                };
                let dialing = tokio::select! {
                    biased;
                    () = ended.cancelled() => None,
                    connected = TcpStream::connect(local) => Some(connected),
                };
                match dialing {
                    None => reply.reject(ChannelOpenFailure::ConnectFailed).await,
                    Some(Err(refused)) => {
                        reply.reject(ChannelOpenFailure::ConnectFailed).await;
                        tracing::warn!(%local, error = %Report::new(&refused), "a forwarded connection could not reach its destination");
                    }
                    Some(Ok(stream)) => {
                        reply.accept().await;
                        if let Err(error) = relay(channel, stream, ended).await {
                            tracing::warn!(%local, error = %Report::new(&error), "a forwarded connection ended in failure");
                        }
                    }
                }
            });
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

async fn connecting(host: Arc<str>, user: Arc<str>, port: NonZero<u16>, key: Arc<PrivateKey>, known: Option<PublicKey>) -> Result<Connection, SshError> {
    let mut preferred = Preferred::default();
    if let Some(algorithm) = known.as_ref().map(PublicKey::algorithm) {
        preferred.key = Cow::Owned(match algorithm {
            russh::keys::Algorithm::Rsa { .. } => preferred.key.iter().filter(|choice| matches!(choice, russh::keys::Algorithm::Rsa { .. })).cloned().collect(),
            algorithm => vec![algorithm],
        });
    }
    let config = client::Config { preferred, ..client::Config::default() };
    let forwards = Arc::<Mutex<BTreeMap<u32, Arc<Route>>>>::default();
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
        AuthResult::Success => Ok(Connection { host, user, port, key, kept, handle: Arc::new(handle), forwards, forwarding: Arc::default(), ended }),
        AuthResult::Failure { remaining_methods: _, partial_success: _ } => Err(SshError::Login { host: host.to_string(), user: user.to_string() }),
    }
}
