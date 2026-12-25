use core::future::ready;
use core::mem::DropGuard;
use core::num::NonZero;
use core::pin::Pin;
use core::task::{Context, Poll};
use core::time::Duration;
use std::io;
use std::sync::{Arc, OnceLock};

use russh::client::{self, AuthResult, ChannelOpenHandle, DisconnectReason, Handle, Msg, Session};
use russh::kex::{EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT, EXTENSION_SUPPORT_AS_CLIENT};
use russh::keys::{PublicKey, PublicKeyOrCertificate};
use russh::{Channel, Disconnect, Preferred};
use rustix::net::sockopt;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;
use tokio_io_timeout::TimeoutStream;
use tokio_util::either::Either;
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

use crate::authentication::Auth;
use crate::errors::{SshError, transport_loss};
use crate::forwarding::{Routes, Target};
use crate::host_keys::HostKeyPolicy;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ClientConfig {
    pub host: Arc<str>,
    pub port: NonZero<u16>,
    pub user: Arc<str>,
    pub auth: Auth,
    pub host_keys: HostKeyPolicy,
    pub jump: Option<Client> = None,
    pub timeout: Option<Duration> = None,
    pub keepalive: Option<(Duration, NonZero<usize>)> = None,
    pub max_sessions: Option<NonZero<usize>> = NonZero::new(10),
    pub preferred: Preferred = Preferred::DEFAULT,
}

impl ClientConfig {
    #[must_use]
    pub const fn new(host: Arc<str>, port: NonZero<u16>, user: Arc<str>, auth: Auth, host_keys: HostKeyPolicy) -> Self { Self { host, port, user, auth, host_keys, .. } }
}

#[derive(Clone, derive_more::Debug)]
#[debug("Client({}@{}:{})", _0.options.user, _0.options.host, _0.options.port)]
pub struct Client(pub(crate) Arc<Inner>, #[expect(dead_code, reason = "A reserved session keeps its place until the last handle to it goes")] Option<Arc<OwnedSemaphorePermit>>);

impl Client {
    pub async fn open(options: ClientConfig) -> Result<Self, SshError> { Self::establish(options, None::<TcpStream>).await }

    pub async fn open_stream(options: ClientConfig, stream: impl AsyncRead + AsyncWrite + Send + 'static) -> Result<Self, SshError> {
        Self::establish(ClientConfig { jump: None, ..options }, Some(stream)).await
    }

    pub async fn reconnect(&self) -> Result<Self, SshError> {
        (!self.0.caller_stream).then_some(()).ok_or_else(|| SshError::CallerStream { host: self.host().to_owned() })?;
        Self::open(self.0.options.clone()).await
    }

    pub async fn reserve_session(&self) -> Result<Self, SshError> {
        match self.0.reservable.clone().map(Semaphore::try_acquire_owned) {
            None => Ok(self.clone()),
            Some(Ok(place)) => Ok(Self(self.0.clone(), Some(Arc::new(place)))),
            Some(Err(_)) => self.reconnect().await,
        }
    }

    async fn establish(mut options: ClientConfig, caller: Option<impl AsyncRead + AsyncWrite + Send + 'static>) -> Result<Self, SshError> {
        let (host, port, limit) = (options.host.clone(), options.port, options.timeout.unwrap_or(Duration::MAX));
        let unreached = |source| SshError::Unreached { host: host.to_string(), port, source };
        let connecting = async {
            if let Some(jump) = options.jump.take_if(|jump| jump.is_closed()) {
                options.jump = Some(Box::pin(jump.reconnect()).await?);
            }
            let caller_stream = caller.is_some();
            let stream = match (caller, &options.jump) {
                (Some(stream), _) => Either::Left(stream),
                (None, Some(jump)) => Either::Right(Either::Left(jump.direct(Target::Tcp { host: options.host.clone(), port: port.get() }).await?)),
                (None, None) => {
                    let stream = TcpStream::connect((options.host.as_ref(), port.get())).await.map_err(unreached)?;
                    stream.set_nodelay(true).and_then(|()| Ok(sockopt::set_socket_keepalive(&stream, true)?)).map_err(unreached)?;
                    Either::Right(Either::Right(stream))
                }
            };
            Self::connect(options, stream, caller_stream).await
        };
        timeout(limit, connecting).await.map_err(|elapsed| unreached(elapsed.into()))?
    }

    #[must_use]
    pub fn host(&self) -> &str { &self.0.options.host }

    #[must_use]
    pub fn port(&self) -> NonZero<u16> { self.0.options.port }

    #[must_use]
    pub fn user(&self) -> &str { &self.0.options.user }

    #[must_use]
    pub fn host_key(&self) -> &PublicKey { &self.0.key }

    #[must_use]
    pub fn is_closed(&self) -> bool { self.0.state.ended.is_cancelled() || self.0.handle.is_closed() }

    pub async fn ping(&self) -> Result<(), SshError> {
        match self.0.handle.send_global_request("keepalive@openssh.com", &[], true).await {
            Ok(_) | Err(russh::Error::RequestDenied) => Ok(()),
            Err(source) => Err(self.failure("probe the connection", source)),
        }
    }

    pub async fn disconnect(&self) {
        let leaving = async {
            drop(self.0.handle.disconnect(Disconnect::ByApplication, "", "").await);
            self.0.state.ended.cancelled().await;
        };
        if timeout(self.0.options.timeout.unwrap_or(Duration::MAX), leaving).await.is_err() {
            self.0.transport.cancel();
            self.0.state.ended.cancelled().await;
        }
    }

    pub(crate) fn failure(&self, operation: &'static str, source: russh::Error) -> SshError { self.0.state.context(operation, source) }

    pub(crate) async fn channel<F>(&self, permit: Option<OwnedSemaphorePermit>, open: impl FnOnce(Self) -> F) -> Result<(Channel<Msg>, Option<OwnedSemaphorePermit>), russh::Error>
    where F: Future<Output = Result<Channel<Msg>, russh::Error>> + Send + 'static {
        let (opening, connection) = (open(self.clone()), self.clone());
        complete_or_release(async move { opening.await.map(|channel| (channel, permit)) }, async move |opened| {
            if let Ok((channel, held)) = opened {
                drop(channel.close().await);
                connection.settle(held).await;
            }
        })
        .await
    }

    pub(crate) async fn settle(&self, permit: Option<OwnedSemaphorePermit>) {
        if permit.is_some() {
            drop(self.ping().await);
        }
    }

    async fn connect(mut options: ClientConfig, stream: impl AsyncRead + AsyncWrite + Send + 'static, caller_stream: bool) -> Result<Self, SshError> {
        let transport = CancellationToken::new();
        let initializing = transport.clone().drop_guard();
        let state = Arc::new(SessionState::new(options.host.clone()));
        let remote = Handler { host_keys: options.host_keys.clone(), state: state.clone(), _lifetime: state.ended.clone().drop_guard() };
        let mut config = client::Config::default();
        config.preferred = with_extensions(options.host_keys.preferred(options.preferred.clone()));
        let mut stream = TimeoutStream::new(stream);
        if let Some((interval, retries)) = options.keepalive {
            config.keepalive_interval = Some(interval);
            config.keepalive_max = retries.get();
            stream.set_write_timeout(Some(interval.saturating_mul(u32::try_from(retries.get()).unwrap_or(u32::MAX))));
        }
        let stream = CancellableStream::new(stream, transport.clone());
        let mut handle = client::connect_stream(Arc::new(config), stream, remote).await.map_err(|error| match error {
            SshError::Ssh(source) => state.context("negotiate the connection", *source),
            error => error,
        })?;
        let key = state.host_key.get().cloned().ok_or_else(|| SshError::HostIdentity { host: options.host.to_string(), source: None })?;
        match options.auth.login(&mut handle, &options.user, &state).await? {
            AuthResult::Success => (),
            AuthResult::Failure { remaining_methods, partial_success } => {
                if remaining_methods.is_empty() && !partial_success && handle.is_closed() {
                    let ended = handle.await;
                    let cause = state.failure.get().cloned().or_else(|| ended.err().map(Arc::new));
                    if let Some(source) = cause.filter(|error| error.is_transport_loss()) {
                        return Err(SshError::Disconnected { host: options.host.to_string(), operation: "authenticate", source });
                    }
                }
                return Err(SshError::Login { host: options.host.to_string(), user: options.user.to_string(), remaining: remaining_methods, partial: partial_success });
            }
        }
        options.host_keys = options.host_keys.learned(&key);
        let limit = options.max_sessions.map(|limit| limit.get().min(Semaphore::MAX_PERMITS));
        let (sessions, reservable) = (limit.map(|all| Arc::new(Semaphore::new(all))), limit.map(|all| Arc::new(Semaphore::new(all - 1))));
        drop(initializing.disarm());
        Ok(Self(Arc::new(Inner { options, key, handle, state, sessions, reservable, transport, caller_stream }), None))
    }
}

pub(crate) struct Inner {
    options: ClientConfig,
    key: PublicKey,
    pub(crate) handle: Handle<Handler>,
    pub(crate) state: Arc<SessionState>,
    pub(crate) sessions: Option<Arc<Semaphore>>,
    reservable: Option<Arc<Semaphore>>,
    transport: CancellationToken,
    caller_stream: bool,
}

pub(crate) struct SessionState {
    pub(crate) host: Arc<str>,
    pub(crate) routes: Routes,
    pub(crate) ended: CancellationToken,
    pub(crate) failure: OnceLock<Arc<SshError>>,
    host_key: OnceLock<PublicKey>,
}

impl SessionState {
    fn new(host: Arc<str>) -> Self { Self { host, routes: Routes::default(), ended: CancellationToken::new(), failure: OnceLock::new(), host_key: OnceLock::new() } }

    pub(crate) fn context(&self, operation: &'static str, source: russh::Error) -> SshError {
        match self.failure.get().filter(|_| transport_loss(&source) || matches!(source, russh::Error::Inconsistent)) {
            Some(cause) => SshError::Disconnected { host: self.host.to_string(), operation, source: cause.clone() },
            None => SshError::Transport { host: self.host.to_string(), operation, source: Box::new(source) },
        }
    }
}

pub(crate) struct Handler {
    host_keys: HostKeyPolicy,
    state: Arc<SessionState>,
    _lifetime: tokio_util::sync::DropGuard,
}

impl client::Handler for Handler {
    type Error = SshError;

    fn check_server_key(&mut self, presented: &PublicKeyOrCertificate) -> impl Future<Output = Result<bool, SshError>> + Send {
        ready(self.host_keys.verify(&self.state.host, &self.state.host_key, presented).map(|()| true))
    }

    fn disconnected(&mut self, reason: DisconnectReason<SshError>) -> impl Future<Output = Result<(), SshError>> + Send {
        let failure = match reason {
            DisconnectReason::ReceivedDisconnect(info) => SshError::PeerDisconnect(info),
            DisconnectReason::Error(error) => error,
        };
        self.state.failure.get_or_init(|| Arc::new(failure));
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
        tokio::spawn(self.state.routes.clone().incoming(connected_address.to_owned(), connected_port, channel, reply));
        ready(Ok(()))
    }
}

pub(crate) struct CancellableStream<S> {
    stream: Pin<Box<S>>,
    cancelled: Pin<Box<WaitForCancellationFutureOwned>>,
}

impl<S> CancellableStream<S> {
    pub(crate) fn new(stream: S, ended: CancellationToken) -> Self { Self { stream: Box::pin(stream), cancelled: Box::pin(ended.cancelled_owned()) } }

    fn poll_active<T>(&mut self, cx: &mut Context<'_>, next: impl FnOnce(Pin<&mut S>, &mut Context<'_>) -> Poll<io::Result<T>>) -> Poll<io::Result<T>> {
        match self.cancelled.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into())),
            Poll::Pending => next(self.stream.as_mut(), cx),
        }
    }
}

impl<S: AsyncRead> AsyncRead for CancellableStream<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> { self.poll_active(cx, |stream, context| stream.poll_read(context, buffer)) }
}

impl<S: AsyncWrite> AsyncWrite for CancellableStream<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &[u8]) -> Poll<io::Result<usize>> { self.poll_active(cx, |stream, context| stream.poll_write(context, buffer)) }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { self.poll_active(cx, AsyncWrite::poll_flush) }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { self.poll_active(cx, AsyncWrite::poll_shutdown) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn with_extensions(preferred: Preferred) -> Preferred {
    let extensions = [EXTENSION_SUPPORT_AS_CLIENT, EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT].into_iter().filter(|name| !preferred.kex.contains(name));
    Preferred { kex: preferred.kex.iter().copied().chain(extensions).collect(), ..preferred }
}

pub(crate) async fn complete_or_release<T, F>(operation: impl Future<Output = T> + Send + 'static, abandoned: impl FnOnce(T) -> F + Send + 'static) -> T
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
