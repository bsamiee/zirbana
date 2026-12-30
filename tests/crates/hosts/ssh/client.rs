use core::net::{Ipv4Addr, SocketAddr};
use core::{assert_matches, cell::Cell, error::Error, future::pending, num::NonZero, ops::Range, time::Duration};

use rstest::rstest;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, duplex, empty};
use tokio::net::{TcpListener, TcpSocket, TcpStream, lookup_host};
use tokio::time::timeout;
use zirbana_faults::block_on_paused;
use zirbana_ssh::{AlgorithmKind, Client, ClientConfig, Connection, SshError, wait_for_login};
use zirbana_ssh_tests::with_host;

use super::client_config;

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(10);
const PORT: NonZero<u16> = NonZero::new(22).unwrap();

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
            opened = Box::pin(Connection::open(config, stream)) => Err(format!("client stopped before key exchange: {opened:?}").into()),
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
async fn closing_a_forward_does_not_wait_for_a_silent_target() -> Result<(), Box<dyn Error>> {
    with_host(
        |_| (0, Vec::new()),
        async |client| {
            let target = SocketAddr::from((Ipv4Addr::LOCALHOST, 22));
            let forward = client.forward_local((Ipv4Addr::LOCALHOST, 0).into(), target.into()).await?;
            let mut stream = TcpStream::connect(forward.address()).await?;
            client.exec(["true"], empty()).await?;
            forward.close().await?;
            assert_eq!(stream.read(&mut [0]).await?, 0, "the pending connection ends with its forward");
            Ok(())
        },
    )
    .await
}

#[rstest]
#[case::no_answer(0, None)]
#[case::refusals(3, Some("3"))]
fn a_wait_for_a_login_cuts_a_pending_attempt_and_returns_the_last_refusal(#[case] refusals: u32, #[case] expected: Option<&str>) -> Result<(), Box<dyn Error>> {
    let attempts = Cell::new(0);
    let attempt = async || {
        attempts.update(|count| count + 1);
        match attempts.get() {
            turn if turn <= refusals => Err::<Client, _>(SshError::Argument { found: turn.to_string() }),
            _ => pending().await,
        }
    };
    let waiting = wait_for_login(Duration::from_secs(60), attempt, |error| matches!(error, SshError::Argument { .. }));
    let last = match block_on_paused(waiting)? {
        Err(SshError::Argument { found }) => Some(found),
        Err(SshError::LoginTimeout { .. }) => None,
        ended => return Err(format!("the wait ended with {ended:?}").into()),
    };
    assert_eq!(last.as_deref(), expected);
    Ok(())
}

#[rstest]
#[case::no_names(AlgorithmKind::Mac, &[], 0..0, "")]
#[case::key_exchange(AlgorithmKind::Kex, &["curve25519-sha256"], 0..1, "curve25519-sha256,ext-info-c,kex-strict-c-v00@openssh.com")]
#[case::host_key(AlgorithmKind::Key, &["rsa-sha2-512", "ssh-ed25519"], 1..2, "rsa-sha2-512,ssh-ed25519")]
#[case::cipher(AlgorithmKind::Cipher, &["aes256-ctr", "aes256-gcm@openssh.com"], 2..4, "aes256-ctr,aes256-gcm@openssh.com")]
#[case::mac(AlgorithmKind::Mac, &["hmac-sha2-256"], 4..6, "hmac-sha2-256")]
#[case::compression(AlgorithmKind::Compression, &["none"], 6..8, "none")]
#[tokio::test]
async fn preferred_algorithms_replace_the_defaults_of_their_kind_alone(
    #[case] kind: AlgorithmKind,
    #[case] names: &[&str],
    #[case] lists: Range<usize>,
    #[case] expected: &str,
) -> Result<(), Box<dyn Error>> {
    let mut offer = offered(client_config("box.example", PORT)).await?;
    offer.get_mut(lists).ok_or("an offer has eight lists")?.fill(expected.to_owned());
    assert_eq!(offered(client_config("box.example", PORT).prefer(&kind, names)?).await?, offer);
    Ok(())
}

#[test]
fn an_algorithm_of_another_kind_is_refused_by_its_name() {
    assert_matches!(client_config("box.example", PORT).prefer(&AlgorithmKind::Cipher, ["ssh-ed25519"]), Err(SshError::Algorithm { name }) if name == "ssh-ed25519");
}
