use core::assert_matches;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::num::NonZero;
use core::time::Duration;
use std::io::{self, ErrorKind};

use futures::FutureExt;
use futures::future::OptionFuture;
use nonempty_collections::nev;
use rstest::rstest;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::time::{self, Instant};
use zirbana_document::host::{SYSTEM, Scope};
use zirbana_document::process::{Http, HttpPath, Probe, Ready};
use zirbana_supervisor::endpoint::Endpoint;
use zirbana_supervisor::error::{Call, SupervisorError};
use zirbana_supervisor::probe::wait;

use super::{headers, request_head};

const NAME: &str = "zirbana.trial-ready.local.web";
const ENDPOINT: Endpoint<'static> = Endpoint::Here(SYSTEM);
const PATH: &str = "/service/health?deep=true";
const NO_CONTENT: &[u8] = b"HTTP/1.1 204 No Content\r\n\r\n";
const UNAVAILABLE: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 600\r\nContent-Length: 0\r\n\r\n";

async fn health_request(listener: &TcpListener) -> io::Result<BufReader<TcpStream>> {
    let mut peer = BufReader::new(listener.accept().await?.0);
    let head = request_head(&mut peer).await?;
    let authority = listener.local_addr()?.to_string();
    assert_eq!(head.first().map(String::as_str), Some("GET /service/health?deep=true HTTP/1.1"));
    assert_eq!(headers(&head, "host"), [authority.as_str()]);
    Ok(peer)
}

#[rstest]
#[case::ipv4(Ipv4Addr::LOCALHOST.into())]
#[case::ipv6(Ipv6Addr::LOCALHOST.into())]
#[tokio::test]
async fn tcp_readiness_connects_to_the_listening_loopback_address(#[case] address: IpAddr) -> Result<(), Box<dyn core::error::Error>> {
    let listener = TcpListener::bind((address, 0)).await?;
    let ready = Ready::Probe { probe: Probe::Tcp(listener.local_addr()?.port().try_into()?), within: "3s".parse()? };
    let (accepted, outcome) = time::timeout(Duration::from_secs(5), async { tokio::join!(listener.accept(), wait(ENDPOINT, Scope::User, NAME, &ready)) }).await?;
    outcome?;
    let (socket, _) = accepted?;
    assert_eq!(socket.local_addr()?, listener.local_addr()?);
    Ok(())
}

#[tokio::test]
async fn tcp_readiness_preserves_connection_refused_until_its_deadline() -> Result<(), Box<dyn core::error::Error>> {
    let v4 = TcpSocket::new_v4()?;
    v4.bind((Ipv4Addr::LOCALHOST, 0).into())?;
    let port = NonZero::try_from(v4.local_addr()?.port())?;
    let v6 = TcpSocket::new_v6()?;
    v6.bind((Ipv6Addr::LOCALHOST, port.get()).into())?;
    let within = "1s".parse()?;
    let ready = Ready::Probe { probe: Probe::Tcp(port), within };
    let started = Instant::now();
    let outcome = time::timeout(Duration::from_secs(3), wait(ENDPOINT, Scope::User, NAME, &ready)).await?;
    assert_matches!(
        outcome,
        Err(SupervisorError::Missed { name, within: elapsed, source })
            if name == NAME && elapsed == Duration::from(within) && matches!(source.as_ref(), SupervisorError::Connect { call: Call::Probe { port: attempted }, source }
                if *attempted == port && source.kind() == ErrorKind::ConnectionRefused)
    );
    assert!(started.elapsed() >= Duration::from(within));
    Ok(())
}

#[rstest]
#[case::no_content(&[NO_CONTENT])]
#[case::redirect_is_itself_ready(&[b"HTTP/1.1 302 Found\r\nLocation: /elsewhere\r\nContent-Length: 0\r\n\r\n".as_slice()])]
#[case::ready_after_an_observed_refusal(&[UNAVAILABLE, NO_CONTENT])]
#[tokio::test]
async fn http_readiness_follows_the_status_from_the_requested_endpoint(#[case] replies: &[&[u8]]) -> Result<(), Box<dyn core::error::Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let ready = Ready::Probe { probe: Probe::Http(Http { port: listener.local_addr()?.port().try_into()?, path: HttpPath::from_static(PATH) }), within: "3s".parse()? };
    let serving = async {
        for reply in replies {
            let mut peer = health_request(&listener).await?;
            peer.get_mut().write_all(reply).await?;
            peer.get_mut().shutdown().await?;
        }
        io::Result::Ok(())
    };
    let probing = async { wait(ENDPOINT, Scope::User, NAME, &ready).await.map_err(io::Error::other) };
    time::timeout(Duration::from_secs(5), async { tokio::try_join!(serving, probing) }).await??;
    Ok(())
}

#[rstest]
#[case::no_response(None)]
#[case::bad_request_before_a_stall(Some((b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n".as_slice(), 400)))]
#[case::service_unavailable_before_a_stall(Some((UNAVAILABLE, 503)))]
#[tokio::test]
async fn http_deadline_closes_the_stalled_request_and_preserves_the_last_response(#[case] first: Option<(&[u8], u16)>) -> Result<(), Box<dyn core::error::Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = NonZero::try_from(listener.local_addr()?.port())?;
    let within = "1s".parse()?;
    let ready = Ready::Probe { probe: Probe::Http(Http { port, path: HttpPath::from_static(PATH) }), within };
    let serving = async {
        OptionFuture::from(first.map(async |(reply, _)| {
            let mut peer = health_request(&listener).await?;
            peer.get_mut().write_all(reply).await?;
            peer.get_mut().shutdown().await
        }))
        .await
        .transpose()?;
        let mut stalled = health_request(&listener).await?;
        assert_eq!(stalled.read(&mut [0]).await?, 0, "the deadline closes the unanswered HTTP connection");
        io::Result::Ok(())
    };
    let started = Instant::now();
    let probing = async { io::Result::Ok(wait(ENDPOINT, Scope::User, NAME, &ready).await) };
    let (_, outcome) = time::timeout(Duration::from_secs(3), async { tokio::try_join!(serving, probing) }).await??;
    assert!(started.elapsed() >= Duration::from(within));
    let failure = outcome.err().ok_or_else(|| io::Error::other("an unanswered request passed readiness"))?;
    match first {
        None => assert_matches!(
            failure,
            SupervisorError::Missed { name, within: elapsed, source } if name == NAME && elapsed == Duration::from(within)
                && matches!(source.as_ref(), SupervisorError::Stalled { call: Call::Probe { port: attempted }, within: remaining } if *attempted == port && *remaining == elapsed)
        ),
        Some((_, received)) => assert_matches!(
            failure,
            SupervisorError::Missed { name, within: elapsed, source } if name == NAME && elapsed == Duration::from(within)
                && matches!(source.as_ref(), SupervisorError::Answered { call: Call::Probe { port: attempted }, status, .. } if *attempted == port && status.as_u16() == received)
        ),
    }
    Ok(())
}

#[tokio::test]
async fn an_exec_probe_can_use_more_than_one_second_of_its_deadline() -> Result<(), Box<dyn core::error::Error>> {
    let ready = Ready::Probe { probe: Probe::Exec(nev!["/bin/sleep".to_owned(), "2".to_owned()]), within: "5s".parse()? };
    wait(ENDPOINT, Scope::User, NAME, &ready).await?;
    Ok(())
}

#[tokio::test]
async fn an_exec_probe_preserves_the_failed_command_status_and_stderr() -> Result<(), Box<dyn core::error::Error>> {
    let words = ["/bin/sh", "-c", "printf '%s\\n' 'index is rebuilding' >&2; exit 17"];
    let command = format!("{:?}", std::process::Command::new(words[0]).args(&words[1..]));
    let within = "1s".parse()?;
    let ready = Ready::Probe { probe: Probe::Exec(nev![words[0].to_owned(), words[1].to_owned(), words[2].to_owned()]), within };
    let outcome = time::timeout(Duration::from_secs(3), wait(ENDPOINT, Scope::User, NAME, &ready)).await?;
    assert_matches!(
        outcome,
        Err(SupervisorError::Missed { name, within: elapsed, source }) if name == NAME && elapsed == Duration::from(within)
            && matches!(source.as_ref(), SupervisorError::Exited { command: failed, status: 17, said } if failed == &command && said == "index is rebuilding\n")
    );
    Ok(())
}

#[test]
fn notify_leaves_readiness_to_the_native_supervisor() {
    assert_matches!(wait(ENDPOINT, Scope::User, NAME, &Ready::Notify).now_or_never(), Some(Ok(())));
}
