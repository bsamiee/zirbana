use core::net::SocketAddr;
use core::{fmt, num::NonZero, time::Duration};
use std::{io, path::PathBuf, sync::Arc};

use futures::{StreamExt, stream::FuturesUnordered};
use rustix::net::sockopt;
use tokio::net::{TcpStream, UnixStream, lookup_host};
use tokio::time::timeout;
use tokio_util::either::Either;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Endpoint {
    Tcp { host: Arc<str>, port: u16 },
    Unix(PathBuf),
}

impl From<SocketAddr> for Endpoint {
    fn from(address: SocketAddr) -> Self { Self::Tcp { host: scoped_host(address).into(), port: address.port() } }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tcp { host, port } if host.contains(':') => write!(output, "[{host}]:{port}"),
            Self::Tcp { host, port } => write!(output, "{host}:{port}"),
            Self::Unix(path) => write!(output, "{}", path.display()),
        }
    }
}

impl Endpoint {
    #[must_use]
    pub const fn port(&self) -> Option<NonZero<u16>> {
        match self {
            Self::Tcp { port, .. } => NonZero::new(*port),
            Self::Unix(_) => None,
        }
    }

    pub(crate) async fn connect(&self) -> io::Result<Either<TcpStream, UnixStream>> {
        match self {
            Self::Tcp { host, port } => connect_first(lookup_host((host.as_ref(), *port)).await?).await.map(configure).map(Either::Left),
            Self::Unix(path) => UnixStream::connect(path).await.map(Either::Right),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn connect_first(addresses: impl IntoIterator<Item = SocketAddr>) -> io::Result<TcpStream> {
    const STAGGER: Duration = Duration::from_millis(250);
    let (mut addresses, mut attempts) = (addresses.into_iter(), FuturesUnordered::new());
    let mut failure = io::Error::from(io::ErrorKind::AddrNotAvailable);
    loop {
        attempts.extend(addresses.next().map(TcpStream::connect));
        match timeout(STAGGER, attempts.next()).await {
            Ok(Some(Ok(socket))) => break Ok(socket),
            Ok(Some(Err(error))) => failure = error,
            Ok(None) => break Err(failure),
            Err(_) => (),
        }
    }
}

pub(crate) fn configure(socket: TcpStream) -> TcpStream {
    let options = socket.set_nodelay(true).and_then(|()| Ok(sockopt::set_socket_keepalive(&socket, true)?));
    options.unwrap_or_else(|error| tracing::debug!(%error, "could not tune a socket of an SSH connection"));
    socket
}

pub(crate) fn scoped_host(address: SocketAddr) -> String {
    match address {
        SocketAddr::V6(ipv6) if ipv6.scope_id() > 0 => format!("{}%{}", ipv6.ip(), ipv6.scope_id()),
        _ => address.ip().to_string(),
    }
}
