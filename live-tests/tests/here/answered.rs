//! A daemon's probe, which the engine tries itself once it loaded the daemon (decisions 223 and 225), against listeners of the case's own on
//! `127.0.0.1`: `{ tcp }` passes on a connection accepted, `{ http }` on an answer below 400 with no redirect followed, each tried again each
//! second until `within` ends, and a daemon of no such probe waits for nothing.

use core::assert_matches;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::io;

use rstest::rstest;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::TcpListener;
use tokio::time::{self, Instant};
use zirbana_drivers::supervisor::{JobError, answered};
use zirbana_types::{Os, Ready};

use crate::support::daemon;

/// The probe a daemon of `local` states as `ready`, decoded and resolved as a writer's row is.
fn probe(ready: &Value) -> io::Result<Option<Ready>> {
    Ok(daemon(Os::Linux, "zirbana-trial-ready", &json!([{ "id": "daemon:web", "command": ["/bin/sleep", "600"], "keep": { "ready": ready } }]))?.keep.ready)
}

/// Answers each connection of `listener` with `answer` once it read a request's head, and never ends.
async fn serving(listener: &TcpListener, answer: &str) -> io::Result<()> {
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
}

/// A port of `127.0.0.1` nothing listens on: one the system drew for a listener since dropped.
async fn unheld() -> io::Result<u16> { Ok(TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?.local_addr()?.port()) }

/// Decision 223: `{ tcp }` passes on a connection accepted, which a bound listener's queue gives with no `accept`.
#[tokio::test]
async fn tcp_probe_passes_on_a_connection_accepted() -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let ready = probe(&json!({ "tcp": listener.local_addr()?.port(), "within": "5s" }))?;
    assert_matches!(answered("zirbana.zirbana-trial-ready.local.web", ready.as_ref()).await, Ok(()), "a listener holds the port");
    Ok(())
}

/// Decisions 223 and 225: a probe that never passes fails once `within` ends and no sooner, naming the daemon, its port, and its time.
#[tokio::test]
async fn tcp_probe_of_a_port_nothing_holds_fails_once_within_ends() -> io::Result<()> {
    let port = unheld().await?;
    let (ready, started) = (probe(&json!({ "tcp": port, "within": "1s" }))?, Instant::now());
    let outcome = answered("zirbana.zirbana-trial-ready.local.web", ready.as_ref()).await;
    assert_matches!(
        &outcome,
        Err(JobError::Unready { name, port: probed, within: 1, answer: None, source: Some(_) }) if name == "zirbana.zirbana-trial-ready.local.web" && probed.get() == port,
        "the daemon, its port, and its one second"
    );
    assert!(started.elapsed() >= Duration::from_secs(1), "the probe is tried until `within` ends: {:?}", started.elapsed());
    Ok(())
}

/// Decision 223: `{ http }` passes on an answer below 400, a redirect among them and not followed, and fails naming an answer at or past 400.
#[rstest]
#[case::no_content("HTTP/1.1 204 No Content\r\n\r\n", None)]
#[case::redirect_not_followed("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\n\r\n", None)]
#[case::bad_request("HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n", Some(400))]
#[case::unavailable("HTTP/1.1 503 Service Unavailable\r\nRetry-After: 600\r\nContent-Length: 0\r\n\r\n", Some(503))]
#[tokio::test]
async fn http_probe_passes_below_400_and_names_an_answer_at_or_past_it(#[case] answer: &str, #[case] refused: Option<u16>) -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let ready = probe(&json!({ "http": format!(":{}/health", listener.local_addr()?.port()), "within": "1s" }))?;
    let outcome = tokio::select! {
        outcome = answered("zirbana.zirbana-trial-ready.local.web", ready.as_ref()) => outcome,
        served = serving(&listener, answer) => return served,
    };
    assert_eq!(
        outcome.as_ref().err().map(|unready| matches!(unready, JobError::Unready { name: _, port: _, within: _, answer: Some(status), source: _ } if Some(status.as_u16()) == refused)),
        refused.map(|_| true),
        "{outcome:?}"
    );
    Ok(())
}

/// Decision 223: a probe is tried again each second, so a daemon that listens a moment after its load is ready.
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
        outcome = answered("zirbana.zirbana-trial-ready.local.web", ready.as_ref()) => outcome,
        held = late => return held,
    };
    assert_matches!(outcome, Ok(()), "the listener bound after the first try");
    Ok(())
}

/// Decision 225 names `{ tcp }` and `{ http }` alone: a daemon of no probe, of `notify`, which systemd awaits, or of `{ exec }` waits for nothing.
#[rstest]
#[case::notify(json!("notify"))]
#[case::exec(json!({ "exec": ["/bin/true"] }))]
#[tokio::test]
async fn daemon_of_no_port_probe_waits_for_nothing(#[case] ready: Value) -> io::Result<()> {
    let (ready, started) = (probe(&ready)?, Instant::now());
    assert_matches!(answered("zirbana.zirbana-trial-ready.local.web", ready.as_ref()).await, Ok(()));
    assert_matches!(answered("zirbana.zirbana-trial-ready.local.web", None).await, Ok(()));
    assert!(started.elapsed() < Duration::from_secs(1), "no try is made: {:?}", started.elapsed());
    Ok(())
}
