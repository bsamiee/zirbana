use core::future::pending;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::io;

use rstest::rstest;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::task::AbortOnDropHandle;
use zirbana_reverse_proxy::tcp::{Upstream, forward};

// --- [VALUES] --------------------------------------------------------------------------

const PATIENCE: Duration = Duration::from_secs(10);
const SHORT: Duration = Duration::from_millis(500);

// --- [TYPES] ---------------------------------------------------------------------------

struct Forwarded {
    address: SocketAddr,
    upstream: watch::Sender<Upstream>,
    _serving: AbortOnDropHandle<()>,
}

impl Forwarded {
    async fn new(first: Upstream, patience: Duration) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let (address, (upstream, current)) = (listener.local_addr()?, watch::channel(first));
        let serving = AbortOnDropHandle::new(tokio::spawn(async move { forward([listener], &current, patience).await }));
        Ok(Self { address, upstream, _serving: serving })
    }

    async fn refusal(&self) -> io::Result<Duration> {
        let started = Instant::now();
        let answer = TcpStream::connect(self.address).await?.read_u8().await;
        assert_eq!(answer.map_err(|error| error.kind()), Err(io::ErrorKind::UnexpectedEof), "nothing listens behind the address");
        Ok(started.elapsed())
    }

    async fn answer_of_late(&self, address: SocketAddr, name: u8) -> io::Result<u8> {
        let mut early = TcpStream::connect(self.address).await?;
        sleep(SHORT / 5).await;
        let (_, _answering) = answering(address, name).await?;
        early.read_u8().await
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn closed() -> io::Result<SocketAddr> { TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?.local_addr() }

async fn answering(address: impl Into<SocketAddr>, name: u8) -> io::Result<(Upstream, AbortOnDropHandle<io::Result<()>>)> {
    let listener = TcpListener::bind(address.into()).await?;
    let address = listener.local_addr()?;
    let accepting = tokio::spawn(async move {
        let mut serving = JoinSet::new();
        loop {
            let (mut client, _) = listener.accept().await?;
            serving.spawn(async move {
                client.write_u8(name).await?;
                pending::<io::Result<()>>().await
            });
        }
    });
    Ok((Upstream::At(address), AbortOnDropHandle::new(accepting)))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_connection_waits_for_its_upstream_and_keeps_it_when_later_ones_go_elsewhere() -> io::Result<()> {
    let ((former, first), (next, _second)) = (answering((Ipv4Addr::LOCALHOST, 0), 1).await?, answering((Ipv4Addr::LOCALHOST, 0), 2).await?);
    let forwarded = Forwarded::new(Upstream::Awaited, PATIENCE).await?;
    let mut early = TcpStream::connect(forwarded.address).await?;
    assert!(timeout(Duration::from_millis(100), early.read_u8()).await.is_err(), "nothing answers before there is an upstream");
    forwarded.upstream.send_replace(former);
    assert_eq!(early.read_u8().await?, 1);
    forwarded.upstream.send_replace(next);
    assert_eq!(TcpStream::connect(forwarded.address).await?.read_u8().await?, 2);
    assert!(timeout(Duration::from_millis(100), early.read_u8()).await.is_err(), "the earlier connection stays open");
    drop(first);
    assert_eq!(timeout(PATIENCE, early.read_u8()).await?.map_err(|error| error.kind()), Err(io::ErrorKind::UnexpectedEof), "it ends with its own upstream");
    Ok(())
}

#[tokio::test]
async fn waiting_connections_end_at_once_when_their_upstream_is_gone() -> io::Result<()> {
    for former in [Upstream::Awaited, Upstream::At(closed().await?)] {
        let forwarded = Forwarded::new(former, PATIENCE).await?;
        let mut client = TcpStream::connect(forwarded.address).await?;
        assert!(timeout(Duration::from_millis(100), client.read_u8()).await.is_err(), "{former:?} can still answer");
        forwarded.upstream.send_replace(Upstream::Gone);
        assert_eq!(timeout(PATIENCE / 2, client.read_u8()).await?.map_err(|error| error.kind()), Err(io::ErrorKind::UnexpectedEof), "{former:?}");
    }
    Ok(())
}

#[tokio::test]
async fn an_upstream_nobody_can_change_any_more_serves_on_and_an_awaited_one_never_comes() -> io::Result<()> {
    let (last, _answering) = answering((Ipv4Addr::LOCALHOST, 0), 1).await?;
    let Forwarded { address, upstream, _serving } = Forwarded::new(last, PATIENCE).await?;
    drop(upstream);
    assert_eq!(TcpStream::connect(address).await?.read_u8().await?, 1);

    let Forwarded { address, upstream, _serving } = Forwarded::new(Upstream::Awaited, PATIENCE).await?;
    let mut client = TcpStream::connect(address).await?;
    drop(upstream);
    assert_eq!(timeout(PATIENCE / 2, client.read_u8()).await?.map_err(|error| error.kind()), Err(io::ErrorKind::UnexpectedEof));
    Ok(())
}

#[tokio::test]
async fn connections_share_the_wait_for_an_upstream_that_refuses_them() -> io::Result<()> {
    let address = closed().await?;
    let forwarded = Forwarded::new(Upstream::At(address), SHORT).await?;
    let (waited, waited_again) = (forwarded.refusal().await?, forwarded.refusal().await?);
    assert!(waited >= SHORT && waited_again < SHORT, "the first waited {waited:?} and the second {waited_again:?}");

    let (_, _answering) = answering(address, 1).await?;
    assert_eq!(TcpStream::connect(forwarded.address).await?.read_u8().await?, 1, "the address answers again");
    Ok(())
}

#[tokio::test]
async fn a_program_that_starts_is_awaited_whatever_was_refused_before() -> io::Result<()> {
    let address = closed().await?;
    let forwarded = Forwarded::new(Upstream::At(address), SHORT).await?;
    forwarded.refusal().await?;
    sleep(SHORT).await;
    assert_eq!(forwarded.answer_of_late(address, 1).await?, 1, "nobody has tried this address for a while");
    forwarded.refusal().await?;
    forwarded.upstream.send_replace(Upstream::At(address));
    assert_eq!(forwarded.answer_of_late(address, 2).await?, 2, "an address that is announced again starts with a wait of its own");
    Ok(())
}

#[rstest]
#[case::ipv4(Ipv4Addr::LOCALHOST)]
#[case::ipv6(Ipv6Addr::LOCALHOST)]
#[tokio::test]
async fn a_port_of_this_machine_leads_to_a_program_on_either_loopback_address(#[case] loopback: impl Into<IpAddr>) -> io::Result<()> {
    let address = TcpListener::bind((loopback.into(), 0)).await?.local_addr()?;
    let forwarded = Forwarded::new(NonZero::new(address.port()).map_or(Upstream::Gone, Upstream::Local), PATIENCE).await?;
    assert_eq!(forwarded.answer_of_late(address, 1).await?, 1, "a program that listens at {address} alone");
    Ok(())
}
