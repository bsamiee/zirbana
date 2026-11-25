//! A daemon's probe, which the engine tries itself once it loaded the daemon (decisions 223 and 225), against listeners of the case's own on
//! this computer's loopback, `127.0.0.1` and `[::1]` (decision 459): `{ tcp }` passes on a connection accepted, `{ http }` on an answer below
//! 400 with no redirect followed, and `{ exec }` on a command that exits 0, each tried again at the start of each second until `within` ends,
//! and `notify`, which systemd awaits itself, waits for nothing.

use core::assert_matches;
use core::net::{Ipv4Addr, Ipv6Addr};
use core::time::Duration;
use std::io;

use rstest::rstest;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::TcpListener;
use tokio::time::{self, Instant};
use zirbana_document::Scope;
use zirbana_drivers::supervisor::{JobError, Missed, On, answered};
use zirbana_types::{Os, Ready};

use crate::support::daemon;

/// The name every case probes under.
const NAME: &str = "zirbana.zirbana-trial-ready.local.web";

/// The probe a daemon of `local` states as `ready`, decoded and resolved as a writer's row is.
fn probe(ready: &Value) -> io::Result<Ready> {
    let daemon = daemon(Os::Linux, "zirbana-trial-ready", &json!([{ "id": "daemon:web", "command": ["/bin/sleep", "600"], "keep": { "ready": ready } }]))?;
    daemon.keep.ready.ok_or_else(|| io::Error::other("the row states a probe"))
}

/// The probe tried as a user-scope daemon's of this computer.
async fn tried(ready: &Ready) -> Result<(), JobError> { answered(On::Here, Os::Macos, Scope::User, NAME, ready).await }

/// A port of `127.0.0.1` nothing listens on: one the system drew for a listener since dropped.
async fn unheld() -> io::Result<u16> { Ok(TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?.local_addr()?.port()) }

/// Decision 223: `{ tcp }` passes on a connection accepted, which a bound listener's queue gives with no `accept`.
#[tokio::test]
async fn tcp_probe_passes_on_a_connection_accepted() -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let ready = probe(&json!({ "tcp": listener.local_addr()?.port(), "within": "5s" }))?;
    assert_matches!(tried(&ready).await, Ok(()), "a listener holds the port");
    Ok(())
}

/// Decision 459: a daemon that binds `[::1]` alone, as Node's `listen(port, 'localhost')` does on a Mac, passes as one bound to `127.0.0.1`.
#[tokio::test]
async fn tcp_probe_passes_on_a_listener_of_ipv6_loopback_alone() -> io::Result<()> {
    let listener = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await?;
    let ready = probe(&json!({ "tcp": listener.local_addr()?.port(), "within": "3s" }))?;
    assert_matches!(tried(&ready).await, Ok(()), "a listener of `[::1]` holds the port");
    Ok(())
}

/// Decisions 223 and 225: a probe that never passes fails once `within` ends and no sooner, naming the daemon, its port, and its time.
#[tokio::test]
async fn tcp_probe_of_a_port_nothing_holds_fails_once_within_ends() -> io::Result<()> {
    let port = unheld().await?;
    let (ready, started) = (probe(&json!({ "tcp": port, "within": "1s" }))?, Instant::now());
    let outcome = tried(&ready).await;
    assert_matches!(
        &outcome,
        Err(JobError::Unready { name, within: 1, source: Missed::Unanswered { port: probed, source: _ } }) if name == NAME && probed.get() == port,
        "the daemon, its port, and its one second"
    );
    assert!(started.elapsed() >= Duration::from_secs(1), "the probe is tried until `within` ends: {:?}", started.elapsed());
    Ok(())
}

/// A listener on `127.0.0.1` that answers each request with `answer`, and the probe of `{ http }` against it within a second.
async fn http(answer: &str) -> io::Result<Result<(), JobError>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let ready = probe(&json!({ "http": format!(":{}/health", listener.local_addr()?.port()), "within": "1s" }))?;
    // Each connection is answered with `answer` once its request's head is read, and the listener never ends.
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

/// Decision 223: `{ http }` passes on an answer below 400, a redirect among them and not followed.
#[rstest]
#[case::no_content("HTTP/1.1 204 No Content\r\n\r\n")]
#[case::redirect_not_followed("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\n\r\n")]
#[tokio::test]
async fn http_probe_passes_below_400(#[case] answer: &str) -> io::Result<()> {
    assert_matches!(http(answer).await?, Ok(()), "{answer:?}");
    Ok(())
}

/// Decision 225: `{ http }` fails naming an answer at or past 400.
#[rstest]
#[case::bad_request("HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n", 400)]
#[case::unavailable("HTTP/1.1 503 Service Unavailable\r\nRetry-After: 600\r\nContent-Length: 0\r\n\r\n", 503)]
#[tokio::test]
async fn http_probe_names_an_answer_at_or_past_400(#[case] answer: &str, #[case] refused: u16) -> io::Result<()> {
    let outcome = http(answer).await?;
    assert_matches!(&outcome, Err(JobError::Unready { name: _, within: 1, source: Missed::Answered { port: _, status } }) if status.as_u16() == refused, "{outcome:?}");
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
        outcome = tried(&ready) => outcome,
        held = late => return held,
    };
    assert_matches!(outcome, Ok(()), "the listener bound after the first try");
    Ok(())
}

/// Decision 225: a try that gets no answer ends at its second, and the next starts at the start of the next second, so a listener that never
/// answers takes a try each second of `within`, where a wait of a second after each try would take one each two.
#[tokio::test]
async fn http_probe_of_a_listener_that_never_answers_is_tried_each_second() -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let ready = probe(&json!({ "http": format!(":{}/health", listener.local_addr()?.port()), "within": "4s" }))?;
    let mut held = Vec::new();
    let outcome = tokio::select! {
        outcome = tried(&ready) => outcome,
        accepted = async { loop { held.push(listener.accept().await?.0) } } => return accepted,
    };
    assert_matches!(outcome, Err(JobError::Unready { name: _, within: 4, source: Missed::Unanswered { port: _, source: _ } }), "no answer came");
    assert!(held.len() >= 4, "a try at each second of four: {} tries", held.len());
    Ok(())
}

/// The DESIGN 08.2 row 04 column of each supervisor reads `{ exec }` as probed by the engine: its command, found along the supervisor's `PATH`,
/// passes on exit 0.
#[tokio::test]
async fn exec_probe_passes_on_exit_0() -> io::Result<()> {
    assert_matches!(tried(&probe(&json!({ "exec": ["true"], "within": "3s" }))?).await, Ok(()));
    Ok(())
}

/// A command of `{ exec }` that exits otherwise fails once `within` ends, naming the command as it ran and its exit.
#[tokio::test]
async fn exec_probe_that_exits_1_fails_naming_its_command() -> io::Result<()> {
    let outcome = tried(&probe(&json!({ "exec": ["false"], "within": "1s" }))?).await;
    assert_matches!(
        &outcome,
        Err(JobError::Unready { name: _, within: 1, source: Missed::Command(JobError::Failed { command, output }) })
            if command == "env PATH=/usr/bin:/bin:/usr/sbin:/sbin false" && output.status.code() == Some(1),
        "{outcome:?}"
    );
    Ok(())
}

/// A daemon of `notify`, which systemd awaits itself, waits for nothing.
#[tokio::test]
async fn notify_waits_for_nothing() -> io::Result<()> {
    let (ready, started) = (probe(&json!("notify"))?, Instant::now());
    assert_matches!(tried(&ready).await, Ok(()));
    assert!(started.elapsed() < Duration::from_secs(1), "no try is made: {:?}", started.elapsed());
    Ok(())
}
