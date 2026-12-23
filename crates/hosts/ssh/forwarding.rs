use core::fmt;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use russh::client::{Config, Msg};
use russh::{Channel, ChannelStream};
use tokio::io::copy_bidirectional_with_sizes;
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio_util::sync::DropGuard;

use crate::client::Client;
use crate::errors::SshError;

mod local;
pub(crate) mod remote;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum Target {
    Tcp { host: Arc<str>, port: u16 },
    Unix(PathBuf),
}

impl From<SocketAddr> for Target {
    fn from(address: SocketAddr) -> Self { Self::Tcp { host: tcp_host(address).into(), port: address.port() } }
}

impl fmt::Display for Target {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tcp { host, port } if host.contains(':') => write!(output, "[{host}]:{port}"),
            Self::Tcp { host, port } => write!(output, "{host}:{port}"),
            Self::Unix(path) => write!(output, "{}", path.display()),
        }
    }
}

#[must_use]
pub struct Forward {
    host: Arc<str>,
    address: SocketAddr,
    port: NonZero<u16>,
    listener: Listener,
}

enum Listener {
    Local { release: DropGuard, task: JoinHandle<Result<(), SshError>> },
    Remote(remote::RemoteListener),
}

impl fmt::Debug for Forward {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result { output.debug_struct("Forward").field("host", &self.host).field("address", &self.address).finish_non_exhaustive() }
}

impl Forward {
    #[must_use]
    pub const fn address(&self) -> SocketAddr { self.address }

    #[must_use]
    pub const fn port(&self) -> NonZero<u16> { self.port }

    pub async fn close(self) -> Result<(), SshError> {
        match self.listener {
            Listener::Local { release, task } => {
                drop(release);
                task.await.map_err(|source| SshError::Listen { host: self.host.to_string(), address: self.address, source: source.into() })?
            }
            Listener::Remote(listener) => listener.close(self.address).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn direct(&self, target: Target) -> Result<ChannelStream<Msg>, SshError> { self.dial(target, (Ipv4Addr::LOCALHOST, 0).into()).await.map(Channel::into_stream) }

    async fn dial(&self, target: Target, peer: SocketAddr) -> Result<Channel<Msg>, SshError> {
        let opened = match &target {
            Target::Tcp { host, port } => {
                let (host, port) = (host.clone(), *port);
                self.channel((), async move |connection| connection.handle().channel_open_direct_tcpip(host.as_ref(), u32::from(port), tcp_host(peer), u32::from(peer.port())).await).await
            }
            Target::Unix(path) => {
                let path = path.to_str().ok_or_else(|| SshError::Argument { found: path.display().to_string() })?.to_owned();
                self.channel((), async move |connection| connection.handle().channel_open_direct_streamlocal(path).await).await
            }
        };
        match opened {
            Ok((channel, ())) => Ok(channel),
            Err(russh::Error::ChannelOpenFailure(reason)) => Err(SshError::ChannelOpen { host: self.host().to_owned(), address: target, reason }),
            Err(source) => Err(self.failure("open a direct forwarding channel", source)),
        }
    }
}

fn tcp_host(address: SocketAddr) -> String {
    match address {
        SocketAddr::V6(ipv6) if ipv6.scope_id() > 0 => format!("{}%{}", ipv6.ip(), ipv6.scope_id()),
        _ => address.ip().to_string(),
    }
}

async fn relay(channel: Channel<Msg>, mut socket: TcpStream) -> io::Result<()> {
    let mut stream = channel.into_stream();
    let packet = Config::default().maximum_packet_size as usize;
    copy_bidirectional_with_sizes(&mut stream, &mut socket, packet, packet).await.map(drop)
}

fn report(result: Result<(), SshError>) {
    if let Err(error) = result {
        tracing::warn!(%error, "SSH forwarding ended in failure");
    }
}
