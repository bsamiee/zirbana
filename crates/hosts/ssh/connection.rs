use core::task::{Context, Poll};
use core::{future::ready, pin::Pin};
use std::sync::{Arc, OnceLock};
use std::{collections::HashMap, io};

use russh::Channel;
use russh::client::{self, ChannelOpenHandle, DisconnectReason, Msg, Session};
use russh::keys::{PublicKey, PublicKeyOrCertificate};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::Mutex;
use tokio_util::sync::{CancellationToken, DropGuard, WaitForCancellationFutureOwned};
use tokio_util::task::TaskTracker;

use crate::errors::SshError;
use crate::forwarding::{RemoteForward, Target, forward_incoming};
use crate::host_keys::{HostKeys, Trust};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct ConnectionState {
    pub(crate) host: Arc<str>,
    trust: Trust,
    pub(crate) host_keys: HostKeys,
    pub(crate) forwards: TaskTracker,
    pub(crate) remote_forwards: Mutex<HashMap<Target, RemoteForward>>,
    pub(crate) ended: CancellationToken,
    cause: OnceLock<Arc<SshError>>,
    host_key: OnceLock<PublicKey>,
}

impl ConnectionState {
    pub(crate) fn new(host: Arc<str>, trust: Trust, host_keys: HostKeys) -> Self { Self { host, trust, host_keys, ..Self::default() } }

    pub(crate) fn host_key(&self) -> Result<PublicKey, SshError> { Ok(self.host_key.get().cloned().ok_or(russh::Error::UnknownKey)?) }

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

pub(crate) struct Handler {
    _lifetime: DropGuard,
    state: Arc<ConnectionState>,
}

impl Handler {
    pub(crate) fn new(state: Arc<ConnectionState>) -> Self { Self { _lifetime: state.ended.clone().drop_guard(), state } }
}

impl client::Handler for Handler {
    type Error = SshError;

    fn check_server_key(&mut self, presented: &PublicKeyOrCertificate) -> impl Future<Output = Result<bool, SshError>> + Send {
        let ConnectionState { host, trust, host_keys, host_key, .. } = self.state.as_ref();
        ready(trust.verify(host_keys, host, presented).map(|()| host_key.set(presented.public_key()).is_ok()))
    }

    fn disconnected(&mut self, reason: DisconnectReason<SshError>) -> impl Future<Output = Result<(), SshError>> + Send {
        self.state.cause.get_or_init(|| {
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

pub(crate) struct CancellableStream<S> {
    stream: Pin<Box<S>>,
    ended: Pin<Box<WaitForCancellationFutureOwned>>,
    state: Arc<ConnectionState>,
}

impl<S> CancellableStream<S> {
    pub(crate) fn new(stream: S, state: Arc<ConnectionState>) -> Self { Self { stream: Box::pin(stream), ended: Box::pin(state.ended.clone().cancelled_owned()), state } }

    fn active(&mut self, cx: &mut Context<'_>) -> io::Result<Pin<&mut S>> {
        match self.ended.as_mut().poll(cx) {
            Poll::Ready(()) => Err(io::Error::new(io::ErrorKind::ConnectionAborted, self.state.disconnection())),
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
