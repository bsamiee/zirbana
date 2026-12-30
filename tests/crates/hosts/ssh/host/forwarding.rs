use core::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use core::{assert_matches, error::Error, time::Duration};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::{sleep, timeout};
use zirbana_faults::cancel_after;
use zirbana_ssh::{Endpoint, SshError};
use zirbana_ssh_tests::Container;

use super::{DEADLINE, read};

// --- [FIXTURES] ------------------------------------------------------------------------

const LOOPBACK: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0));
const STALL: Duration = Duration::from_millis(500);

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn cancelling_a_remote_forward_at_any_await_releases_the_port() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let port = Endpoint::from(SocketAddr::from((Ipv4Addr::LOCALHOST, 7_400)));
    let bind = || client.listen(port.clone());
    let work = async {
        for polls in 0.. {
            match cancel_after(polls, bind()).await.transpose()? {
                Some(listener) => return listener.close().await,
                None => bind().await?.close().await?,
            }
        }
        Ok(())
    };
    Ok(timeout(DEADLINE, work).await??)
}

#[tokio::test]
async fn closing_or_dropping_a_remote_forward_ends_relays_and_releases_the_address() -> Result<(), Box<dyn Error>> {
    let (container, _) = Container::start().await?;
    container.configure("StreamLocalBindUnlink yes", "")?;
    let client = container.connect().await?;
    timeout(DEADLINE, async {
        let target = TcpListener::bind(LOOPBACK).await?;
        let destination = Endpoint::from(target.local_addr()?);
        for bind in [LOOPBACK.into(), Endpoint::Unix("/tmp/service.sock".into())] {
            let mut forward = client.listen(bind.clone()).await?.forward(destination.clone());
            let address = forward.address().clone();
            for close in [true, false] {
                let mut remote = client.direct(address.clone()).await?;
                let (mut local, _) = target.accept().await?;
                remote.write_all(b"question").await?;
                assert_eq!(&read(&mut local).await?, b"question");
                local.write_all(b"answer").await?;
                assert_eq!(&read(&mut remote).await?, b"answer");
                forward = if close {
                    forward.close().await?;
                    assert_matches!(client.direct(address.clone()).await.map(drop), Err(SshError::ChannelOpen { .. }), "nothing listens at {address}");
                    client.listen(address.clone()).await?.forward(destination.clone())
                } else {
                    drop(forward);
                    client.listen(bind.clone()).await?.forward(destination.clone())
                };
                assert_eq!((local.read(&mut [0]).await?, remote.read(&mut [0]).await?), (0, 0), "both peers see EOF");
            }
        }
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn a_listener_accepts_connections_as_streams_and_holds_its_address_alone() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    timeout(DEADLINE, async {
        let mut listener = client.listen(LOOPBACK.into()).await?;
        let address = listener.address().clone();
        assert_matches!(client.listen(address.clone()).await, Err(SshError::Forward { address: refused, .. }) if refused == address);
        let mut remote = client.direct(address).await?;
        let mut accepted = listener.accept().await.ok_or("the listener ended")?;
        remote.write_all(b"question").await?;
        assert_eq!(&read(&mut accepted).await?, b"question");
        accepted.write_all(b"answer").await?;
        assert_eq!(&read(&mut remote).await?, b"answer");

        client.disconnect().await;
        assert!(listener.accept().await.is_none(), "a listener ends with its connection");
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn a_dropped_stream_delivers_what_was_written() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    timeout(DEADLINE, async {
        let listener = TcpListener::bind(LOOPBACK).await?;
        let forward = client.listen(LOOPBACK.into()).await?.forward(listener.local_addr()?.into());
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
