#[cfg(target_os = "linux")]
use core::assert_matches;
use core::error::Error;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::num::NonZero;
use core::time::Duration;
use std::io::{self, ErrorKind};

use nonempty_collections::nev;
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpSocket};
#[cfg(target_os = "linux")]
use tokio::process::Command;
use tokio::time::{Instant, timeout};
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::readiness::{CheckError, wait};
use zirbana_service_manager::supervision::{Check, Scope};
use zirbana_service_manager::{Readiness, ServiceError};
use zirbana_terminal::process::{CommandError, ExitStatus};

// --- [FIXTURES] ------------------------------------------------------------------------

const NAME: &str = "example.web";

const WITHIN: Duration = Duration::from_millis(600);

const DEADLINE: Duration = Duration::from_secs(10);

const V4: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

const V6: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);

const REDIRECT: Reply = Reply::Ended("HTTP/1.1 302 Found\r\nLocation: /elsewhere\r\nContent-Length: 0\r\n\r\n");

const BAD_REQUEST: Reply = Reply::Ended("HTTP/1.1 400 Bad Request\r\nContent-Length: 9\r\n\r\nbad query");

const UNAVAILABLE: Reply = Reply::Ended("HTTP/1.1 503 Service Unavailable\r\nContent-Length: 18\r\n\r\nindex unavailable\n");

#[derive(Debug, Clone, Copy)]
enum Reply {
    Ended(&'static str),
    Held(&'static str),
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Ready,
    Refused,
    Stalled,
    BrokenOff,
    Unstatable,
    Answered(u16, String),
    Failed(ExitStatus, String),
}

impl TryFrom<Result<(), ServiceError>> for Verdict {
    type Error = ServiceError;

    fn try_from(outcome: Result<(), ServiceError>) -> Result<Self, ServiceError> {
        match outcome {
            Ok(()) => Ok(Self::Ready),
            Err(ServiceError::NotReady { service, check, within, source }) => match *source {
                CheckError::Connect(refused) if refused.kind() == ErrorKind::ConnectionRefused => Ok(Self::Refused),
                CheckError::Stalled => Ok(Self::Stalled),
                CheckError::Exchange(_) => Ok(Self::BrokenOff),
                CheckError::Request(_) => Ok(Self::Unstatable),
                CheckError::Answered { status, body } => Ok(Self::Answered(status.as_u16(), body)),
                CheckError::Machine(MachineError::Command { source: CommandError { status, stderr, .. }, .. }) => Ok(Self::Failed(status, stderr)),
                other => Err(ServiceError::NotReady { service, check, within, source: Box::new(other) }),
            },
            Err(other) => Err(other),
        }
    }
}

const fn ready(check: Check, within: Duration) -> Readiness { Readiness::Check { check, within, runner: Vec::new() } }

fn page(port: NonZero<u16>) -> Check { Check::Http { port, path: "/health?deep=true".to_owned() } }

async fn served(listener: &TcpListener, replies: &[Reply]) -> io::Result<()> {
    for reply in replies {
        let mut peer = BufReader::new(listener.accept().await?.0);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") && peer.read_line(&mut head).await? > 0 {}
        assert_eq!(head, format!("GET /health?deep=true HTTP/1.1\r\nhost: {}\r\n\r\n", listener.local_addr()?), "the check asks its page of the address it reached");
        let (Reply::Ended(text) | Reply::Held(text)) = reply;
        peer.write_all(text.as_bytes()).await?;
        if matches!(reply, Reply::Held(_)) {
            peer.read_to_end(&mut Vec::new()).await?;
        }
    }
    core::future::pending().await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::nobody_listens(None, Check::Tcp, &[], Verdict::Refused)]
#[case::ipv4_port(Some(V4), Check::Tcp, &[], Verdict::Ready)]
#[case::ipv6_port(Some(V6), Check::Tcp, &[], Verdict::Ready)]
#[case::redirect(Some(V6), page, &[REDIRECT], Verdict::Ready)]
#[case::refusals_before_success(Some(V4), page, &[BAD_REQUEST, UNAVAILABLE, REDIRECT], Verdict::Ready)]
#[case::silence(Some(V4), page, &[Reply::Held("")], Verdict::Stalled)]
#[case::silence_after_refusals(Some(V4), page, &[BAD_REQUEST, UNAVAILABLE, Reply::Held("")], Verdict::Answered(503, "index unavailable\n".to_owned()))]
#[case::refusal_that_never_ends(Some(V4), page, &[Reply::Held("HTTP/1.1 500 Internal Server Error\r\nContent-Length: 99\r\n\r\nindex"); 9], Verdict::Answered(500, "index".to_owned()))]
#[case::half_an_answer(Some(V4), page, &[Reply::Ended("HTTP/1.1 200"), Reply::Held("")], Verdict::BrokenOff)]
#[case::page_no_request_can_name(Some(V4), |port| Check::Http { port, path: "not a page".to_owned() }, &[], Verdict::Unstatable)]
#[tokio::test]
async fn a_port_is_ready_by_its_answer_and_reported_by_the_last_one(
    #[case] listening: Option<IpAddr>,
    #[case] check: fn(NonZero<u16>) -> Check,
    #[case] replies: &[Reply],
    #[case] want: Verdict,
) -> Result<(), Box<dyn Error>> {
    let (silent, silent_too) = (TcpSocket::new_v4()?, TcpSocket::new_v6()?);
    silent.bind((Ipv4Addr::LOCALHOST, 0).into())?;
    silent_too.bind((Ipv6Addr::LOCALHOST, silent.local_addr()?.port()).into())?;
    let listener = TcpListener::bind((listening.unwrap_or(V4), 0)).await?;
    let port = listening.map_or_else(|| silent.local_addr(), |_| listener.local_addr())?.port();
    let ready = ready(check(port.try_into()?), WITHIN);
    let started = Instant::now();
    let outcome = tokio::select! {
        biased;
        outcome = timeout(DEADLINE, wait(&Machine::Local, Scope::User, NAME, &ready)) => outcome?,
        ended = served(&listener, replies) => return Err(format!("the port closed: {ended:?}").into()),
    };
    let is_early = matches!(want, Verdict::Ready | Verdict::Unstatable);
    assert_eq!((Verdict::try_from(outcome)?, started.elapsed() < WITHIN), (want, is_early));
    Ok(())
}

#[rstest]
#[case::slow_success("sleep 0.3", 1, Verdict::Ready)]
#[case::stalled_after_a_failure(r#"test "$(wc -l < "$1")" -gt 1 && exec sleep 60; echo rebuilding >&2; exit 17"#, 2, Verdict::Failed(ExitStatus::Exited(17), "rebuilding\n".to_owned()))]
#[tokio::test]
async fn a_command_may_use_the_whole_deadline_and_is_reported_by_its_last_end(#[case] script: &str, #[case] runs: usize, #[case] want: Verdict) -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let started = folder.path().join("started");
    let words = nev!["/bin/sh".to_owned(), "-c".to_owned(), format!("echo >> \"$1\"; {script}"), "sh".to_owned(), started.to_str().ok_or("the folder is text")?.to_owned()];
    let outcome = timeout(DEADLINE, wait(&Machine::Local, Scope::User, NAME, &ready(Check::Command(words), WITHIN))).await?;
    assert_eq!((Verdict::try_from(outcome)?, fs_err::tokio::read(&started).await?.len()), (want, runs));
    Ok(())
}

#[tokio::test]
async fn http_readiness_asks_again_after_a_request_left_unanswered() -> Result<(), Box<dyn core::error::Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let ready = ready(Check::Http { port: listener.local_addr()?.port().try_into()?, path: PATH.to_owned() }, Duration::from_secs(2));
    let serving = async {
        let _unanswered = health_request(&listener).await?;
        health_request(&listener).await?.get_mut().write_all(NO_CONTENT).await
    };
    let (served, probed) = time::timeout(Duration::from_secs(5), async { tokio::join!(serving, wait(&Machine::Local, Scope::User, NAME, &ready)) }).await?;
    served?;
    Ok(probed?)
}

#[tokio::test]
async fn http_readiness_reaches_a_service_whose_port_another_program_holds_on_ipv6() -> Result<(), Box<dyn core::error::Error>> {
    let service = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = service.local_addr()?.port();
    let other = TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await?;
    let ready = ready(Check::Http { port: port.try_into()?, path: PATH.to_owned() }, Duration::from_secs(2));
    let serving = async {
        health_request(&other).await?.get_mut().write_all(UNAVAILABLE).await?;
        health_request(&service).await?.get_mut().write_all(NO_CONTENT).await
    };
    let (served, probed) = time::timeout(Duration::from_secs(5), async { tokio::join!(serving, wait(&Machine::Local, Scope::User, NAME, &ready)) }).await?;
    served?;
    Ok(probed?)
}

#[tokio::test]
async fn http_readiness_refuses_a_path_without_its_slash_before_anything_listens() -> Result<(), Box<dyn core::error::Error>> {
    let closed = TcpSocket::new_v4()?;
    closed.bind((Ipv4Addr::LOCALHOST, 0).into())?;
    let ready = ready(Check::Http { port: closed.local_addr()?.port().try_into()?, path: "health".to_owned() }, Duration::from_mins(1));
    let refused = time::timeout(Duration::from_secs(5), wait(&Machine::Local, Scope::User, NAME, &ready)).await?;
    assert_matches!(refused, Err(ServiceError::NotReady { source, .. }) if matches!(source.as_ref(), CheckError::Request(_)));
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_check_ends_with_the_process_its_unit_started() -> Result<(), Box<dyn Error>> {
    const PORT: &str = "SILENT_PORT";
    if let Ok(port) = std::env::var(PORT) {
        let ended = wait(&Machine::Local, Scope::User, NAME, &ready(page(port.parse()?), Duration::from_mins(1))).await;
        assert_matches!(ended, Err(ServiceError::NotReady { source, .. }) if matches!(source.as_ref(), CheckError::ProcessEnded));
        return Ok(());
    }
    let listener = TcpListener::bind((V4, 0)).await?;
    let mut main = Command::new("sleep").arg("60").kill_on_drop(true).spawn()?;
    let mut runner = Command::new(std::env::current_exe()?);
    runner.args(["--exact", "readiness::a_check_ends_with_the_process_its_unit_started"]).kill_on_drop(true);
    runner.env("MAINPID", main.id().ok_or("the process has no id")?.to_string()).env(PORT, listener.local_addr()?.port().to_string());
    let ending = async {
        let asked = listener.accept().await?;
        main.kill().await.map(|()| asked)
    };
    let (watching, asked) = timeout(DEADLINE, async { tokio::join!(runner.output(), ending) }).await?;
    let late = timeout(DEADLINE, runner.output()).await??;
    drop(asked?);
    for checked in [watching?, late] {
        assert!(checked.status.success(), "{}", String::from_utf8_lossy(&checked.stdout));
    }
    Ok(())
}
