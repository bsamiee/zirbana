use core::future::ready;
use core::mem::DropGuard;
use core::net::{Ipv4Addr, SocketAddr};
use core::pin::{Pin, pin};
use core::time::Duration;
use std::io;

use futures::{Stream, StreamExt, stream};
use russh::client::{Config, Msg};
use russh::{Channel, ChannelMsg, ChannelOpenFailure};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, copy_buf, duplex, split};
use tokio::net::{TcpListener, TcpStream};
use tokio::{runtime::Handle, sync::mpsc, task::JoinHandle, time::sleep};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::connection::Connection;
use crate::endpoint::{Endpoint, configure, scoped_host};
use crate::errors::SshError;
use crate::transport::{CancellableStream, IncomingConnection, RemoteListener};

// --- [TYPES] ---------------------------------------------------------------------------

#[must_use]
#[derive(derive_more::Debug)]
#[debug("Forward({address})")]
pub struct Forward<Address> {
    address: Address,
    serving: tokio_util::sync::DropGuard,
    released: JoinHandle<Result<(), SshError>>,
}

impl<Address> Forward<Address> {
    #[must_use]
    pub const fn address(&self) -> &Address { &self.address }

    pub async fn ended(&self) { self.serving.token().cancelled().await }

    pub async fn close(self) -> Result<(), SshError> {
        drop(self.serving);
        self.released.await.map_err(io::Error::from)?
    }
}

#[must_use]
#[derive(derive_more::Debug)]
#[debug("Listener({address})")]
pub struct Listener {
    address: Endpoint,
    connection: Connection,
    connections: mpsc::UnboundedReceiver<IncomingConnection>,
    listening: tokio_util::sync::DropGuard,
    released: JoinHandle<Result<(), SshError>>,
}

impl Listener {
    #[must_use]
    pub const fn address(&self) -> &Endpoint { &self.address }

    pub async fn accept(&mut self) -> Option<impl AsyncRead + AsyncWrite + Send + Unpin + use<>> {
        let IncomingConnection { channel, reply } = self.connections.recv().await?;
        reply.accept().await;
        Some(self.connection.stream(channel))
    }

    pub fn forward(self, target: Endpoint) -> Forward<Endpoint> {
        let Self { address, connection, mut connections, listening, released } = self;
        let ended = listening.token().clone();
        let relaying = connection.0.transport.tasks.spawn(async move {
            let connections = stream::poll_fn(move |cx| connections.poll_recv(cx));
            serve(connections, &ended, |connection| deliver(connection, target.clone(), ended.clone())).await;
            released.await.map_err(io::Error::from)?
        });
        Forward { address, serving: listening, released: relaying }
    }

    pub async fn close(self) -> Result<(), SshError> {
        drop(self.listening);
        self.released.await.map_err(io::Error::from)?
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DIRECT_CHANNELS]

impl Connection {
    pub async fn direct(&self, target: Endpoint) -> Result<impl AsyncRead + AsyncWrite + Send + Unpin + use<>, SshError> {
        let channel = self.open_channel(target, (Ipv4Addr::LOCALHOST, 0).into()).await?;
        Ok(self.stream(DropGuard::dismiss(channel)))
    }

    async fn open_channel(&self, target: Endpoint, peer: SocketAddr) -> Result<DropGuard<Channel<Msg>, impl FnOnce(Channel<Msg>) + use<>>, SshError> {
        let connection = self.clone();
        let opening = self.0.transport.tasks.spawn(async move {
            let (handle, transport) = (&connection.0.handle, &connection.0.transport);
            let opened = match &target {
                Endpoint::Tcp { host, port } => handle.channel_open_direct_tcpip(host.as_ref(), u32::from(*port), scoped_host(peer), u32::from(peer.port())).await,
                Endpoint::Unix(path) => handle.channel_open_direct_streamlocal(path.display().to_string()).await,
            };
            let channel = match opened {
                Err(russh::Error::ChannelOpenFailure(reason)) => Err(SshError::ChannelOpen { host: transport.host.to_string(), address: target, reason }),
                opened => transport.check(opened).await,
            }?;
            let (tasks, runtime) = (transport.tasks.clone(), Handle::current());
            Ok::<_, SshError>(DropGuard::new(channel, move |abandoned: Channel<Msg>| drop(tasks.spawn_on(async move { abandoned.close().await }, &runtime))))
        });
        opening.await.map_err(io::Error::from)?
    }

    fn stream(&self, channel: Channel<Msg>) -> impl AsyncRead + AsyncWrite + Send + Unpin + use<> {
        let (stream, socket) = duplex(Config::default().maximum_packet_size as usize);
        let (connection, read_closed) = (self.clone(), CancellationToken::new());
        let dropped = read_closed.clone().drop_guard();
        self.0.transport.tasks.spawn(async move { relay(channel, socket, &connection.0.transport.ended, read_closed).await });
        CancellableStream::new(Pin::new(DropGuard::new(stream, move |_| drop(dropped))), self.0.transport.clone())
    }
}

// --- [LOCAL_FORWARDING]

impl Connection {
    pub async fn forward_local(&self, address: SocketAddr, target: Endpoint) -> Result<Forward<SocketAddr>, SshError> {
        let transport = &self.0.transport;
        (!transport.ended.is_cancelled()).ok_or_else(|| transport.disconnection())?;
        let listening = |source| SshError::Listen { host: self.host().to_owned(), address, source };
        let listener = TcpListener::bind(address).await.map_err(listening)?;
        let bound = listener.local_addr().map_err(listening)?;
        let (connection, ended) = (self.clone(), transport.ended.child_token());
        let serving = ended.clone().drop_guard();
        let released = transport.tasks.spawn(async move {
            serve(accepted(listener), &ended, |accepted| connection.clone().carry(accepted, target.clone(), ended.clone())).await;
            Ok(())
        });
        Ok(Forward { address: bound, serving, released })
    }

    async fn carry(self, (socket, peer): (TcpStream, SocketAddr), target: Endpoint, ended: CancellationToken) {
        match ended.run_until_cancelled(self.open_channel(target, peer)).await {
            Some(Ok(channel)) => relay(DropGuard::dismiss(channel), configure(socket), &ended, CancellationToken::new()).await,
            Some(Err(error)) => tracing::warn!(%error, "could not carry a connection of a local SSH forward"),
            None => (),
        }
    }
}

fn accepted(listener: TcpListener) -> impl Stream<Item = (TcpStream, SocketAddr)> {
    const PAUSE: Duration = Duration::from_secs(1);
    stream::unfold(listener, async |listener| {
        loop {
            match listener.accept().await {
                Ok(accepted) => break Some((accepted, listener)),
                Err(error) if matches!(error.kind(), io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset) =>
                    tracing::debug!(%error, "ignored an aborted connection of a local SSH forward"),
                Err(error) => {
                    tracing::warn!(%error, "could not accept a connection of a local SSH forward");
                    sleep(PAUSE).await;
                }
            }
        }
    })
}

// --- [REMOTE_FORWARDING]

impl Connection {
    pub async fn listen(&self, address: Endpoint) -> Result<Listener, SshError> { self.0.transport.tasks.spawn(self.clone().request_listener(address)).await.map_err(io::Error::from)? }

    async fn request_listener(self, address: Endpoint) -> Result<Listener, SshError> {
        let (handle, transport) = (&self.0.handle, &self.0.transport);
        let refusal = || SshError::Forward { host: transport.host.to_string(), address: address.clone() };
        let mut listeners = loop {
            let listeners = transport.remote_listeners.lock().await;
            match listeners.get(&address) {
                None => break listeners,
                Some(former) if former.closing.is_cancelled() => {
                    let released = former.released.clone();
                    drop(listeners);
                    released.cancelled().await;
                }
                Some(_) => return Err(refusal()),
            }
        };
        let answer = match &address {
            Endpoint::Tcp { host, port } => {
                let answer = handle.tcpip_forward(host.as_ref(), u32::from(*port)).await;
                answer.map(|chosen| Endpoint::Tcp { host: host.clone(), port: u16::try_from(chosen).unwrap_or_default().max(*port) })
            }
            Endpoint::Unix(path) => handle.streamlocal_forward(path.display().to_string()).await.map(|()| address.clone()),
        };
        let bound = match answer {
            Ok(Endpoint::Tcp { port: 0, .. }) | Err(russh::Error::RequestDenied) => Err(refusal()),
            answer => transport.check(answer).await,
        }?;
        let (sender, connections) = mpsc::unbounded_channel();
        let (closing, released) = (transport.ended.child_token(), CancellationToken::new());
        let releasing = self.clone().release_listener(bound.clone(), closing.clone(), released.clone().drop_guard());
        listeners.insert(bound.clone(), RemoteListener { connections: sender, closing: closing.clone(), released });
        let released = transport.tasks.spawn(releasing);
        drop(listeners);
        Ok(Listener { address: bound, connection: self.clone(), connections, listening: closing.drop_guard(), released })
    }

    async fn release_listener(self, address: Endpoint, closing: CancellationToken, _released: tokio_util::sync::DropGuard) -> Result<(), SshError> {
        closing.cancelled().await;
        let (handle, transport) = (&self.0.handle, &self.0.transport);
        let cancelled = match &address {
            Endpoint::Tcp { host, port } => handle.cancel_tcpip_forward(host.as_ref(), u32::from(*port)).await,
            Endpoint::Unix(path) => handle.cancel_streamlocal_forward(path.display().to_string()).await,
        };
        transport.remote_listeners.lock().await.remove(&address);
        match cancelled {
            Err(russh::Error::RequestDenied) => Err(SshError::Forward { host: transport.host.to_string(), address }),
            cancelled => transport.check(cancelled).await,
        }
    }
}

async fn deliver(IncomingConnection { channel, reply }: IncomingConnection, target: Endpoint, ended: CancellationToken) {
    match ended.run_until_cancelled(target.connect()).await {
        Some(Ok(socket)) => {
            reply.accept().await;
            relay(channel, socket, &ended, CancellationToken::new()).await;
        }
        Some(Err(error)) => {
            tracing::warn!(%target, %error, "could not reach the target of a remote SSH forward");
            reply.reject(ChannelOpenFailure::ConnectFailed).await;
        }
        None => (),
    }
}

// --- [RELAYS]

async fn serve<Incoming, Relay: Future<Output = ()> + Send + 'static>(connections: impl Stream<Item = Incoming>, ended: &CancellationToken, relay: impl Fn(Incoming) -> Relay) {
    let relays = TaskTracker::new();
    let relaying = connections.take_until(ended.cancelled()).for_each(|connection| {
        relays.spawn(relay(connection));
        ready(())
    });
    relaying.await;
    relays.close();
    relays.wait().await;
}

async fn relay(channel: Channel<Msg>, socket: impl AsyncRead + AsyncWrite, ended: &CancellationToken, read_closed: CancellationToken) {
    let (mut read, write) = channel.split();
    let relaying = async {
        let (from, mut to) = split(socket);
        let mut writer = pin!(write.make_writer());
        let sending = async {
            copy_buf(&mut BufReader::with_capacity(Config::default().maximum_packet_size as usize, from), &mut writer).await?;
            writer.shutdown().await?;
            read_closed.cancelled().await;
            Ok::<_, io::Error>(())
        };
        let receiving = async {
            loop {
                match read.wait().await {
                    Some(ChannelMsg::Data { data }) => to.write_all(&data).await.unwrap_or_else(|_| read_closed.cancel()),
                    Some(ChannelMsg::Eof) => {
                        drop(to.shutdown().await);
                        read_closed.cancel();
                    }
                    Some(ChannelMsg::Close) | None => break,
                    Some(_) => (),
                }
            }
        };
        tokio::select! {
            biased;
            () = receiving => Ok(()),
            sent = sending => sent,
        }
    };
    let relayed = ended.run_until_cancelled(relaying).await.unwrap_or(Ok(()));
    relayed.unwrap_or_else(|error| tracing::debug!(%error, "a connection of an SSH forward broke off"));
    drop(write.close().await);
}
