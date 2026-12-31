use core::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use core::{assert_matches, error::Error, time::Duration};
use std::io;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, copy, repeat, split};
use tokio::net::TcpListener;
use tokio::time::timeout;
use zirbana_ssh::{Client, ClientConfig};
use zirbana_terminal::process::is_closed;

use super::gateway::Server;

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(10);
const LENGTH: usize = 1 << 22;
const LOOPBACK: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0));

async fn exchange(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), byte: u8) -> io::Result<Vec<u8>> {
    let (mut read, mut write) = split(stream);
    let sending = async {
        write.write_all(&vec![byte; LENGTH]).await?;
        write.shutdown().await
    };
    let mut received = Vec::new();
    let (sent, ended) = tokio::join!(sending, read.read_to_end(&mut received));
    sent.and(ended).map(|_| received)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_target_that_closes_ends_a_stream_with_pending_writes() -> Result<(), Box<dyn Error>> {
    let (server, target) = (Server::start(1).await?, TcpListener::bind(LOOPBACK).await?);
    let client = Client::open(server.config).await?;
    timeout(DEADLINE, async {
        let mut stream = client.direct(target.local_addr()?.into()).await?;
        drop(target.accept().await?);
        assert_matches!(copy(&mut repeat(0), &mut stream).await, Err(error) if is_closed(&error));
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn streams_carry_both_directions_to_their_ends_beside_one_that_nobody_reads() -> Result<(), Box<dyn Error>> {
    let (server, target) = (Server::start(1).await?, TcpListener::bind(LOOPBACK).await?);
    let client = Client::open(server.config).await?;
    timeout(DEADLINE, async {
        let unread = client.direct(target.local_addr()?.into()).await?;
        let (mut flooding, _) = target.accept().await?;
        let block = vec![0; 1 << 15];
        while let Ok(written) = timeout(Duration::from_millis(250), flooding.write(&block)).await {
            written?;
        }
        let mut near = client.direct(target.local_addr()?.into()).await?;
        let (mut far, _) = target.accept().await?;
        let (received, returned) = tokio::join!(exchange(&mut far, 1), exchange(&mut near, 2));
        let (received, returned) = (received?, returned?);
        assert_eq!((received == vec![2; LENGTH], returned == vec![1; LENGTH]), (true, true), "both ends close at once and lose nothing");
        drop(unread);
        Ok(())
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
