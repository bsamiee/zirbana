use core::assert_matches;
use core::error::Error;
use core::future::pending;
use core::net::{Ipv4Addr, Ipv6Addr};
use core::num::NonZero;
use core::time::Duration;
use std::io::{self, ErrorKind};

use http::{Request, Response, header::CONTENT_TYPE};
use http_body_util::Empty;
use hyper::body::{Bytes, Incoming};
use hyper::{server::conn::http2, service::service_fn};
use hyper_util::rt::{TokioExecutor, TokioIo};
use nonempty_collections::nev;
use rstest::rstest;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpSocket};
#[cfg(target_os = "linux")]
use tokio::process::Command;
use tokio::time::{Instant, timeout};
use tonic::Code;
#[cfg(target_os = "linux")]
use zirbana_faults::child_process;
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::supervision::{Check, Scope};
use zirbana_service_manager::{CheckError, HealthError, Readiness, ServiceError, ServiceId};

// --- [VALUES] --------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_secs(1);
const DEADLINE: Duration = Duration::from_secs(10);

const PAGE: Option<&str> = Some("/health?deep=true");
const REDIRECT: &str = "HTTP/1.1 302 Found\r\nLocation: /elsewhere\r\nContent-Length: 0\r\n\r\n";
const REFUSAL: &str = "HTTP/1.1 400 Bad Request\r\nContent-Length: 9\r\n\r\nbad query";
const ENDLESS: &str = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 99\r\n\r\nindex";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn checked(check: Check, within: Duration) -> Result<(), CheckError<MachineError>> {
    let id = ServiceId::new("example.web".to_owned(), Scope::User);
    Readiness::Check { check, within, .. }.wait(&Machine::LOCAL, &id).await.map_err(|refused| match refused {
        ServiceError::NotReady { source, .. } => *source,
        other => CheckError::Reach(io::Error::other(other).into()),
    })
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn loopback() -> io::Result<(TcpSocket, TcpSocket)> {
    loop {
        let (first, second) = (TcpSocket::new_v6()?, TcpSocket::new_v4()?);
        first.bind((Ipv6Addr::LOCALHOST, 0).into())?;
        match second.bind((Ipv4Addr::LOCALHOST, first.local_addr()?.port()).into()) {
            Err(taken) if taken.kind() == ErrorKind::AddrInUse => (),
            bound => break bound.map(|()| (first, second)),
        }
    }
}

async fn served(socket: TcpSocket, replies: Option<&[&str]>) -> io::Result<()> {
    let address = socket.local_addr()?;
    let Some(replies) = replies else { return pending().await };
    let listener = socket.listen(16)?;
    for reply in replies {
        let mut peer = BufReader::new(listener.accept().await?.0);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") && peer.read_line(&mut head).await? > 0 {}
        assert_eq!(head, format!("GET /health?deep=true HTTP/1.1\r\nhost: {address}\r\n\r\n"), "the check asks its page of the address it reached");
        peer.write_all(reply.as_bytes()).await?;
        peer.read_to_end(&mut Vec::new()).await?;
    }
    pending().await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::ipv6_port(Some(&[][..]), None, None, None)]
#[case::redirect_after_refusals_and_silence(None, Some(&[REFUSAL, "", REDIRECT][..]), PAGE, None)]
#[case::beside_another_program_on_ipv6(Some(&[REFUSAL][..]), Some(&[REDIRECT][..]), PAGE, None)]
#[case::beside_a_silent_program_on_ipv6(Some(&[""][..]), Some(&[REFUSAL, REDIRECT][..]), PAGE, None)]
#[case::silence_after_refusals(None, Some(&[REFUSAL, ENDLESS][..]), PAGE, Some((503, "index")))]
#[tokio::test]
async fn a_port_is_ready_at_its_first_good_answer_and_reported_by_its_last(
    #[case] v6: Option<&[&str]>,
    #[case] v4: Option<&[&str]>,
    #[case] page: Option<&str>,
    #[case] refused: Option<(u16, &str)>,
) -> Result<(), Box<dyn Error>> {
    let (first, second) = loopback()?;
    let port = NonZero::try_from(first.local_addr()?.port())?;
    let check = page.map_or(Check::Tcp(port), |path| Check::Http { port, path: path.to_owned() });
    let started = Instant::now();
    let ended = tokio::select! {
        ended = timeout(DEADLINE, checked(check, WITHIN)) => ended?,
        Err(broken) = served(first, v6) => return Err(format!("the port closed: {broken}").into()),
        Err(broken) = served(second, v4) => return Err(format!("the port closed: {broken}").into()),
    };
    let is_early = started.elapsed() < WITHIN;
    let answered = if let Err(CheckError::Answered { status, body }) = &ended { Some((status.as_u16(), body.as_str())) } else { None };
    assert_eq!((ended.is_ok(), is_early, answered), (refused.is_none(), refused.is_none(), refused), "{ended:?}");
    Ok(())
}

#[tokio::test]
async fn a_grpc_server_that_stalls_after_a_refusal_is_reported_by_the_refusal() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let check = Check::Grpc { port: listener.local_addr()?.port().try_into()?, service: None };
    let refusing = service_fn(async |_: Request<Incoming>| Response::builder().header(CONTENT_TYPE, "application/grpc").header("grpc-status", Code::Unavailable as i32).body(Empty::<Bytes>::new()));
    let serving = async {
        let (peer, _) = listener.accept().await?;
        drop(http2::Builder::new(TokioExecutor::new()).serve_connection(TokioIo::new(peer), refusing).await);
        pending::<io::Result<()>>().await
    };
    let ended = tokio::select! {
        ended = checked(check, WITHIN) => ended,
        broken = serving => return Err(format!("the port closed: {broken:?}").into()),
    };
    assert_matches!(ended, Err(CheckError::Health(HealthError::Refused(status))) if status.code() == Code::Unavailable);
    Ok(())
}

#[tokio::test]
async fn a_command_may_use_the_whole_deadline() -> Result<(), CheckError<MachineError>> { checked(Check::Command(nev!["sleep".to_owned(), "0.6".to_owned()]), 2 * WITHIN).await }

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_check_ends_with_the_process_its_unit_started() -> Result<(), Box<dyn Error>> {
    let checking = async {
        let (main, listener) = (std::env::var("MAINPID")?, TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?);
        let check = Check::Http { port: listener.local_addr()?.port().try_into()?, path: "/".to_owned() };
        let ending = async {
            let asked = listener.accept().await;
            Command::new("kill").arg(main).status().await.and(asked)
        };
        let (ended, asked) = tokio::join!(checked(check, DEADLINE), ending);
        assert_matches!((ended, asked), (Err(CheckError::ProcessEnded), Ok(_)));
        Ok::<_, Box<dyn Error>>(())
    };
    let mut runner = child_process(checking).await?;
    let main = Command::new("sleep").arg("60").kill_on_drop(true).spawn()?;
    let ended = runner.env("MAINPID", main.id().ok_or("the main process has ended")?.to_string()).output().await?;
    assert!(ended.status.success(), "{ended:?}");
    Ok(())
}
