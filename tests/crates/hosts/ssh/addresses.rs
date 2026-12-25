use core::error::Error;
use core::net::SocketAddr;
use core::num::NonZero;
use core::time::Duration;
use std::sync::Arc;

use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::{Algorithm, PrivateKey};
use tokio::net::{TcpListener, TcpSocket, TcpStream, lookup_host};
use tokio::time::timeout;
use zirbana_ssh::authentication::Auth;
use zirbana_ssh::host_keys::HostKeyPolicy;
use zirbana_ssh::{Client, ClientConfig};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_host_whose_first_address_is_silent_is_reached_at_its_next() -> Result<(), Box<dyn Error>> {
    let found = lookup_host(("localhost", 0)).await?.collect::<Vec<_>>();
    let [first, next, ..] = found[..] else { return Err(format!("`localhost` has two addresses in /etc/hosts, found {found:?}").into()) };
    let listener = TcpListener::bind(next).await?;
    let port = NonZero::try_from(listener.local_addr()?.port())?;

    let silent = SocketAddr::new(first.ip(), port.get());
    let socket = if silent.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() }?;
    socket.bind(silent)?;
    let _full = (socket.listen(0)?, TcpStream::connect(silent).await?);

    let login = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?;
    let options = ClientConfig::new("localhost".into(), port, "fixture".into(), Auth::Key(Arc::new(login)), HostKeyPolicy::default());
    timeout(Duration::from_secs(10), async {
        tokio::select! {
            reached = listener.accept() => reached.map(drop).map_err(Into::into),
            opened = Box::pin(Client::open(options)) => Err(format!("the client ended before it reached {next}: {opened:?}").into()),
        }
    })
    .await?
}
