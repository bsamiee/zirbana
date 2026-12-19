use core::assert_matches;
use core::net::{Ipv4Addr, Ipv6Addr};
use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::path::PathBuf;

use futures::{StreamExt, TryStreamExt, stream};
use rstest::rstest;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::time::{self, Instant};
use zirbana_document::{Os, Ready, SYSTEM, Scope};
use zirbana_supervisor::{Call, Endpoint, SupervisorError, answered};

use crate::support::daemon;

const NAME: &str = "zirbana.zirbana-trial-ready.local.web";

fn probe(ready: &Value) -> io::Result<Ready<NonZero<u16>>> {
    let daemon = daemon(Os::Linux, "zirbana-trial-ready", &json!([{ "id": "daemon:web", "command": ["/bin/sleep", "600"], "keep": { "ready": ready } }]))?;
    daemon.keep.ready.ok_or_else(|| io::Error::other("the row states a probe"))
}

async fn tried(ready: &Ready<NonZero<u16>>) -> Result<(), SupervisorError> { answered(Endpoint::Here(SYSTEM), Scope::User, NAME, ready).await }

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
        Err(SupervisorError::Missed { name, within, source: SupervisorError::Connect { call: Call::Probe { port: probed }, source: _ } })
            if name == NAME && *within == Duration::from_secs(1) && probed.get() == port,
        "the daemon, its port, and its one second"
    );
    assert!(started.elapsed() >= Duration::from_secs(1), "the probe is tried until `within` ends: {:?}", started.elapsed());
    Ok(())
}

async fn http(answer: &str) -> io::Result<Result<(), SupervisorError>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let ready = probe(&json!({ "http": format!(":{}/health", listener.local_addr()?.port()), "within": "1s" }))?;
    let serving = stream::repeat(()).then(|()| listener.accept()).try_for_each(async |(stream, _)| {
        let mut reader = BufReader::new(stream);
        stream::try_unfold(&mut reader, async |request| {
            let mut line = String::new();
            io::Result::Ok((request.read_line(&mut line).await? > 2).then_some(((), request)))
        })
        .try_collect::<()>()
        .await?;
        reader.get_mut().write_all(answer.as_bytes()).await?;
        reader.get_mut().shutdown().await
    });
    tokio::select! {
        outcome = tried(&ready) => Ok(outcome),
        served = serving => served.map(Ok),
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
        Err(SupervisorError::Missed { name: _, within, source: SupervisorError::Answered { call: Call::Probe { port: _ }, status, body: _ } })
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
    tokio::select! {
        outcome = tried(&ready) => {
            assert_matches!(outcome, Ok(()), "the listener bound after the first try");
        Ok(())
        },
        held = late => held,
    }
}

#[tokio::test]
async fn http_probe_of_a_listener_that_never_answers_stalls_once_within_ends() -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let ready = probe(&json!({ "http": format!(":{}/health", listener.local_addr()?.port()), "within": "2s" }))?;
    let accepted = stream::repeat(()).then(|()| listener.accept()).map_ok(|(socket, _)| socket).try_collect::<Vec<_>>();
    tokio::select! {
        outcome = tried(&ready) => {
            assert_matches!(
                &outcome,
                Err(SupervisorError::Missed { name: _, within, source: SupervisorError::Stalled { call: Call::Probe { port: _ }, within: _ } }) if *within == Duration::from_secs(2),
                "a try that holds its connection open with no answer ends at `within`"
            );
            Ok(())
        },
        held = accepted => held.map(drop),
    }
}

#[tokio::test]
async fn exec_probe_slower_than_a_second_passes() -> io::Result<()> {
    let sleep = std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .map(|folder: PathBuf| folder.join("sleep"))
        .find(|program| program.is_file())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "sleep was not installed in the test runner's PATH"))?;
    assert_matches!(tried(&probe(&json!({ "exec": [sleep, "2"], "within": "5s" }))?).await, Ok(()), "a try runs for what remains of `within`, not a second");
    Ok(())
}

#[tokio::test]
async fn exec_probe_that_exits_1_fails_naming_its_command() -> io::Result<()> {
    let words = ["/bin/sh", "-c", "exit 1"];
    let outcome = tried(&probe(&json!({ "exec": words, "within": "1s" }))?).await;
    assert_matches!(
        &outcome,
        Err(SupervisorError::Missed { name: _, within, source: SupervisorError::Exited { command, status: 1, said: _ } })
            if *within == Duration::from_secs(1) && command.ends_with(&format!("{:?}", std::process::Command::new(words[0]).args(&words[1..]))),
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
