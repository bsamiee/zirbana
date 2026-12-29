use core::task::{Context, Poll};
use core::time::Duration;
use core::{cmp::Reverse, future::ready, iter, num::NonZero, pin::Pin};
use std::io;
use std::sync::{Arc, OnceLock, Weak, nonpoison};

use futures::future::join_all;
use russh::client::{self, ChannelOpenHandle, DisconnectReason, Handle, Msg, Session};
use russh::kex::{EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT, EXTENSION_SUPPORT_AS_CLIENT};
use russh::keys::{PublicKey, PublicKeyOrCertificate};
use russh::{Channel, Disconnect, Preferred};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{Mutex, Semaphore};
use tokio::time::{Instant, Timeout, timeout, timeout_at};
use tokio_io_timeout::TimeoutStream;
use tokio_util::either::Either;
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};
use tokio_util::task::TaskTracker;

use crate::authentication::Auth;
use crate::errors::{SshError, transport_loss};
use crate::forwarding::{RemoteForward, Target, forward_incoming};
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
    pub keepalive: Option<(Duration, NonZero<u32>)> = None,
    pub max_sessions: NonZero<usize> = const { NonZero::new(10).unwrap() },
    pub preferred: Preferred = Preferred::DEFAULT,
    pub group: Option<ConnectionGroup> = None,
}

impl ClientConfig {
    #[must_use]
    pub const fn new(host: Arc<str>, port: NonZero<u16>, user: Arc<str>, auth: Auth, host_keys: HostKeyPolicy) -> Self { Self { host, port, user, auth, host_keys, .. } }

    fn target(&self) -> Target { Target::Tcp { host: self.host.clone(), port: self.port.get() } }

    fn deadline(&self) -> Option<Instant> { self.timeout.and_then(|limit| Instant::now().checked_add(limit)) }

    fn unreached(&self, source: io::Error) -> SshError { SshError::Unreached { host: self.host.to_string(), port: self.port, source } }
}

#[derive(Clone, derive_more::Debug)]
#[debug("Client({}@{}:{})", _0.options.user, _0.options.host, _0.options.port)]
pub struct Client(pub(crate) Arc<Connection>);

impl Client {
    pub async fn open(options: ClientConfig) -> Result<Self, SshError> { Self::establish(options, Arc::default(), None).await }

    pub async fn open_stream(options: ClientConfig, stream: impl AsyncRead + AsyncWrite + Send + 'static) -> Result<Self, SshError> {
        let deadline = options.deadline();
        Self::connect(ClientConfig { jump: None, ..options }, stream, None, deadline).await
    }

    pub async fn reconnect(&self) -> Result<Self, SshError> { Self::establish(self.0.options.clone(), self.replacement()?.clone(), None).await }

    pub async fn authenticate(&self, auth: Auth) -> Result<Self, SshError> {
        self.replacement()?;
        Self::open(ClientConfig { auth, ..self.0.options.clone() }).await
    }

    async fn reconnect_jump(&self, deadline: Option<Instant>) -> Result<Self, SshError> {
        let replacement = self.replacement()?;
        let mut cached = within(deadline, replacement.lock()).await.map_err(|elapsed| self.0.options.unreached(elapsed.into()))?;
        match cached.upgrade().map(Self).filter(|client| !client.is_closed()) {
            Some(client) => Ok(client),
            None => Box::pin(Self::establish(self.0.options.clone(), replacement.clone(), deadline)).await.inspect(|client| *cached = Arc::downgrade(&client.0)),
        }
    }

    fn replacement(&self) -> Result<&Arc<Mutex<Weak<Connection>>>, SshError> { self.0.replacement.as_ref().ok_or_else(|| SshError::CallerStream { host: self.host().to_owned() }) }

    async fn establish(mut options: ClientConfig, replacement: Arc<Mutex<Weak<Connection>>>, deadline: Option<Instant>) -> Result<Self, SshError> {
        let deadline = [deadline, options.deadline()].into_iter().flatten().min();
        let stream = match options.jump.take() {
            Some(mut jump) => {
                let open = async |gateway: &Self| within(deadline, gateway.direct(options.target())).await.map_err(|elapsed| options.unreached(elapsed.into()))?;
                let stream = match open(&jump).await {
                    Err(_) if jump.is_closed() => {
                        jump = jump.reconnect_jump(deadline).await?;
                        open(&jump).await
                    }
                    opened => opened,
                }?;
                options.jump = Some(jump);
                Either::Left(stream)
            }
            None => Either::Right(within(deadline, options.target().connect()).await.map_err(io::Error::from).flatten().map_err(|source| options.unreached(source))?),
        };
        Self::connect(options, stream, Some(replacement), deadline).await
    }

    async fn connect(
        mut options: ClientConfig,
        stream: impl AsyncRead + AsyncWrite + Send + 'static,
        replacement: Option<Arc<Mutex<Weak<Connection>>>>,
        deadline: Option<Instant>,
    ) -> Result<Self, SshError> {
        let state = Arc::new(ConnectionState { host: options.host.clone(), ..ConnectionState::default() });
        let initializing = state.ended.clone().drop_guard();
        let handler = Handler { host_keys: options.host_keys.clone(), state: state.clone(), _lifetime: state.ended.clone().drop_guard() };
        let mut config = client::Config::default();
        config.preferred = options.host_keys.preferred(options.preferred.clone());
        let extensions = [EXTENSION_SUPPORT_AS_CLIENT, EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT];
        for extension in extensions.into_iter().filter(|name| !options.preferred.kex.contains(name)) {
            config.preferred.kex.to_mut().push(extension);
        }
        let mut stream = TimeoutStream::new(stream);
        if let Some((interval, unanswered)) = options.keepalive {
            config.keepalive_interval = Some(interval);
            config.keepalive_max = unanswered.get() as usize;
            stream.set_write_timeout(interval.checked_mul(unanswered.get()));
        }
        let mut handle = within(deadline, client::connect_stream(Arc::new(config), CancellableStream::new(stream, state.clone()), handler))
            .await
            .map_err(|elapsed| state.context("negotiate the connection", elapsed.into()))?
            .map_err(|error| match error {
                SshError::Ssh(source) => state.context("negotiate the connection", *source),
                error => error,
            })?;
        let key = state.host_key.get().cloned().ok_or(russh::Error::UnknownKey)?;
        options.auth.login(&mut handle, &options.user, &state, deadline).await?;
        if options.host_keys.accepts_any() {
            options.host_keys.keys.push(key.clone());
        }
        let session_slots = Arc::new(Semaphore::new(options.max_sessions.get().min(Semaphore::MAX_PERMITS)));
        drop(initializing.disarm());
        let opened = Arc::new(Connection { options, key, handle, state, session_slots, session_cleanup: TaskTracker::new(), replacement });
        if let Some(ConnectionGroup(group)) = &opened.options.group {
            let mut members = group.lock();
            members.retain(|earlier| earlier.strong_count() > 0);
            members.push(Arc::downgrade(&opened));
        }
        Ok(Self(opened))
    }

    #[must_use]
    pub fn host(&self) -> &str { &self.0.options.host }

    #[must_use]
    pub fn port(&self) -> NonZero<u16> { self.0.options.port }

    #[must_use]
    pub fn user(&self) -> &str { &self.0.options.user }

    #[must_use]
    pub fn auth(&self) -> &Auth { &self.0.options.auth }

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
        let ending = self.0.state.ended.clone().drop_guard();
        let deadline = self.0.options.deadline();
        let leaving = async {
            self.0.session_slots.close();
            self.0.session_cleanup.close();
            self.0.session_cleanup.wait().await;
            drop(self.0.handle.disconnect(Disconnect::ByApplication, "", "").await);
            self.0.state.ended.cancelled().await;
        };
        _ = within(deadline, leaving).await;
        drop(ending);
        self.0.state.forwards.close();
        _ = within(deadline, self.0.state.forwards.wait()).await;
    }

    pub(crate) fn failure(&self, operation: &'static str, source: russh::Error) -> SshError { self.0.state.context(operation, source) }
}

#[derive(Clone, Debug, Default)]
pub struct ConnectionGroup(Arc<nonpoison::Mutex<Vec<Weak<Connection>>>>);

impl ConnectionGroup {
    pub async fn disconnect(&self) {
        let mut open = self
            .0
            .lock()
            .iter()
            .filter_map(Weak::upgrade)
            .map(|connection| {
                let jump_count = iter::successors(connection.options.jump.as_ref(), |jump| jump.0.options.jump.as_ref()).count();
                (Reverse(jump_count), Client(connection))
            })
            .collect::<Vec<_>>();
        open.sort_unstable_by_key(|(depth, _)| *depth);
        for clients in open.chunk_by(|(left, _), (right, _)| left == right) {
            join_all(clients.iter().map(|(_, client)| client.disconnect())).await;
        }
    }
}

// --- [CONNECTION_STATE]

pub(crate) struct Connection {
    options: ClientConfig,
    key: PublicKey,
    pub(crate) handle: Handle<Handler>,
    pub(crate) state: Arc<ConnectionState>,
    pub(crate) session_slots: Arc<Semaphore>,
    pub(crate) session_cleanup: TaskTracker,
    replacement: Option<Arc<Mutex<Weak<Self>>>>,
}

#[derive(Default)]
pub(crate) struct ConnectionState {
    pub(crate) host: Arc<str>,
    pub(crate) forwards: TaskTracker,
    pub(crate) remote_forwards: Mutex<Vec<RemoteForward>>,
    pub(crate) ended: CancellationToken,
    pub(crate) failure: OnceLock<Arc<SshError>>,
    host_key: OnceLock<PublicKey>,
}

impl ConnectionState {
    pub(crate) fn context(&self, operation: &'static str, source: russh::Error) -> SshError {
        match self.failure.get().filter(|_| transport_loss(&source) || matches!(source, russh::Error::Inconsistent)) {
            Some(cause) => SshError::Disconnected { host: self.host.to_string(), operation, source: cause.clone() },
            None => SshError::Transport { host: self.host.to_string(), operation, source: Box::new(source) },
        }
    }
}

pub(crate) struct Handler {
    host_keys: HostKeyPolicy,
    state: Arc<ConnectionState>,
    _lifetime: tokio_util::sync::DropGuard,
}

impl client::Handler for Handler {
    type Error = SshError;

    fn check_server_key(&mut self, presented: &PublicKeyOrCertificate) -> impl Future<Output = Result<bool, SshError>> + Send {
        ready(self.host_keys.verify(&self.state.host, presented).map(|()| self.state.host_key.set(presented.public_key()).is_ok()))
    }

    fn disconnected(&mut self, reason: DisconnectReason<SshError>) -> impl Future<Output = Result<(), SshError>> + Send {
        self.state.failure.get_or_init(|| {
            Arc::new(match reason {
                DisconnectReason::ReceivedDisconnect(info) => SshError::PeerDisconnect(info),
                DisconnectReason::Error(error) => error,
            })
        });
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
        let connected = Target::Tcp { host: connected_address.into(), port: u16::try_from(connected_port).unwrap_or_default() };
        self.state.forwards.spawn(forward_incoming(self.state.clone(), connected, channel, reply));
        ready(Ok(()))
    }

    fn server_channel_open_forwarded_streamlocal(
        &mut self,
        channel: Channel<Msg>,
        socket_path: &str,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> impl Future<Output = Result<(), SshError>> + Send {
        self.state.forwards.spawn(forward_incoming(self.state.clone(), Target::Unix(socket_path.into()), channel, reply));
        ready(Ok(()))
    }
}

// --- [STREAMS]

pub(crate) struct CancellableStream<S> {
    stream: Pin<Box<S>>,
    ended: Pin<Box<WaitForCancellationFutureOwned>>,
    state: Arc<ConnectionState>,
}

impl<S> CancellableStream<S> {
    pub(crate) fn new(stream: S, state: Arc<ConnectionState>) -> Self { Self { stream: Box::pin(stream), ended: Box::pin(state.ended.clone().cancelled_owned()), state } }

    fn active(&mut self, cx: &mut Context<'_>) -> io::Result<Pin<&mut S>> {
        match self.ended.as_mut().poll(cx) {
            Poll::Ready(()) => Err(io::Error::new(io::ErrorKind::ConnectionAborted, self.state.context("use the connection stream", russh::Error::Disconnect))),
            Poll::Pending => Ok(self.stream.as_mut()),
        }
    }
}

impl<S: AsyncRead> AsyncRead for CancellableStream<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> { self.active(cx)?.poll_read(cx, buffer) }
}

impl<S: AsyncWrite> AsyncWrite for CancellableStream<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &[u8]) -> Poll<io::Result<usize>> { self.active(cx)?.poll_write(cx, buffer) }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { self.active(cx)?.poll_flush(cx) }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { self.active(cx)?.poll_shutdown(cx) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn within<F: Future>(deadline: Option<Instant>, work: F) -> Timeout<F> {
    match deadline {
        Some(end) => timeout_at(end, work),
        None => timeout(Duration::MAX, work),
    }
}
