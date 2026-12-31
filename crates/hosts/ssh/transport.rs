use core::future::{Ready, ready};
use core::pin::Pin;
use core::task::{Context, Poll};
use std::collections::HashMap;
use std::io;
use std::sync::{Arc, OnceLock};

use itertools::Itertools;
use russh::Channel;
use russh::client::{self, ChannelOpenHandle, DisconnectReason, Msg, Session};
use russh::keys::{PublicKey, PublicKeyOrCertificate};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::{CancellationToken, DropGuard, WaitForCancellationFutureOwned};
use tokio_util::task::TaskTracker;

use crate::client::ClientConfig;
use crate::endpoint::Endpoint;
use crate::errors::SshError;
use crate::host_keys::HostKeys;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Transport {
    pub(crate) host: Arc<str>,
    pub(crate) ended: CancellationToken,
    pub(crate) tasks: TaskTracker,
    pub(crate) remote_listeners: Mutex<HashMap<Endpoint, RemoteListener>>,
    trust: HostKeys,
    host_key: OnceLock<PublicKey>,
    cause: OnceLock<Arc<SshError>>,
}

impl Transport {
    pub(crate) fn new(ClientConfig { host, trust, .. }: &ClientConfig) -> Self {
        let (ended, tasks, remote_listeners) = (CancellationToken::new(), TaskTracker::new(), Mutex::default());
        Self { host: host.clone(), ended, tasks, remote_listeners, trust: trust.clone(), host_key: OnceLock::new(), cause: OnceLock::new() }
    }

    pub(crate) fn host_key(&self) -> Result<PublicKey, SshError> { Ok(self.host_key.get().cloned().ok_or(russh::Error::UnknownKey)?) }

    // --- [FAILURES]

    pub(crate) fn handshake_failure(&self, error: SshError) -> SshError {
        match (error, self.cause.get()) {
            (SshError::Ssh(_), Some(_)) => self.disconnection(),
            (SshError::Ssh(source), None) => SshError::Handshake { host: self.host.to_string(), source },
            (refusal, _) => refusal,
        }
    }

    pub(crate) fn disconnection(&self) -> SshError {
        let cause = self.cause.get_or_init(|| Arc::new(russh::Error::Disconnect.into()));
        SshError::Disconnected { host: self.host.to_string(), source: Arc::clone(cause) }
    }

    pub(crate) async fn disconnected(&self) -> SshError {
        self.ended.cancelled().await;
        self.disconnection()
    }

    pub(crate) async fn check<T>(&self, answer: Result<T, russh::Error>) -> Result<T, SshError> {
        match answer {
            Ok(answer) => Ok(answer),
            Err(_) => Err(self.disconnected().await),
        }
    }
}

pub(crate) struct RemoteListener {
    pub(crate) connections: mpsc::UnboundedSender<IncomingConnection>,
    pub(crate) closing: CancellationToken,
    pub(crate) released: DropGuard,
}

pub(crate) struct IncomingConnection {
    pub(crate) channel: Channel<Msg>,
    pub(crate) reply: ChannelOpenHandle,
}

pub(crate) struct Handler {
    _lifetime: DropGuard,
    transport: Arc<Transport>,
}

impl Handler {
    pub(crate) fn new(transport: Arc<Transport>) -> Self { Self { _lifetime: transport.ended.clone().drop_guard(), transport } }

    fn deliver(&self, connected: Endpoint, channel: Channel<Msg>, reply: ChannelOpenHandle) -> Ready<Result<(), SshError>> {
        let transport = Arc::clone(&self.transport);
        self.transport.tasks.spawn(async move {
            let listeners = transport.remote_listeners.lock().await;
            let on_port = |port| listeners.iter().filter(move |(address, _)| address.port() == Some(port)).map(|(_, listener)| listener).exactly_one().ok();
            if let Some(listener) = listeners.get(&connected).or_else(|| connected.port().and_then(on_port)) {
                drop(listener.connections.send(IncomingConnection { channel, reply }));
            }
        });
        ready(Ok(()))
    }
}

impl client::Handler for Handler {
    type Error = SshError;

    fn check_server_key(&mut self, presented: &PublicKeyOrCertificate) -> impl Future<Output = Result<bool, SshError>> + Send {
        let Transport { host, trust, host_key, .. } = &*self.transport;
        ready(trust.verify(host, presented).map(|()| host_key.set(presented.public_key()).is_ok()))
    }

    fn disconnected(&mut self, reason: DisconnectReason<SshError>) -> impl Future<Output = Result<(), SshError>> + Send {
        self.transport.cause.get_or_init(|| {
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
        self.deliver(Endpoint::Tcp { host: connected_address.into(), port: u16::try_from(connected_port).unwrap_or_default() }, channel, reply)
    }

    fn server_channel_open_forwarded_streamlocal(
        &mut self,
        channel: Channel<Msg>,
        socket_path: &str,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> impl Future<Output = Result<(), SshError>> + Send {
        self.deliver(Endpoint::Unix(socket_path.into()), channel, reply)
    }
}

pub(crate) struct CancellableStream<S> {
    stream: Pin<Box<S>>,
    ended: Pin<Box<WaitForCancellationFutureOwned>>,
    transport: Arc<Transport>,
}

impl<S> CancellableStream<S> {
    pub(crate) fn new(stream: S, transport: Arc<Transport>) -> Self { Self { stream: Box::pin(stream), ended: Box::pin(transport.ended.clone().cancelled_owned()), transport } }

    fn active(&mut self, cx: &mut Context<'_>) -> io::Result<Pin<&mut S>> {
        match self.ended.as_mut().poll(cx) {
            Poll::Ready(()) => Err(io::Error::new(io::ErrorKind::ConnectionAborted, self.transport.disconnection())),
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

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { self.active(cx).map_or(Poll::Ready(Ok(())), |stream| stream.poll_shutdown(cx)) }
}
