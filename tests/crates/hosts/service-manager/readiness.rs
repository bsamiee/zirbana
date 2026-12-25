#[cfg(target_os = "linux")]
use core::assert_matches;
use core::error::Error;
use core::future::pending;
use core::iter;
use core::net::{Ipv4Addr, Ipv6Addr};
use core::num::NonZero;
use core::time::Duration;
use std::io::{self, ErrorKind};

use nonempty_collections::nev;
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
#[cfg(target_os = "linux")]
use tokio::net::TcpListener;
use tokio::net::TcpSocket;
#[cfg(target_os = "linux")]
use tokio::process::Command;
use tokio::time::{Instant, timeout};
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::readiness::{CheckError, wait};
use zirbana_service_manager::supervision::{Check, Scope};
use zirbana_service_manager::{Readiness, ServiceError};
use zirbana_terminal::process::ExitStatus;

// --- [FIXTURES] ------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_secs(1);

const DEADLINE: Duration = Duration::from_secs(10);

const PAGE: Option<&str> = Some("/health?deep=true");

const REDIRECT: Reply = Reply::Ended("HTTP/1.1 302 Found\r\nLocation: /elsewhere\r\nContent-Length: 0\r\n\r\n");

const REFUSAL: Reply = Reply::Ended("HTTP/1.1 400 Bad Request\r\nContent-Length: 9\r\n\r\nbad query");

const ENDLESS: Reply = Reply::Held("HTTP/1.1 503 Service Unavailable\r\nContent-Length: 99\r\n\r\nindex");

#[derive(Debug, Clone, Copy)]
enum Reply {
    Ended(&'static str),
    Held(&'static str),
}

async fn checked(check: Check, within: Duration) -> Result<(), CheckError> {
    wait(&Machine::Local, Scope::User, "example.web", &Readiness::Check { check, within, runner: Vec::new() }).await.map_err(|refused| match refused {
        ServiceError::NotReady { source, .. } => *source,
        other => CheckError::Connect(io::Error::other(other)),
    })
}

fn loopback() -> io::Result<(TcpSocket, TcpSocket)> {
    let (first, second) = (TcpSocket::new_v6()?, TcpSocket::new_v4()?);
    first.bind((Ipv6Addr::LOCALHOST, 0).into())?;
    second.bind((Ipv4Addr::LOCALHOST, first.local_addr()?.port()).into())?;
    Ok((first, second))
}

async fn served(socket: TcpSocket, replies: Option<&[Reply]>) -> io::Result<()> {
    let address = socket.local_addr()?;
    let Some(replies) = replies else { return pending().await };
    let listener = socket.listen(16)?;
    for reply in replies {
        let mut peer = BufReader::new(listener.accept().await?.0);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") && peer.read_line(&mut head).await? > 0 {}
        assert_eq!(head, format!("GET /health?deep=true HTTP/1.1\r\nhost: {address}\r\n\r\n"), "the check asks its page of the address it reached");
        let (Reply::Ended(text) | Reply::Held(text)) = reply;
        peer.write_all(text.as_bytes()).await?;
        if matches!(reply, Reply::Held(_)) {
            peer.read_to_end(&mut Vec::new()).await?;
        }
    }
    pending().await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::ipv6_port(Some(&[][..]), None, None, Result::is_ok)]
#[case::ipv4_port(None, Some(&[][..]), None, Result::is_ok)]
#[case::redirect_after_refusals_and_silence(None, Some(&[REFUSAL, Reply::Held(""), REDIRECT][..]), PAGE, Result::is_ok)]
#[case::beside_another_program_on_ipv6(Some(&[REFUSAL][..]), Some(&[REDIRECT][..]), PAGE, Result::is_ok)]
#[case::beside_a_silent_program_on_ipv6(Some(&[Reply::Held("")][..]), Some(&[REFUSAL, REDIRECT][..]), PAGE, Result::is_ok)]
#[case::page_without_its_slash(None, None, Some("health"), |ended: &Result<(), CheckError>| matches!(ended, Err(CheckError::Request(_))))]
#[case::nobody_listens(None, None, PAGE, |ended: &Result<(), CheckError>| matches!(ended, Err(CheckError::Connect(refused)) if refused.kind() == ErrorKind::ConnectionRefused))]
#[case::silence(None, Some(&[][..]), PAGE, |ended: &Result<(), CheckError>| matches!(ended, Err(CheckError::Stalled)))]
#[case::silence_after_refusals(
    None,
    Some(&[REFUSAL, ENDLESS][..]),
    PAGE,
    |ended: &Result<(), CheckError>| matches!(ended, Err(CheckError::Answered { status, body }) if status.as_u16() == 503 && body == "index")
)]
#[tokio::test]
async fn a_port_is_ready_at_its_first_good_answer_and_reported_by_its_last(
    #[case] v6: Option<&[Reply]>,
    #[case] v4: Option<&[Reply]>,
    #[case] page: Option<&str>,
    #[case] is_told: fn(&Result<(), CheckError>) -> bool,
) -> Result<(), Box<dyn Error>> {
    let drawn = iter::repeat_with(loopback).find(|drawn| !matches!(drawn, Err(taken) if taken.kind() == ErrorKind::AddrInUse));
    let (first, second) = drawn.ok_or("a port is free")??;
    let port = NonZero::try_from(first.local_addr()?.port())?;
    let check = page.map_or(Check::Tcp(port), |path| Check::Http { port, path: path.to_owned() });
    let started = Instant::now();
    let ended = tokio::select! {
        ended = timeout(DEADLINE, checked(check, WITHIN)) => ended?,
        Err(broken) = served(first, v6) => return Err(format!("the port closed: {broken}").into()),
        Err(broken) = served(second, v4) => return Err(format!("the port closed: {broken}").into()),
    };
    let is_settled = matches!(ended, Ok(()) | Err(CheckError::Request(_)));
    assert!(is_told(&ended) && (started.elapsed() < WITHIN) == is_settled, "{ended:?} after {:?}", started.elapsed());
    Ok(())
}

#[rstest]
#[case::success_later_than_one_look("sleep 0.5", 1, Result::is_ok)]
#[case::stalled_after_a_failure(
    r#"test "$(wc -l < "$1")" -gt 1 && exec sleep 60; echo rebuilding >&2; exit 17"#,
    2,
    |ended: &Result<(), CheckError>| matches!(ended, Err(CheckError::Machine(MachineError::Command { source, .. })) if source.status == ExitStatus::Exited(17) && source.diagnostic == "rebuilding")
)]
#[tokio::test]
async fn a_command_may_use_the_whole_deadline_and_is_reported_by_its_last_end(
    #[case] script: &str,
    #[case] runs: usize,
    #[case] is_told: fn(&Result<(), CheckError>) -> bool,
) -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let started = folder.path().join("started");
    let words = nev!["/bin/sh".to_owned(), "-c".to_owned(), format!("echo >> \"$1\"; {script}"), "sh".to_owned(), started.to_str().ok_or("the folder is text")?.to_owned()];
    let ended = timeout(DEADLINE, checked(Check::Command(words), WITHIN)).await?;
    assert_eq!((is_told(&ended), fs_err::read(&started)?.len()), (true, runs), "{ended:?}");
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_check_ends_with_the_process_its_unit_started() -> Result<(), Box<dyn Error>> {
    const PORT: &str = "SILENT_PORT";
    if let Ok(port) = std::env::var(PORT) {
        assert_matches!(checked(Check::Http { port: port.parse()?, path: "/".to_owned() }, Duration::from_mins(1)).await, Err(CheckError::ProcessEnded));
        return Ok(());
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let mut main = Command::new("sleep").arg("60").kill_on_drop(true).spawn()?;
    let mut runner = Command::new(std::env::current_exe()?);
    runner.args(["--exact", "readiness::a_check_ends_with_the_process_its_unit_started"]).kill_on_drop(true);
    runner.env("MAINPID", main.id().ok_or("the process has no id")?.to_string()).env(PORT, listener.local_addr()?.port().to_string());
    let ending = async {
        let asked = listener.accept().await?;
        main.kill().await.map(|()| asked)
    };
    let (watching, asked) = timeout(DEADLINE, async { tokio::join!(runner.output(), ending) }).await?;
    let (watching, late, _asked) = (watching?, timeout(DEADLINE, runner.output()).await??, asked?);
    assert!(watching.status.success() && late.status.success(), "{watching:?}\n{late:?}");
    Ok(())
}
