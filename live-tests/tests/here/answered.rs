use core::assert_matches;
use core::net::{Ipv4Addr, Ipv6Addr};
use core::num::NonZero;
use core::time::Duration;
use std::io;

use rstest::rstest;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::TcpListener;
use tokio::time::{self, Instant};
use zirbana_drivers::supervisor::{On, answered};
use zirbana_drivers::{At, Call, DriverError};
use zirbana_types::{Os, Ready, Scope};

use crate::support::daemon;

const NAME: &str = "zirbana.zirbana-trial-ready.local.web";

fn probe(ready: &Value) -> io::Result<Ready<NonZero<u16>>> {
    let daemon = daemon(Os::Linux, "zirbana-trial-ready", &json!([{ "id": "daemon:web", "command": ["/bin/sleep", "600"], "keep": { "ready": ready } }]))?;
    daemon.keep.ready.ok_or_else(|| io::Error::other("the row states a probe"))
}

async fn tried(ready: &Ready<NonZero<u16>>) -> Result<(), DriverError> { answered(On::Here(Os::Macos), Scope::User, NAME, ready).await }

async fn unheld() -> io::Result<u16> { Ok(TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?.local_addr()?.port()) }

#[tokio::test]
async fn tcp_probe_passes_on_a_connection_accepted() -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let ready = probe(&json!({ "tcp": listener.local_addr()?.port(), "within": "5s" }))?;
    assert_matches!(tried(&ready).await, Ok(()), "a listener holds the port");
    Ok(())
}

#[tokio::test]
async fn tcp_probe_passes_on_a_listener_of_ipv6_loopback_alone() -> io::Result<()> {
    let listener = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await?;
    let ready = probe(&json!({ "tcp": listener.local_addr()?.port(), "within": "3s" }))?;
    assert_matches!(tried(&ready).await, Ok(()), "a listener of `[::1]` holds the port");
    Ok(())
}

#[tokio::test]
async fn tcp_probe_of_a_port_nothing_holds_fails_once_within_ends() -> io::Result<()> {
    let port = unheld().await?;
    let (ready, started) = (probe(&json!({ "tcp": port, "within": "1s" }))?, Instant::now());
    let outcome = tried(&ready).await;
    assert_matches!(
        &outcome,
        Err(DriverError::Missed { name, within, source: DriverError::Connect { call: Call::Probe { port: probed }, source: _ } })
            if name == NAME && *within == Duration::from_secs(1) && probed.get() == port,
        "the daemon, its port, and its one second"
    );
    assert!(started.elapsed() >= Duration::from_secs(1), "the probe is tried until `within` ends: {:?}", started.elapsed());
    Ok(())
}

async fn http(answer: &str) -> io::Result<Result<(), DriverError>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let ready = probe(&json!({ "http": format!(":{}/health", listener.local_addr()?.port()), "within": "1s" }))?;
    let serving = async {
        loop {
            let (stream, _) = listener.accept().await?;
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            while stream.read_line(&mut line).await? > 2 {
                line.clear();
            }
            stream.get_mut().write_all(answer.as_bytes()).await?;
            stream.get_mut().shutdown().await?;
        }
    };
    tokio::select! {
        outcome = tried(&ready) => Ok(outcome),
        served = serving => served,
    }
}

#[rstest]
#[case::no_content("HTTP/1.1 204 No Content\r\n\r\n")]
#[case::redirect_not_followed("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\n\r\n")]
#[tokio::test]
async fn http_probe_passes_below_400(#[case] answer: &str) -> io::Result<()> {
    assert_matches!(http(answer).await?, Ok(()), "{answer:?}");
    Ok(())
}

#[rstest]
#[case::bad_request("HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n", 400)]
#[case::unavailable("HTTP/1.1 503 Service Unavailable\r\nRetry-After: 600\r\nContent-Length: 0\r\n\r\n", 503)]
#[tokio::test]
async fn http_probe_names_an_answer_at_or_past_400(#[case] answer: &str, #[case] refused: u16) -> io::Result<()> {
    let outcome = http(answer).await?;
    assert_matches!(
        &outcome,
        Err(DriverError::Missed { name: _, within, source: DriverError::Answered { call: Call::Probe { port: _ }, status, body: _ } })
            if *within == Duration::from_secs(1) && status.as_u16() == refused,
        "{outcome:?}"
    );
    Ok(())
}

#[tokio::test]
async fn probe_passes_once_a_late_listener_holds_the_port() -> io::Result<()> {
    let port = unheld().await?;
    let ready = probe(&json!({ "tcp": port, "within": "10s" }))?;
    let late = async {
        time::sleep(Duration::from_millis(1500)).await;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        time::sleep(Duration::from_secs(10)).await;
        drop(listener);
        io::Result::Ok(())
    };
    let outcome = tokio::select! {
        outcome = tried(&ready) => outcome,
        held = late => return held,
    };
    assert_matches!(outcome, Ok(()), "the listener bound after the first try");
    Ok(())
}

#[tokio::test]
async fn http_probe_of_a_listener_that_never_answers_stalls_once_within_ends() -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let ready = probe(&json!({ "http": format!(":{}/health", listener.local_addr()?.port()), "within": "2s" }))?;
    #[expect(clippy::collection_is_never_read, reason = "Each accepted connection is held open, unanswered, until the try ends")]
    let mut held = Vec::new();
    let outcome = tokio::select! {
        outcome = tried(&ready) => outcome,
        accepted = async { loop { held.push(listener.accept().await?.0) } } => return accepted,
    };
    assert_matches!(
        &outcome,
        Err(DriverError::Missed { name: _, within, source: DriverError::Stalled { call: Call::Probe { port: _ }, within: _ } }) if *within == Duration::from_secs(2),
        "a try that holds its connection open with no answer ends at `within`"
    );
    Ok(())
}

#[tokio::test]
async fn exec_probe_passes_on_exit_0() -> io::Result<()> {
    assert_matches!(tried(&probe(&json!({ "exec": ["true"], "within": "3s" }))?).await, Ok(()));
    Ok(())
}

#[tokio::test]
async fn exec_probe_slower_than_a_second_passes() -> io::Result<()> {
    assert_matches!(tried(&probe(&json!({ "exec": ["sleep", "2"], "within": "5s" }))?).await, Ok(()), "a try runs for what remains of `within`, not a second");
    Ok(())
}

#[tokio::test]
async fn exec_probe_that_exits_1_fails_naming_its_command() -> io::Result<()> {
    let outcome = tried(&probe(&json!({ "exec": ["false"], "within": "1s" }))?).await;
    assert_matches!(
        &outcome,
        Err(DriverError::Missed { name: _, within, source: DriverError::Exited { at: At::Here, command, status: 1, said: _ } })
            if *within == Duration::from_secs(1) && command == "env 'PATH=/usr/bin:/bin:/usr/sbin:/sbin' false",
        "{outcome:?}"
    );
    Ok(())
}

#[tokio::test]
async fn notify_waits_for_nothing() -> io::Result<()> {
    let (ready, started) = (probe(&json!("notify"))?, Instant::now());
    assert_matches!(tried(&ready).await, Ok(()));
    assert!(started.elapsed() < Duration::from_secs(1), "no try is made: {:?}", started.elapsed());
    Ok(())
}
