use core::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use core::{assert_matches, error::Error, time::Duration};
use std::io::ErrorKind;

use tokio::io::{AsyncReadExt, AsyncWriteExt, copy, repeat};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use zirbana_ssh::{Client, ClientConfig};
use zirbana_terminal::process::is_closed;

use super::gateway::Server;

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(10);
const LOOPBACK: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0));

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn closing_a_local_forward_stops_relays_and_keeps_the_connection_open() -> Result<(), Box<dyn Error>> {
    let (server, target) = (Server::start(1).await?, TcpListener::bind(LOOPBACK).await?);
    let client = Client::open(server.config).await?;
    timeout(DEADLINE, async {
        let forward = client.forward_local(LOOPBACK, target.local_addr()?.into()).await?;
        let address = *forward.address();
        let mut stream = TcpStream::connect(address).await?;
        let (mut accepted, _) = target.accept().await?;
        accepted.write_all(b"greeting").await?;
        let mut received = [0; 8];
        stream.read_exact(&mut received).await?;
        assert_eq!(&received, b"greeting");

        forward.close().await?;
        assert_matches!(stream.read_to_end(&mut Vec::new()).await, Ok(_));
        assert_matches!(TcpStream::connect(address).await, Err(refused) if refused.kind() == ErrorKind::ConnectionRefused);
        client.direct(target.local_addr()?.into()).await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn a_target_that_closes_ends_a_forwarded_connection_with_pending_writes() -> Result<(), Box<dyn Error>> {
    let (server, target) = (Server::start(1).await?, TcpListener::bind(LOOPBACK).await?);
    let client = Client::open(server.config).await?;
    timeout(DEADLINE, async {
        let forward = client.forward_local(LOOPBACK, target.local_addr()?.into()).await?;
        let mut sender = TcpStream::connect(forward.address()).await?;
        drop(target.accept().await?);
        assert_matches!(copy(&mut repeat(0), &mut sender).await, Err(error) if is_closed(&error));
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn a_forward_carries_both_directions_to_their_ends_beside_a_peer_that_reads_nothing() -> Result<(), Box<dyn Error>> {
    const LENGTH: usize = 1 << 22;
    let (server, target) = (Server::start(1).await?, TcpListener::bind(LOOPBACK).await?);
    let client = Client::open(server.config).await?;
    timeout(DEADLINE, async {
        let forward = client.forward_local(LOOPBACK, target.local_addr()?.into()).await?;
        let connect = async || {
            let near = TcpStream::connect(forward.address()).await?;
            target.accept().await.map(|(far, _)| (near, far))
        };
        let (unread, mut flooding) = connect().await?;
        let block = vec![0; 1 << 15];
        while let Ok(written) = timeout(Duration::from_millis(250), flooding.write(&block)).await {
            written?;
        }
        let (mut near, mut far) = connect().await?;
        let exchange = async |stream: &mut TcpStream, byte: u8| {
            let (mut read, mut write) = stream.split();
            let sending = async {
                write.write_all(&vec![byte; LENGTH]).await?;
                write.shutdown().await
            };
            let mut received = Vec::new();
            let (sent, ended) = tokio::join!(sending, read.read_to_end(&mut received));
            sent.and(ended).map(|_| received)
        };
        let (received, returned) = tokio::join!(exchange(&mut far, 1), exchange(&mut near, 2));
        let (received, returned) = (received?, returned?);
        assert_eq!((received == vec![2; LENGTH], returned == vec![1; LENGTH]), (true, true), "both ends close at once and lose nothing");
        drop(unread);
        Ok(forward.close().await?)
    })
    .await?
}

#[tokio::test]
async fn a_silent_host_cannot_block_uploads_or_disconnect_indefinitely() -> Result<(), Box<dyn Error>> {
    let (server, target) = (Server::start(1).await?, TcpListener::bind(LOOPBACK).await?);
    let watched = Client::open(ClientConfig { keepalive: Some(Duration::from_millis(250)), ..server.config.clone() }).await?;
    let silent = Client::open(ClientConfig { timeout: Duration::from_secs(1), ..server.config.clone() }).await?;
    let mut upload = watched.direct(target.local_addr()?.into()).await?;
    server.fall_silent();
    timeout(DEADLINE, async {
        assert_matches!(copy(&mut repeat(0), &mut upload).await, Err(lost) if is_closed(&lost));
        silent.disconnect().await;
        assert_eq!((watched.is_closed(), silent.is_closed()), (true, true), "both connections are cut");
        Ok(())
    })
    .await?
}
