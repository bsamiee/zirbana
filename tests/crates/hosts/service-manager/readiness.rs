use core::assert_matches;
use core::mem::DropGuard;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::num::NonZero;
use core::time::Duration;
use std::io::{self, ErrorKind};

use futures::future::OptionFuture;
use futures::{TryStreamExt, stream};
use nonempty_collections::{IntoNonEmptyIterator, NonEmptyIterator, nev};
use rstest::rstest;
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
#[cfg(target_os = "linux")]
use tokio::process::Command;
use tokio::time::{self, Instant};
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::readiness::{CheckError, wait};
use zirbana_service_manager::supervision::{Check, Scope};
use zirbana_service_manager::{Readiness, ServiceError};
use zirbana_terminal::process::{CommandError, ExitStatus};

// --- [FIXTURES] ------------------------------------------------------------------------

const NAME: &str = "example.web";
const PATH: &str = "/service/health?deep=true";
const NO_CONTENT: &[u8] = b"HTTP/1.1 204 No Content\r\n\r\n";
const BAD_REQUEST: &[u8] = b"HTTP/1.1 400 Bad Request\r\nContent-Length: 9\r\n\r\nbad query";
const UNAVAILABLE: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 600\r\nContent-Length: 18\r\n\r\nindex unavailable\n";

const fn ready(check: Check, within: Duration) -> Readiness { Readiness::Check { check, within, runner: Vec::new() } }

async fn health_request(listener: &TcpListener) -> io::Result<BufReader<TcpStream>> {
    let mut peer = BufReader::new(listener.accept().await?.0);
    let head = stream::try_unfold((&mut peer).lines(), async |mut lines| {
        let line = lines.next_line().await?.ok_or(ErrorKind::UnexpectedEof)?;
        io::Result::Ok((!line.is_empty()).then_some((line, lines)))
    });
    let head = head.try_collect::<Vec<_>>().await?;
    assert_eq!(head, ["GET /service/health?deep=true HTTP/1.1".to_owned(), format!("host: {}", listener.local_addr()?)], "the check asks its own path of the address it dialled");
    Ok(peer)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::ipv4(Ipv4Addr::LOCALHOST.into())]
#[case::ipv6(Ipv6Addr::LOCALHOST.into())]
#[tokio::test]
async fn tcp_readiness_connects_to_the_listening_loopback_address(#[case] address: IpAddr) -> Result<(), Box<dyn core::error::Error>> {
    let listener = TcpListener::bind((address, 0)).await?;
    let ready = ready(Check::Tcp(listener.local_addr()?.port().try_into()?), Duration::from_secs(3));
    let (accepted, outcome) = time::timeout(Duration::from_secs(5), async { tokio::join!(listener.accept(), wait(&Machine::Local, Scope::User, NAME, &ready)) }).await?;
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
    drop((v4, v6));
    let within = Duration::from_secs(1);
    let ready = ready(Check::Tcp(port), within);
    let started = Instant::now();
    let outcome = time::timeout(Duration::from_secs(3), wait(&Machine::Local, Scope::User, NAME, &ready)).await?;
    assert_matches!(
        outcome,
        Err(ServiceError::NotReady { service, check: Check::Tcp(attempted), within: elapsed, source })
            if service == NAME && attempted == port && elapsed == within && matches!(source.as_ref(), CheckError::Connect(source) if source.kind() == ErrorKind::ConnectionRefused)
    );
    assert!(started.elapsed() >= within);
    Ok(())
}

#[rstest]
#[case::no_content(&[NO_CONTENT])]
#[case::redirect_is_itself_ready(&[b"HTTP/1.1 302 Found\r\nLocation: /elsewhere\r\nContent-Length: 0\r\n\r\n".as_slice()])]
#[case::ready_after_an_observed_refusal(&[UNAVAILABLE, NO_CONTENT])]
#[tokio::test]
async fn http_readiness_follows_the_status_from_the_requested_endpoint(#[case] replies: &[&[u8]]) -> Result<(), Box<dyn core::error::Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let ready = ready(Check::Http { port: listener.local_addr()?.port().try_into()?, path: PATH.to_owned() }, Duration::from_secs(3));
    let serving = async {
        for reply in replies {
            let mut peer = health_request(&listener).await?;
            peer.get_mut().write_all(reply).await?;
            peer.get_mut().shutdown().await?;
        }
        io::Result::Ok(())
    };
    let probing = wait(&Machine::Local, Scope::User, NAME, &ready);
    let (served, probed) = time::timeout(Duration::from_secs(5), async { tokio::join!(serving, probing) }).await?;
    served?;
    Ok(probed?)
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

#[rstest]
#[case::no_response(None)]
#[case::unavailable_after_bad_request(Some(([BAD_REQUEST, UNAVAILABLE], 503, "index unavailable\n")))]
#[tokio::test]
async fn http_deadline_closes_the_stalled_request_and_preserves_the_last_response(#[case] completed: Option<([&[u8]; 2], u16, &str)>) -> Result<(), Box<dyn core::error::Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = NonZero::try_from(listener.local_addr()?.port())?;
    let within = Duration::from_secs(1);
    let check = Check::Http { port, path: PATH.to_owned() };
    let ready = ready(check.clone(), within);
    let serving = async {
        OptionFuture::from(completed.map(async |(replies, _, _)| {
            for reply in replies {
                let mut peer = health_request(&listener).await?;
                peer.get_mut().write_all(reply).await?;
                peer.get_mut().shutdown().await?;
            }
            io::Result::Ok(())
        }))
        .await
        .transpose()?;
        let mut stalled = health_request(&listener).await?;
        assert_eq!(stalled.read(&mut [0]).await?, 0, "the deadline closes the unanswered HTTP connection");
        io::Result::Ok(())
    };
    let started = Instant::now();
    let (served, outcome) = time::timeout(Duration::from_secs(3), async { tokio::join!(serving, wait(&Machine::Local, Scope::User, NAME, &ready)) }).await?;
    served?;
    assert!(started.elapsed() >= within);
    let failure = outcome.err().ok_or_else(|| io::Error::other("an unanswered request passed readiness"))?;
    let ServiceError::NotReady { service, check: attempted, within: elapsed, source } = failure else { return Err(failure.into()) };
    assert_eq!((service.as_str(), attempted, elapsed), (NAME, check, within));
    match completed {
        None => assert_matches!(source.as_ref(), CheckError::Stalled),
        Some((_, received, diagnostic)) => assert_matches!(source.as_ref(), CheckError::Answered { status, body } if status.as_u16() == received && body == diagnostic),
    }
    Ok(())
}

#[tokio::test]
async fn an_exec_probe_can_use_more_than_one_second_of_its_deadline() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new()?;
    let receipt = home.path().join("ready receipt");
    let command = nev![
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        r#"sleep 2 && printf 'ready\n' > "$1""#.to_owned(),
        "sh".to_owned(),
        receipt.to_str().ok_or_else(|| io::Error::from(ErrorKind::InvalidData))?.to_owned(),
    ];
    let ready = ready(Check::Command(command), Duration::from_secs(5));
    wait(&Machine::Local, Scope::User, NAME, &ready).await?;
    assert_eq!(fs_err::tokio::read(&receipt).await?, b"ready\n");
    Ok(())
}

#[tokio::test]
async fn an_exec_probe_preserves_the_last_exit_and_reaps_its_stalled_retry() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new()?;
    let receipt = home.path().join("attempt");
    let script = home.path().join("ready probe.sh");
    fs_err::write(
        &script,
        r#"case "$(cat "$1" 2>/dev/null)" in
        '') printf '%s\n' first > "$1"; printf '%s\n' 'index is rebuilding' >&2; exit 17 ;;
        first) printf '%s\n' "$$" > "$1"; exec sleep 30 ;;
        *) exit 99 ;;
    esac"#,
    )?;
    let script_name = script.to_str().ok_or_else(|| io::Error::from(ErrorKind::InvalidData))?;
    let receipt_path = receipt.to_str().ok_or_else(|| io::Error::from(ErrorKind::InvalidData))?;
    let within = Duration::from_secs(1);
    let ready = ready(Check::Command(nev!["/bin/sh", script_name, receipt_path].into_nonempty_iter().map(str::to_owned).collect()), within);
    let outcome = time::timeout(Duration::from_secs(3), wait(&Machine::Local, Scope::User, NAME, &ready)).await;
    let pid = Pid::from_raw(fs_err::tokio::read_to_string(receipt).await?.trim().parse()?).ok_or_else(|| io::Error::from(ErrorKind::InvalidData))?;
    let cleanup = DropGuard::new(pid, |pid| {
        let _sent = kill_process(pid, Signal::KILL);
    });
    time::timeout(Duration::from_secs(3), async {
        loop {
            match test_kill_process(pid) {
                Err(Errno::SRCH) => break Ok(()),
                Err(failed) => break Err(failed),
                Ok(()) => time::sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await??;
    let _reaped = DropGuard::dismiss(cleanup);
    assert_matches!(
        outcome?,
        Err(ServiceError::NotReady { service, within: elapsed, source, .. }) if service == NAME && elapsed == within
            && matches!(source.as_ref(), CheckError::Machine(MachineError::Command { source: CommandError { command: failed, status: ExitStatus::Exited(17), diagnostic }, .. })
                if failed.contains("/bin/sh") && failed.contains(script_name) && diagnostic == "index is rebuilding")
    );
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_check_ends_with_the_process_its_unit_started() -> Result<(), Box<dyn core::error::Error>> {
    if std::env::var_os("MAINPID").is_some() {
        let closed = TcpSocket::new_v4()?;
        closed.bind((Ipv4Addr::LOCALHOST, 0).into())?;
        let ended = wait(&Machine::Local, Scope::User, NAME, &ready(Check::Tcp(closed.local_addr()?.port().try_into()?), Duration::from_mins(1))).await;
        assert_matches!(ended, Err(ServiceError::NotReady { source, .. }) if matches!(source.as_ref(), CheckError::ProcessEnded));
        return Ok(());
    }
    let mut main = Command::new("sleep").arg("60").kill_on_drop(true).spawn()?;
    let pid = main.id().ok_or("the process has no id")?.to_string();
    let mut runner = Command::new(std::env::current_exe()?);
    runner.args(["--exact", "readiness::a_check_ends_with_the_process_its_unit_started"]).env("MAINPID", pid).kill_on_drop(true);
    let ending = async {
        time::sleep(Duration::from_millis(300)).await;
        main.kill().await
    };
    let (checked, ended) = time::timeout(Duration::from_secs(10), async { tokio::join!(runner.output(), ending) }).await?;
    ended?;
    let checked = checked?;
    assert!(checked.status.success(), "{}", String::from_utf8_lossy(&checked.stdout));
    Ok(())
}
