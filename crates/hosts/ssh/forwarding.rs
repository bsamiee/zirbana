use core::mem::DropGuard;
use core::pin::{Pin, pin};
use std::io;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use russh::Channel;
use russh::client::{ChannelOpenHandle, Config, Msg};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, copy_bidirectional, copy_buf, join, sink};
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_util::io::simplex;
use tokio_util::sync::{self, CancellationToken};
use zirbana_terminal::console::Console;

use crate::client::{Client, Connection};
use crate::endpoint::Endpoint;
use crate::errors::SshError;
use crate::sessions::relay;
use crate::transport::{CancellableStream, RemoteListener};

// --- [TYPES] ---------------------------------------------------------------------------

#[must_use]
#[derive(derive_more::Debug)]
#[debug("Forward({address})")]
pub struct Forward {
    pub address: Endpoint,
    serving: sync::DropGuard,
    released: JoinHandle<Result<(), SshError>>,
}

impl Forward {
    pub async fn ended(&self) { self.serving.token().cancelled().await }

    pub async fn close(self) -> Result<(), SshError> {
        drop(self.serving);
        self.released.await.map_err(io::Error::from)?
    }
}

#[must_use]
#[derive(derive_more::Debug)]
#[debug("Listener({})", self.address())]
pub struct Listener {
    listening: Forward,
    client: Client,
    connections: mpsc::UnboundedReceiver<(Channel<Msg>, ChannelOpenHandle)>,
}

impl Listener {
    pub const fn address(&self) -> &Endpoint { &self.listening.address }

    pub async fn accept(&mut self) -> Option<impl AsyncRead + AsyncWrite + Send + Unpin + use<>> {
        let connection = self.connections.recv().await?;
        Some(self.client.accept(connection).await)
    }

    pub fn forward(self, target: Endpoint) -> Forward {
        let Self { listening: Forward { address, serving, released }, client, mut connections } = self;
        let (ended, tasks) = (serving.token().clone(), client.0.transport.tasks.clone());
        let relaying = tasks.spawn(async move {
            let relays = stream::poll_fn(|cx| connections.poll_recv(cx)).for_each_concurrent(None, |connection| {
                let (client, target) = (client.clone(), target.clone());
                async move {
                    let reached = target.connect().await.inspect_err(|error| tracing::warn!(%target, %error, "could not reach the target of a remote SSH forward"));
                    let Ok(mut near) = reached else { return };
                    let relayed = copy_bidirectional(&mut client.accept(connection).await, &mut near).await;
                    relayed.map_or_else(|error| tracing::debug!(%error, "a connection of an SSH forward broke off"), drop);
                }
            });
            ended.run_until_cancelled(relays).await;
            released.await.map_err(io::Error::from)?
        });
        Forward { address, serving, released: relaying }
    }

    pub async fn close(self) -> Result<(), SshError> { self.listening.close().await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STREAMS]

impl Client {
    pub async fn direct(&self, target: Endpoint) -> Result<impl AsyncRead + AsyncWrite + Send + Unpin + use<>, SshError> {
        let client = self.clone();
        let opening = self.0.transport.tasks.spawn(async move { Ok::<_, SshError>(client.stream(client.open_channel(Some(target)).await?)) });
        opening.await.map_err(io::Error::from)?
    }

    async fn accept(&self, (channel, reply): (Channel<Msg>, ChannelOpenHandle)) -> impl AsyncRead + AsyncWrite + Send + Unpin + use<> {
        let stream = self.stream(channel);
        reply.accept().await;
        stream
    }

    fn stream(&self, channel: Channel<Msg>) -> impl AsyncRead + AsyncWrite + Send + Unpin + use<> {
        let packet = Config::default().maximum_packet_size as usize;
        let ((output, received), (sent, input), dropped) = (simplex::new(packet), simplex::new(packet), CancellationToken::new());
        let (client, holding) = (self.clone(), dropped.clone().drop_guard());
        self.0.transport.tasks.spawn(async move {
            let (mut read, write) = channel.split();
            let receiving = async {
                let mut console = Console::new(output, sink());
                while relay(&mut read, &mut console).await.is_err() {}
            };
            let sending = async {
                let mut writer = pin!(write.make_writer());
                copy_buf(&mut BufReader::with_capacity(packet, input), &mut writer).await?;
                writer.shutdown().await?;
                dropped.cancelled().await;
                Ok::<_, io::Error>(())
            };
            tokio::select! {
                biased;
                () = client.0.transport.ended.cancelled() => (),
                () = receiving => (),
                sent = sending => sent.unwrap_or_else(|error| tracing::debug!(%error, "a stream through SSH broke off")),
            }
            drop(write.close().await);
        });
        CancellableStream::new(Pin::new(DropGuard::new(join(received, sent), move |_| drop(holding))), self.0.transport.clone())
    }
}

// --- [REMOTE_LISTENERS]

impl Client {
    pub async fn listen(&self, address: Endpoint) -> Result<Listener, SshError> {
        let client = self.clone();
        let listening = self.0.transport.tasks.spawn(async move {
            let Connection { handle, transport, .. } = &*client.0;
            let refusal = || SshError::Forward { host: transport.host.to_string(), address: address.clone() };
            let former = transport.remote_listeners.lock().await.get(&address).filter(|former| former.closing.is_cancelled()).map(|former| former.released.token().clone());
            OptionFuture::from(former.as_ref().map(CancellationToken::cancelled)).await;
            let mut listeners = transport.remote_listeners.lock().await;
            (!listeners.contains_key(&address)).ok_or_else(refusal)?;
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
            let ((sender, connections), closing) = (mpsc::unbounded_channel(), transport.ended.child_token());
            listeners.insert(bound.clone(), RemoteListener { connections: sender, closing: closing.clone(), released: CancellationToken::new().drop_guard() });
            drop(listeners);
            let released = transport.tasks.spawn(client.clone().release(bound.clone(), closing.clone()));
            Ok::<_, SshError>(Listener { listening: Forward { address: bound, serving: closing.drop_guard(), released }, client: client.clone(), connections })
        });
        listening.await.map_err(io::Error::from)?
    }

    async fn release(self, address: Endpoint, closing: CancellationToken) -> Result<(), SshError> {
        closing.cancelled().await;
        let Connection { handle, transport, .. } = &*self.0;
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
