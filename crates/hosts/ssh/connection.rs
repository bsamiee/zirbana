use core::fmt;
use core::future::ready;
use core::mem::DropGuard;
use core::num::NonZero;
use core::pin::Pin;
use core::task::{Context, Poll};
use core::time::Duration;
use std::borrow::Cow;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use russh::client::{self, AuthResult, ChannelOpenHandle, DisconnectReason, Handle, Msg, Session};
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::AgentClient;
use russh::keys::ssh_key::certificate::CertType;
use russh::keys::{Certificate, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate, decode_secret_key};
use russh::{Channel, Disconnect, Preferred};
use rustix::net::sockopt;
use secrecy::{ExposeSecret, SecretString};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

use crate::errors::{SshError, transport_loss};
use crate::forward::{Routes, Target};

#[derive(Clone)]
pub enum Auth {
    Key(Arc<PrivateKey>),
    Certificate { key: Arc<PrivateKey>, certificate: Arc<Certificate> },
    Agent { socket: Option<PathBuf>, identity: Arc<AgentIdentity> },
}

impl fmt::Debug for Auth {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key(_) => formatter.debug_tuple("Key").finish(),
            Self::Certificate { .. } => formatter.debug_struct("Certificate").finish_non_exhaustive(),
            Self::Agent { socket, .. } => formatter.debug_struct("Agent").field("socket", socket).finish_non_exhaustive(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum HostTrust {
    FirstUse,
    Pinned(PublicKey),
    Authority(PublicKey),
}

#[derive(Clone, Debug)]
pub struct Connect {
    pub host: Arc<str>,
    pub port: NonZero<u16>,
    pub user: Arc<str>,
    pub auth: Auth,
    pub trust: HostTrust,
    pub jump: Option<Connection> = None,
    pub timeout: Option<Duration> = None,
    pub keepalive: Option<(Duration, NonZero<usize>)> = None,
    pub max_sessions: Option<NonZero<usize>> = None,
    pub preferred: Preferred = Preferred::DEFAULT,
}

impl Connect {
    #[must_use]
    pub const fn new(host: Arc<str>, port: NonZero<u16>, user: Arc<str>, auth: Auth, trust: HostTrust) -> Self { Self { host, port, user, auth, trust, .. } }

    async fn opening(self, operation: impl AsyncFnOnce(Self) -> Result<Connection, SshError>) -> Result<Connection, SshError> {
        match self.timeout {
            Some(timeout) => {
                let (host, port) = (self.host.clone(), self.port);
                tokio::time::timeout(timeout, operation(self)).await.map_err(|source| SshError::ConnectionTimeout { host: host.to_string(), port, source })?
            }
            None => operation(self).await,
        }
    }
}

#[derive(Clone)]
pub struct Connection(Arc<Connected>);

struct Connected {
    options: Connect,
    key: PublicKey,
    handle: Handle<Handler>,
    shared: Arc<Shared>,
    sessions: Option<Arc<Semaphore>>,
    external: bool,
}

#[derive(Default)]
struct Shared {
    routes: Routes,
    ended: CancellationToken,
    host_key: OnceLock<PublicKey>,
    failure: OnceLock<Arc<SshError>>,
}

impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Connect { host, port, user, .. } = &self.0.options;
        f.debug_struct("Connection").field("host", host).field("port", port).field("user", user).finish_non_exhaustive()
    }
}

impl Connection {
    pub async fn open(options: Connect) -> Result<Self, SshError> { options.opening(Self::connect_network).await }

    async fn connect_network(options: Connect) -> Result<Self, SshError> {
        match &options.jump {
            Some(jump) => {
                let stream = jump.direct(Target::Tcp { host: options.host.clone(), port: options.port.get() }).await?;
                Self::connect(options, stream, false).await
            }
            None => {
                let opened = async {
                    let stream = TcpStream::connect((options.host.as_ref(), options.port.get())).await?;
                    stream.set_nodelay(true)?;
                    sockopt::set_socket_keepalive(&stream, true)?;
                    Ok::<_, io::Error>(stream)
                };
                let stream = opened.await.map_err(|source| SshError::Unreached { host: options.host.to_string(), port: options.port, source })?;
                Self::connect(options, stream, false).await
            }
        }
    }

    pub async fn open_stream(mut options: Connect, stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static) -> Result<Self, SshError> {
        options.jump = None;
        options.opening(async move |prepared| Self::connect(prepared, stream, true).await).await
    }

    pub async fn reconnect(&self) -> Result<Self, SshError> {
        (!self.0.external).then_some(()).ok_or_else(|| SshError::ExternalTransport { host: self.host().to_owned() })?;
        let mut options = self.0.options.clone();
        options.jump = match options.jump.take() {
            Some(jump) if jump.is_closed() => Some(Box::pin(jump.reconnect()).await?),
            jump => jump,
        };
        Box::pin(Self::open(options)).await
    }

    #[must_use]
    pub fn host(&self) -> &str { &self.0.options.host }

    #[must_use]
    pub fn user(&self) -> &str { &self.0.options.user }

    #[must_use]
    pub fn host_key(&self) -> &PublicKey { &self.0.key }

    #[must_use]
    pub fn is_closed(&self) -> bool { self.ended().is_cancelled() || self.handle().is_closed() }

    pub async fn ping(&self) -> Result<(), SshError> {
        match self.handle().send_global_request("keepalive@openssh.com", &[], true).await {
            Ok(_) | Err(russh::Error::RequestDenied) => Ok(()),
            Err(source) => Err(self.failure("probe the connection", source)),
        }
    }

    pub async fn disconnect(&self) -> Result<(), SshError> {
        self.handle().disconnect(Disconnect::ByApplication, "", "").await.map_err(|source| self.failure("disconnect", source))?;
        self.ended().cancelled().await;
        Ok(())
    }

    pub(crate) fn ended(&self) -> &CancellationToken { &self.0.shared.ended }

    pub(crate) fn routes(&self) -> &Routes { &self.0.shared.routes }

    pub(crate) fn handle(&self) -> &Handle<Handler> { &self.0.handle }

    pub(crate) fn sessions(&self) -> Option<&Arc<Semaphore>> { self.0.sessions.as_ref() }

    pub(crate) fn disconnect_cause(&self) -> Option<Arc<SshError>> { self.0.shared.failure.get().cloned() }

    pub(crate) fn failure(&self, operation: &'static str, source: russh::Error) -> SshError { context(self.host(), operation, &self.0.shared, source) }

    pub(crate) async fn channel<G, F>(&self, guard: G, open: impl FnOnce(Self) -> F) -> Result<(Channel<Msg>, G), russh::Error>
    where
        G: Send + 'static,
        F: Future<Output = Result<Channel<Msg>, russh::Error>> + Send + 'static,
    {
        let opening = open(self.clone());
        settle(async move { opening.await.map(|channel| (channel, guard)) }, async |opened| {
            if let Ok((channel, held)) = opened {
                drop(channel.close().await);
                drop(held);
            }
        })
        .await
    }

    async fn connect(mut options: Connect, stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static, external: bool) -> Result<Self, SshError> {
        let keep = CancellationToken::new();
        let initializing = keep.clone().drop_guard();
        let shared = Arc::new(Shared::default());
        let remote = Handler { host: options.host.clone(), trust: options.trust.clone(), shared: shared.clone(), _lifetime: shared.ended.clone().drop_guard() };
        let mut preferred = options.preferred.clone();
        match &options.trust {
            HostTrust::Pinned(key) => {
                let algorithm = key.algorithm();
                preferred.host_key_certificates = Cow::Borrowed(&[]);
                let same = |choice: &&russh::keys::Algorithm| match (choice, &algorithm) {
                    (russh::keys::Algorithm::Rsa { .. }, russh::keys::Algorithm::Rsa { .. }) => true,
                    (choice, algorithm) => *choice == algorithm,
                };
                preferred.key = Cow::Owned(preferred.key.iter().filter(same).cloned().collect());
            }
            HostTrust::Authority(_) if preferred.host_key_certificates.is_empty() => preferred.host_key_certificates = preferred.key.clone(),
            HostTrust::Authority(_) => (),
            HostTrust::FirstUse => preferred.host_key_certificates = Cow::Borrowed(&[]),
        }
        let mut config = client::Config::default();
        config.preferred = preferred;
        if let Some((interval, retries)) = options.keepalive {
            config.keepalive_interval = Some(interval);
            config.keepalive_max = retries.get();
        }
        let stream = Opening { stream, cancelled: Box::pin(keep.cancelled_owned()) };
        let mut handle = client::connect_stream(Arc::new(config), stream, remote).await.map_err(|error| match error {
            SshError::Ssh(source) => context(&options.host, "negotiate the connection", &shared, *source),
            error => error,
        })?;
        let key = shared.host_key.get().cloned().ok_or_else(|| SshError::Unidentified { host: options.host.to_string() })?;
        match options.auth.login(&mut handle, &options.user, &options.host, &shared).await? {
            AuthResult::Success => (),
            AuthResult::Failure { remaining_methods, partial_success } => {
                if remaining_methods.is_empty() && !partial_success {
                    let cause = match shared.failure.get() {
                        Some(source) => Some(source.clone()),
                        None if handle.is_closed() => {
                            let ended = handle.await;
                            shared.failure.get().cloned().or_else(|| ended.err().map(Arc::new))
                        }
                        None => None,
                    };
                    if let Some(source) = cause.filter(|error| error.is_transport_loss()) {
                        return Err(SshError::Disconnected { host: options.host.to_string(), operation: "authenticate", source });
                    }
                }
                return Err(SshError::Login { host: options.host.to_string(), user: options.user.to_string(), remaining: remaining_methods, partial: partial_success });
            }
        }
        match options.trust {
            HostTrust::FirstUse => options.trust = HostTrust::Pinned(key.clone()),
            HostTrust::Authority(_) | HostTrust::Pinned(_) => (),
        }
        let sessions = options.max_sessions.map(|limit| Arc::new(Semaphore::new(limit.get().min(Semaphore::MAX_PERMITS))));
        drop(initializing.disarm());
        Ok(Self(Arc::new(Connected { options, key, handle, shared, sessions, external })))
    }
}

impl Auth {
    async fn login(&self, handle: &mut Handle<Handler>, user: &str, host: &str, shared: &Shared) -> Result<AuthResult, SshError> {
        let protocol = |source| context(host, "authenticate", shared, source);
        let algorithm = match self {
            Self::Key(key) | Self::Certificate { key, .. } => key.algorithm(),
            Self::Agent { identity, .. } => identity.public_key().algorithm(),
        };
        let hash = if algorithm.is_rsa() { handle.best_supported_rsa_hash().await.map_err(protocol)?.unwrap_or(Some(HashAlg::Sha512)) } else { None };
        match self {
            Self::Key(key) => handle.authenticate_publickey(user, PrivateKeyWithHashAlg::new(key.clone(), hash)).await.map_err(protocol),
            Self::Certificate { key, certificate } => handle.authenticate_openssh_cert(user, PrivateKeyWithHashAlg::new(key.clone(), hash), certificate.as_ref().clone()).await.map_err(protocol),
            Self::Agent { socket, identity } => {
                let failure = |source| SshError::Agent { host: host.to_owned(), user: user.to_owned(), source: Box::new(source) };
                let mut agent = match socket {
                    Some(path) => AgentClient::connect_uds(path).await,
                    None => AgentClient::connect_env().await,
                }
                .map_err(|source| failure(source.into()))?;
                if let Some(binding) = handle.agent_session_binding() {
                    match agent.bind_session(binding, false).await {
                        Ok(()) | Err(russh::keys::Error::AgentFailure) => (),
                        Err(source) => return Err(failure(source.into())),
                    }
                }
                let signed = match identity.as_ref() {
                    AgentIdentity::PublicKey { key, .. } => handle.authenticate_publickey_with(user, key.clone(), hash, &mut agent).await,
                    AgentIdentity::Certificate { certificate, .. } => handle.authenticate_certificate_with(user, certificate.clone(), hash, &mut agent).await,
                };
                signed.map_err(|source| match source {
                    russh::AgentAuthError::Send(_) => protocol(russh::Error::SendError),
                    source @ russh::AgentAuthError::Key(_) => failure(source),
                })
            }
        }
    }
}

pub(crate) struct Handler {
    host: Arc<str>,
    trust: HostTrust,
    shared: Arc<Shared>,
    _lifetime: tokio_util::sync::DropGuard,
}

impl Handler {
    fn verify(&self, presented: &PublicKeyOrCertificate) -> Result<bool, SshError> {
        let accepted = match (&self.trust, presented) {
            (HostTrust::Authority(ca), PublicKeyOrCertificate::Certificate(cert)) => {
                let valid = cert.cert_type() == CertType::Host
                    && cert.critical_options().is_empty()
                    && (cert.valid_principals().is_empty() || cert.valid_principals().iter().any(|principal| principal.eq_ignore_ascii_case(self.host.as_ref())));
                valid.then_some(()).ok_or_else(|| SshError::CertificateIdentity { host: self.host.to_string() })?;
                cert.validate([&ca.fingerprint(HashAlg::Sha256)]).map_err(|source| SshError::HostCertificate { host: self.host.to_string(), source: Box::new(source) })?;
                cert.public_key()
            }
            (HostTrust::Pinned(_) | HostTrust::FirstUse, PublicKeyOrCertificate::PublicKey { key, .. }) => key.key_data(),
            (HostTrust::Authority(_), PublicKeyOrCertificate::PublicKey { .. }) | (HostTrust::Pinned(_) | HostTrust::FirstUse, PublicKeyOrCertificate::Certificate(_)) => {
                return Err(SshError::CertificateIdentity { host: self.host.to_string() });
            }
        };
        let pinned = match &self.trust {
            HostTrust::Pinned(key) => Some(key),
            HostTrust::FirstUse => self.shared.host_key.get(),
            HostTrust::Authority(_) => None,
        };
        match pinned {
            Some(kept) if accepted != kept.key_data() =>
                Err(SshError::HostKey { host: self.host.to_string(), kept: Box::new(kept.fingerprint(HashAlg::Sha256)), presented: Box::new(accepted.fingerprint(HashAlg::Sha256)) }),
            Some(_) | None => {
                self.shared.host_key.get_or_init(|| PublicKey::new(accepted.clone(), ""));
                Ok(true)
            }
        }
    }
}

impl client::Handler for Handler {
    type Error = SshError;

    fn check_server_key(&mut self, presented: &PublicKeyOrCertificate) -> impl Future<Output = Result<bool, SshError>> + Send { ready(self.verify(presented)) }

    fn disconnected(&mut self, reason: DisconnectReason<SshError>) -> impl Future<Output = Result<(), SshError>> + Send {
        let failure = match reason {
            DisconnectReason::ReceivedDisconnect(info) => SshError::PeerDisconnect(info),
            DisconnectReason::Error(error) => error,
        };
        self.shared.failure.get_or_init(|| Arc::new(failure));
        ready(Ok(()))
    }

    fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<Msg>,
        connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> impl Future<Output = Result<(), SshError>> + Send {
        self.shared.routes.incoming(connected_address, connected_port, channel, reply);
        ready(Ok(()))
    }
}

pub fn private_key(key: &SecretString, passphrase: Option<&SecretString>) -> Result<PrivateKey, SshError> {
    decode_secret_key(key.expose_secret(), passphrase.map(ExposeSecret::expose_secret)).map_err(|source| SshError::PrivateKey { source: Box::new(source) })
}

pub(crate) async fn settle<T, F>(operation: impl Future<Output = T> + Send + 'static, abandoned: impl FnOnce(T) -> F + Send + 'static) -> T
where
    T: Send + 'static,
    F: Future<Output = ()> + Send + 'static,
{
    let runtime = tokio::runtime::Handle::current();
    let mut pending = DropGuard::new(Box::pin(operation), move |operation| {
        runtime.spawn(async move { abandoned(operation.await).await });
    });
    let result = pending.as_mut().await;
    drop(DropGuard::dismiss(pending));
    result
}

fn context(host: &str, operation: &'static str, shared: &Shared, source: russh::Error) -> SshError {
    match shared.failure.get().filter(|_| transport_loss(&source) || matches!(source, russh::Error::Inconsistent)) {
        Some(source) => SshError::Disconnected { host: host.to_owned(), operation, source: source.clone() },
        None => SshError::Transport { host: host.to_owned(), operation, source: Box::new(source) },
    }
}

struct Opening<S> {
    stream: S,
    cancelled: Pin<Box<WaitForCancellationFutureOwned>>,
}

impl<S: Unpin> Opening<S> {
    fn poll_active<T>(&mut self, cx: &mut Context<'_>, next: impl FnOnce(Pin<&mut S>, &mut Context<'_>) -> Poll<io::Result<T>>) -> Poll<io::Result<T>> {
        match self.cancelled.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into())),
            Poll::Pending => next(Pin::new(&mut self.stream), cx),
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Opening<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        self.poll_active(cx, |stream, context| stream.poll_read(context, buffer))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Opening<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &[u8]) -> Poll<io::Result<usize>> {
        self.poll_active(cx, |stream, context| stream.poll_write(context, buffer))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { self.poll_active(cx, AsyncWrite::poll_flush) }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { self.poll_active(cx, AsyncWrite::poll_shutdown) }
}
