use core::net::{Ipv4Addr, SocketAddr};
use core::{cell::Cell, error::Error, future::pending, num::NonZero, time::Duration};

use rstest::rstest;
use russh::kex::{CURVE25519, EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT, EXTENSION_SUPPORT_AS_CLIENT};
use russh::{Preferred, kex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, duplex, empty};
use tokio::net::{TcpListener, TcpSocket, TcpStream, lookup_host};
use tokio::time::timeout;
use zirbana_faults::paused;
use zirbana_ssh::{Client, ClientConfig, SshError, host_keys::Trust, wait_for_login};
use zirbana_ssh_tests::with_host;

use super::client_config;

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(10);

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

    let options = client_config("localhost", port, Trust::Known);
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
    let last = match paused(waiting)? {
        Err(SshError::Argument { found }) => Some(found),
        Err(SshError::LoginTimeout { .. }) => None,
        ended => return Err(format!("the wait ended with {ended:?}").into()),
    };
    assert_eq!(last.as_deref(), expected);
    Ok(())
}

#[rstest]
#[case::no_extensions(&[CURVE25519], "curve25519-sha256,ext-info-c,kex-strict-c-v00@openssh.com")]
#[case::both_extensions(&[CURVE25519, EXTENSION_SUPPORT_AS_CLIENT, EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT], "curve25519-sha256,ext-info-c,kex-strict-c-v00@openssh.com")]
#[tokio::test]
async fn key_exchange_appends_only_missing_extensions(#[case] algorithms: &'static [kex::Name], #[case] expected: &str) -> Result<(), Box<dyn Error>> {
    let (stream, peer) = duplex(1 << 16);
    let preferred = Preferred { kex: algorithms.into(), ..Preferred::DEFAULT };
    let options = ClientConfig { preferred, ..client_config("box.example", const { NonZero::new(22).unwrap() }, Trust::Unknown) };
    let offer = async {
        let mut peer = BufReader::new(peer);
        peer.write_all(b"SSH-2.0-peer\r\n").await?;
        peer.read_line(&mut String::new()).await?;
        peer.read_exact(&mut [0; 22]).await?;
        let mut names = vec![0; peer.read_u32().await?.try_into()?];
        peer.read_exact(&mut names).await?;
        Ok::<_, Box<dyn Error>>(names)
    };
    let names = timeout(DEADLINE, async {
        tokio::select! {
            names = offer => names,
            opened = Box::pin(Client::open_stream(options, stream)) => Err(format!("client stopped before key exchange: {opened:?}").into()),
        }
    })
    .await??;
    assert_eq!(str::from_utf8(&names)?, expected, "{algorithms:?}");
    Ok(())
}
