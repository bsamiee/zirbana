use core::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use core::{assert_matches, error::Error, time::Duration};
use std::io::ErrorKind;

use rstest::rstest;
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy, empty, repeat};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{sleep, timeout};
use zirbana_faults::abandoned;
use zirbana_ssh::{SshError, forwarding::Target};
use zirbana_ssh_tests::Container;
use zirbana_terminal::process::is_closed;

use super::{DEADLINE, read};

// --- [FIXTURES] ------------------------------------------------------------------------

const LOOPBACK: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0));
const STALL: Duration = Duration::from_millis(500);

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn cancelling_a_remote_forward_at_any_await_releases_the_port() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let port = Target::from(SocketAddr::from((Ipv4Addr::LOCALHOST, 7_400)));
    let bind = || client.forward_remote(port.clone(), None);
    let work = async {
        for polls in 0.. {
            match abandoned(polls, bind()).await.transpose()? {
                Some(forward) => return forward.close().await,
                None => bind().await?.close().await?,
            }
        }
        Ok(())
    };
    Ok(timeout(DEADLINE, work).await??)
}

#[rstest]
#[case::port(LOOPBACK.into())]
#[case::unix_socket(Target::Unix("/tmp/service.sock".into()))]
#[tokio::test]
async fn closing_or_dropping_a_remote_forward_ends_relays_and_releases_the_address(#[case] bind: Target) -> Result<(), Box<dyn Error>> {
    let (container, _) = Container::start().await?;
    container.configure("StreamLocalBindUnlink yes", "")?;
    let client = container.connect().await?;
    timeout(DEADLINE, async {
        let listener = TcpListener::bind(LOOPBACK).await?;
        let destination = Target::from(listener.local_addr()?);
        let mut forward = client.forward_remote(bind.clone(), Some(destination.clone())).await?;
        let address = forward.address().clone();
        for close in [true, false] {
            let mut remote = client.direct(address.clone()).await?;
            let (mut local, _) = listener.accept().await?;
            remote.write_all(b"question").await?;
            assert_eq!(&read(&mut local).await?, b"question");
            local.write_all(b"answer").await?;
            assert_eq!(&read(&mut remote).await?, b"answer");
            forward = if close {
                forward.close().await?;
                assert_matches!(client.direct(address.clone()).await.map(drop), Err(SshError::ChannelOpen { .. }), "nothing listens at {address}");
                client.forward_remote(address.clone(), Some(destination.clone())).await?
            } else {
                drop(forward);
                client.forward_remote(bind.clone(), None).await?
            };
            assert_eq!((local.read(&mut [0]).await?, remote.read(&mut [0]).await?), (0, 0), "both peers see EOF");
        }
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn a_dropped_stream_delivers_what_was_written() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    timeout(DEADLINE, async {
        let listener = TcpListener::bind(LOOPBACK).await?;
        let forward = client.forward_remote(LOOPBACK.into(), Some(listener.local_addr()?.into())).await?;
        let mut remote = client.direct(forward.address().clone()).await?;
        let (mut local, _) = listener.accept().await?;
        let (chunk, mut written) = (vec![0; 1 << 15], 0);
        while let Ok(accepted) = timeout(STALL, remote.write(&chunk)).await {
            written += accepted?;
        }
        drop(remote);
        local.write_all(b"unread").await?;
        sleep(STALL).await;
        assert_eq!(local.read_to_end(&mut Vec::new()).await?, written, "bytes a receiver that fell behind still reads");
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn closing_a_local_forward_stops_relays_and_keeps_the_connection_open() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    timeout(DEADLINE, async {
        let forward = client.forward_local(LOOPBACK, SocketAddr::from((Ipv4Addr::LOCALHOST, 22)).into()).await?;
        let address = *forward.address();
        let mut stream = TcpStream::connect(address).await?;
        assert_eq!(&read(&mut stream).await?, b"SSH-2.0-");
        forward.close().await?;
        assert_matches!(stream.read_to_end(&mut Vec::new()).await, Ok(_));
        assert_matches!(TcpStream::connect(address).await, Err(refused) if refused.kind() == ErrorKind::ConnectionRefused);
        assert_eq!(client.exec(["echo", "open"], empty()).await?, b"open\n");
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn a_peer_disconnect_ends_a_forward_with_pending_writes() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    timeout(DEADLINE, async {
        let listener = TcpListener::bind(LOOPBACK).await?;
        let remote = client.forward_remote(LOOPBACK.into(), Some(listener.local_addr()?.into())).await?;
        let local = client.forward_local(LOOPBACK, remote.address().clone()).await?;
        let mut sender = TcpStream::connect(local.address()).await?;
        drop(listener.accept().await?);
        assert_matches!(copy(&mut repeat(0), &mut sender).await, Err(error) if is_closed(&error));
        Ok(())
    })
    .await?
}
