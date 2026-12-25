use core::future::ready;
use core::mem::DropGuard;
use core::num::NonZero;
use core::pin::Pin;
use core::task::{Context, Poll};
use core::time::Duration;
use std::io;
use std::sync::{Arc, OnceLock, Weak};

use russh::client::{self, ChannelOpenHandle, DisconnectReason, Handle, Msg, RekeyServerKey, Session};
use russh::kex::{EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT, EXTENSION_SUPPORT_AS_CLIENT};
use russh::keys::{PublicKey, PublicKeyOrCertificate};
use russh::{Channel, Disconnect, Preferred};
use rustix::net::sockopt;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::time::{Instant, Timeout, timeout};
use tokio_io_timeout::TimeoutStream;
use tokio_util::either::Either;
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

use crate::authentication::Auth;
use crate::commands::Sessions;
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

    fn deadline(&self) -> Option<Instant> { self.timeout.and_then(|limit| Instant::now().checked_add(limit)) }

    fn unreached(&self, source: io::Error) -> SshError { SshError::Unreached { host: self.host.to_string(), port: self.port, source } }
}

#[derive(Clone, derive_more::Debug)]
#[debug("Client({}@{}:{})", _0.options.user, _0.options.host, _0.options.port)]
pub struct Client(pub(crate) Arc<Inner>);

impl Client {
    pub async fn open(options: ClientConfig) -> Result<Self, SshError> { Self::establish(options, Route::default(), None).await }

    pub async fn open_stream(options: ClientConfig, stream: impl AsyncRead + AsyncWrite + Send + 'static) -> Result<Self, SshError> {
        let deadline = options.deadline();
        Self::connect(ClientConfig { jump: None, ..options }, stream, None, deadline).await
    }

    pub async fn reconnect(&self) -> Result<Self, SshError> { Self::establish(self.0.options.clone(), self.route()?.clone(), None).await }

    async fn renewed(&self, deadline: Option<Instant>) -> Result<Self, SshError> {
        let route = self.route()?;
        let mut current = within(deadline, route.0.lock()).await.map_err(|elapsed| self.0.options.unreached(elapsed.into()))?;
        match current.upgrade().map(Self).filter(|client| !client.is_closed()) {
            Some(client) => Ok(client),
            None => Box::pin(Self::establish(self.0.options.clone(), route.clone(), deadline)).await.inspect(|client| *current = Arc::downgrade(&client.0)),
        }
    }

    fn route(&self) -> Result<&Route, SshError> { self.0.route.as_ref().ok_or_else(|| SshError::CallerStream { host: self.host().to_owned() }) }

    async fn establish(mut options: ClientConfig, route: Route, deadline: Option<Instant>) -> Result<Self, SshError> {
        let deadline = [deadline, options.deadline()].into_iter().flatten().min();
        let stream = match options.jump.take() {
            Some(mut jump) => {
                let carried = match jump.carry(&options, deadline).await {
                    Err(_) if jump.is_closed() => {
                        jump = jump.renewed(deadline).await?;
                        jump.carry(&options, deadline).await
                    }
                    carried => carried,
                }?;
                options.jump = Some(jump);
                Either::Left(carried)
            }
            None => {
                let connecting = within(deadline, TcpStream::connect((options.host.as_ref(), options.port.get())));
                let stream = connecting.await.map_err(io::Error::from).flatten().map_err(|source| options.unreached(source))?;
                stream.set_nodelay(true).and_then(|()| Ok(sockopt::set_socket_keepalive(&stream, true)?)).map_err(|source| options.unreached(source))?;
                Either::Right(stream)
            }
        };
        Self::connect(options, stream, Some(route), deadline).await
    }

    async fn carry(&self, options: &ClientConfig, deadline: Option<Instant>) -> Result<impl AsyncRead + AsyncWrite + Send + Unpin + use<>, SshError> {
        let target = Target::Tcp { host: options.host.clone(), port: options.port.get() };
        within(deadline, self.direct(target)).await.map_err(|elapsed| options.unreached(elapsed.into())).flatten()
    }

    async fn connect(mut options: ClientConfig, stream: impl AsyncRead + AsyncWrite + Send + 'static, route: Option<Route>, deadline: Option<Instant>) -> Result<Self, SshError> {
        let transport = CancellationToken::new();
        let initializing = transport.clone().drop_guard();
        let state = Arc::new(SessionState::new(options.host.clone(), options.jump.as_ref().map(|jump| jump.0.state.clone())));
        let remote = Handler { host_keys: options.host_keys.clone(), state: state.clone(), _lifetime: state.ended.clone().drop_guard() };
        let mut config = client::Config::default();
        config.preferred = with_extensions(options.host_keys.preferred(options.preferred.clone()));
        let mut stream = TimeoutStream::new(stream);
        if let Some((interval, unanswered)) = options.keepalive {
            config.keepalive_interval = Some(interval);
            config.keepalive_max = unanswered.get();
            stream.set_write_timeout(u32::try_from(unanswered.get()).ok().and_then(|count| interval.checked_mul(count)));
        }
        let negotiating = client::connect_stream(Arc::new(config), CancellableStream::new(stream, transport.clone()), remote);
        let negotiated = within(deadline, negotiating).await.map_err(|elapsed| SshError::from(russh::Error::from(elapsed))).flatten();
        let mut handle = negotiated.map_err(|error| match error {
            SshError::Ssh(source) => state.context("negotiate the connection", *source),
            error => error,
        })?;
        let key = state.host_key.get().cloned().ok_or_else(|| SshError::HostIdentity { host: options.host.to_string(), source: None })?;
        options.auth.login(&mut handle, &options.user, &state, deadline).await?;
        options.host_keys = options.host_keys.learned(&key);
        let sessions = Sessions::new(options.max_sessions);
        drop(initializing.disarm());
        Ok(Self(Arc::new(Inner { options, key, handle, state, sessions, transport, route })))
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
    pub fn max_sessions(&self) -> Option<NonZero<usize>> { self.0.options.max_sessions }

    #[must_use]
    pub fn is_closed(&self) -> bool { self.0.handle.is_closed() }

    pub async fn ping(&self) -> Result<(), SshError> {
        match self.0.handle.send_global_request("keepalive@openssh.com", &[], true).await {
            Ok(_) | Err(russh::Error::RequestDenied) => Ok(()),
            Err(source) => Err(self.failure("probe the connection", source)),
        }
    }

    pub async fn disconnect(&self) {
        let leaving = async {
            self.0.sessions.closed().await;
            drop(self.0.handle.disconnect(Disconnect::ByApplication, "", "").await);
            self.0.state.ended.cancelled().await;
        };
        if within(self.0.options.deadline(), leaving).await.is_err() {
            self.0.transport.cancel();
            self.0.state.ended.cancelled().await;
        }
    }

    pub(crate) fn failure(&self, operation: &'static str, source: russh::Error) -> SshError { self.0.state.context(operation, source) }

    pub(crate) async fn channel<F>(&self, open: impl FnOnce(Self) -> F) -> Result<Channel<Msg>, russh::Error>
    where F: Future<Output = Result<Channel<Msg>, russh::Error>> + Send + 'static {
        complete_or_release(open(self.clone()), async |opened| {
            if let Ok(channel) = opened {
                drop(channel.close().await);
            }
        })
        .await
    }
}

#[derive(Clone, Default)]
struct Route(Arc<Mutex<Weak<Inner>>>);

pub(crate) struct Inner {
    options: ClientConfig,
    key: PublicKey,
    pub(crate) handle: Handle<Handler>,
    pub(crate) state: Arc<SessionState>,
    pub(crate) sessions: Sessions,
    transport: CancellationToken,
    route: Option<Route>,
}

pub(crate) struct SessionState {
    pub(crate) host: Arc<str>,
    pub(crate) routes: Routes,
    pub(crate) ended: CancellationToken,
    pub(crate) failure: OnceLock<Arc<SshError>>,
    host_key: OnceLock<PublicKey>,
    jump: Option<Arc<Self>>,
}

impl SessionState {
    fn new(host: Arc<str>, jump: Option<Arc<Self>>) -> Self { Self { host, routes: Routes::default(), ended: CancellationToken::new(), failure: OnceLock::new(), host_key: OnceLock::new(), jump } }

    pub(crate) fn cause(&self) -> Option<Arc<SshError>> {
        self.failure.get().cloned().or_else(|| {
            let jump = self.jump.as_ref()?;
            Some(Arc::new(SshError::Disconnected { host: jump.host.to_string(), operation: "carry another connection", source: jump.failure.get()?.clone() }))
        })
    }

    pub(crate) fn context(&self, operation: &'static str, source: russh::Error) -> SshError {
        match self.cause().filter(|_| transport_loss(&source) || matches!(source, russh::Error::Inconsistent)) {
            Some(cause) => SshError::Disconnected { host: self.host.to_string(), operation, source: cause },
            None => SshError::Transport { host: self.host.to_string(), operation, source: Box::new(source) },
        }
    }
}

pub(crate) struct Handler {
    host_keys: HostKeyPolicy,
    state: Arc<SessionState>,
    _lifetime: tokio_util::sync::DropGuard,
}

impl Handler {
    fn verify(&self, presented: &PublicKeyOrCertificate) -> Result<bool, SshError> { self.host_keys.verify(&self.state.host, &self.state.host_key, presented).map(|()| true) }
}

impl client::Handler for Handler {
    type Error = SshError;

    fn check_server_key(&mut self, presented: &PublicKeyOrCertificate) -> impl Future<Output = Result<bool, SshError>> + Send { ready(self.verify(presented)) }

    fn check_server_key_rekey(&mut self, RekeyServerKey { presented, previous, .. }: RekeyServerKey<'_>) -> impl Future<Output = Result<bool, SshError>> + Send {
        ready(if presented == previous { Ok(true) } else { self.verify(presented) })
    }

    fn disconnected(&mut self, reason: DisconnectReason<SshError>) -> impl Future<Output = Result<(), SshError>> + Send {
        let ended = self.state.cause().unwrap_or_else(|| {
            Arc::new(match reason {
                DisconnectReason::ReceivedDisconnect(info) => SshError::PeerDisconnect(info),
                DisconnectReason::Error(error) => error,
            })
        });
        self.state.failure.get_or_init(|| ended);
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

    fn poll_active<T>(&mut self, cx: &mut Context<'_>, ended: io::Result<T>, next: impl FnOnce(Pin<&mut S>, &mut Context<'_>) -> Poll<io::Result<T>>) -> Poll<io::Result<T>> {
        match self.cancelled.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(ended),
            Poll::Pending => next(self.stream.as_mut(), cx),
        }
    }
}

impl<S: AsyncRead> AsyncRead for CancellableStream<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        self.poll_active(cx, Err(io::ErrorKind::ConnectionAborted.into()), |stream, context| stream.poll_read(context, buffer))
    }
}

impl<S: AsyncWrite> AsyncWrite for CancellableStream<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &[u8]) -> Poll<io::Result<usize>> {
        self.poll_active(cx, Err(io::ErrorKind::ConnectionAborted.into()), |stream, context| stream.poll_write(context, buffer))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { self.poll_active(cx, Err(io::ErrorKind::ConnectionAborted.into()), AsyncWrite::poll_flush) }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { self.poll_active(cx, Ok(()), AsyncWrite::poll_shutdown) }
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

pub(crate) fn within<F: Future>(deadline: Option<Instant>, work: F) -> Timeout<F> { timeout(deadline.map_or(Duration::MAX, |limit| limit.duration_since(Instant::now())), work) }
