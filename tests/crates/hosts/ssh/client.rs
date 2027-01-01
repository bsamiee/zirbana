use core::net::{Ipv4Addr, SocketAddr};
use core::{assert_matches, cell::Cell, error::Error, future::pending, num::NonZero, time::Duration};
use std::io::ErrorKind;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, duplex};
use tokio::net::{TcpListener, TcpSocket, TcpStream, lookup_host};
use tokio::time::timeout;
use zirbana_faults::block_on_paused;
use zirbana_ssh::{AlgorithmKind, Client, ClientConfig, SshError, wait_for_login};

use super::client_config;

// --- [VALUES] --------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(10);

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn offered(config: ClientConfig) -> Result<[String; 8], Box<dyn Error>> {
    let (stream, peer) = duplex(1 << 16);
    let reading = async {
        let mut peer = BufReader::new(peer);
        peer.write_all(b"SSH-2.0-peer\r\n").await?;
        peer.read_line(&mut String::new()).await?;
        peer.read_exact(&mut [0; 22]).await?;
        let mut lists = <[String; 8]>::default();
        for list in &mut lists {
            let mut names = vec![0; peer.read_u32().await?.try_into()?];
            peer.read_exact(&mut names).await?;
            *list = String::from_utf8(names)?;
        }
        Ok(lists)
    };
    timeout(DEADLINE, async {
        tokio::select! {
            lists = reading => lists,
            opened = Box::pin(Client::connect_stream(config, stream)) => Err(format!("client stopped before key exchange: {opened:?}").into()),
        }
    })
    .await?
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_silent_first_address_does_not_block_the_next_connection() -> Result<(), Box<dyn Error>> {
    let addresses = lookup_host(("localhost", 0)).await?.collect::<Vec<_>>();
    let &[first, next] = addresses.first_chunk().ok_or_else(|| format!("expected two localhost addresses, found {addresses:?}"))?;
    let listener = TcpListener::bind(next).await?;
    let port = NonZero::try_from(listener.local_addr()?.port())?;
    let silent = SocketAddr::new(first.ip(), port.get());
    let socket = match silent {
        SocketAddr::V4(_) => TcpSocket::new_v4(),
        SocketAddr::V6(_) => TcpSocket::new_v6(),
    }?;
    socket.bind(silent)?;
    let _full_backlog = (socket.listen(0)?, TcpStream::connect(silent).await?);

    let options = client_config("localhost", port);
    timeout(DEADLINE, async {
        tokio::select! {
            reached = listener.accept() => reached.map(drop).map_err(Into::into),
            opened = Box::pin(Client::open(options)) => Err(format!("client stopped before reaching {next}: {opened:?}").into()),
        }
    })
    .await?
}

#[tokio::test]
async fn a_port_nobody_serves_and_a_host_that_hangs_up_are_worth_another_attempt() -> Result<(), Box<dyn Error>> {
    let unserved = TcpSocket::new_v4()?;
    unserved.bind((Ipv4Addr::LOCALHOST, 0).into())?;
    let silent = NonZero::try_from(unserved.local_addr()?.port())?;
    let refused = Client::open(client_config("127.0.0.1", silent)).await;
    assert_matches!(&refused, Err(SshError::Unreached { port, source, .. }) if (*port, source.kind()) == (silent, ErrorKind::ConnectionRefused));
    assert_matches!(refused, Err(refusal) if refusal.is_retryable());

    let (stream, mut peer) = duplex(1 << 16);
    peer.write_all(b"SSH-2.0-peer\r\n").await?;
    peer.shutdown().await?;
    let cut = Client::connect_stream(client_config("box.example", silent), stream).await;
    assert_matches!(cut, Err(refusal @ SshError::Handshake { .. }) if refusal.is_retryable());
    Ok(())
}

#[test]
fn a_wait_for_a_login_cuts_a_pending_attempt_and_returns_the_last_refusal() -> Result<(), Box<dyn Error>> {
    let attempts = Cell::new(0);
    let attempt = async || {
        attempts.update(|count| count + 1);
        match attempts.get() {
            turn @ 1..=3 => Err::<Client, _>(SshError::Argument { found: turn.to_string() }),
            _ => pending().await,
        }
    };
    let waited = block_on_paused(wait_for_login(Duration::from_secs(60), attempt, |error| matches!(error, SshError::Argument { .. })))?;
    assert_matches!(waited, Err(SshError::Argument { found }) if found == "3");
    Ok(())
}

#[tokio::test]
async fn preferred_algorithms_take_the_place_of_the_defaults_of_their_kind() -> Result<(), Box<dyn Error>> {
    const PORT: NonZero<u16> = NonZero::new(22).unwrap();
    let config = || client_config("box.example", PORT);
    let preferences: [(AlgorithmKind, &[&str]); 5] = [
        (AlgorithmKind::Kex, &["curve25519-sha256"]),
        (AlgorithmKind::Key, &["rsa-sha2-512", "ssh-ed25519"]),
        (AlgorithmKind::Cipher, &["aes256-ctr", "aes256-gcm@openssh.com"]),
        (AlgorithmKind::Mac, &["hmac-sha2-256"]),
        (AlgorithmKind::Compression, &["none"]),
    ];
    let preferred = preferences.iter().try_fold(config(), |config, (kind, names)| config.prefer(kind, *names))?;
    let [cipher, mac] = ["aes256-ctr,aes256-gcm@openssh.com", "hmac-sha2-256"];
    let want = ["curve25519-sha256,ext-info-c,kex-strict-c-v00@openssh.com", "rsa-sha2-512,ssh-ed25519", cipher, cipher, mac, mac, "none", "none"];
    assert_eq!(offered(preferred).await?, want, "strict key exchange stays beside a stated list");
    assert_eq!(offered(config().prefer(&AlgorithmKind::Mac, [""; 0])?).await?, offered(config()).await?, "no names keep the defaults");
    assert_matches!(config().prefer(&AlgorithmKind::Cipher, ["ssh-ed25519"]), Err(SshError::Algorithm { name }) if name == "ssh-ed25519");
    Ok(())
}
