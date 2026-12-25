use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::future::pending;
use core::time::Duration;
use std::collections::BTreeMap;
use std::env;
use std::io::{self, ErrorKind};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::{Stdio, id};

use futures::future::join_all;
use rstest::rstest;
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use tempfile::TempDir;
use tokio::net::{UnixDatagram, UnixListener};
use tokio::process::Command;
use tokio::time::{Instant, sleep, timeout};
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::server::{Policy, Stop, report_ready};
use zirbana_leases::{LeaseError, LeaseKey, LeaseState};

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(30);
const POLICY: Policy = Policy { grace: Duration::ZERO, idle: Some(Duration::from_millis(1)), connection_timeout: Some(DEADLINE), .. };
const ROLE: &str = "LEASE_ROLE";
const SERVER: &str = "server";
const EVENTS: &str = "events";

fn endpoint(folder: &Path) -> Endpoint { Endpoint { socket: folder.join("leases.sock"), socket_lock: folder.join("leases.sock.lock"), session_lock: folder.join("leases.lock") } }

fn running(pid: Option<u32>) -> Result<Pid, Box<dyn Error>> { Ok(pid.and_then(|pid| Pid::from_raw(pid.cast_signed())).ok_or("the process was never started")?) }

fn acting(case: &str, role: &str, folder: &Path) -> io::Result<Command> {
    let mut command = Command::new(env::current_exe()?);
    command.args(["--exact", case]).env(ROLE, role).current_dir(folder).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    Ok(command)
}

async fn tell(event: &str) -> io::Result<()> { UnixDatagram::unbound()?.send_to(event.as_bytes(), EVENTS).await.map(drop) }

async fn heard(events: &UnixDatagram) -> Result<String, Box<dyn Error>> {
    let mut event = Vec::with_capacity(64);
    events.recv_buf(&mut event).await?;
    Ok(String::from_utf8(event)?)
}

async fn act(role: &str) -> Result<(), Box<dyn Error>> {
    let endpoint = endpoint(Path::new("."));
    if role == SERVER {
        let listener = endpoint.claim()?.bind()?;
        report_ready(io::stderr(), Ok(()))?;
        let (outcome, locks) = listener.serve(POLICY, async |key: &LeaseKey| tell(&format!("cleaned {key}")).await, pending()).await;
        outcome.stop?;
        drop(locks?);
        return Ok(());
    }
    let _held = endpoint.hold_or_start(&LeaseKey::try_new(role)?, DEADLINE, async |_| Err(ErrorKind::AlreadyExists.into())).await?;
    tell("held").await?;
    pending().await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn one_server_serves_all_its_callers_and_cleans_up_after_a_killed_one_until_it_is_killed_itself() -> Result<(), Box<dyn Error>> {
    const CASE: &str = "endpoint::one_server_serves_all_its_callers_and_cleans_up_after_a_killed_one_until_it_is_killed_itself";
    if let Ok(role) = env::var(ROLE) {
        return act(&role).await;
    }
    let folder = TempDir::new()?;
    let (endpoint, events, servers) = (endpoint(folder.path()), UnixDatagram::bind(folder.path().join(EVENTS))?, RefCell::new(Vec::new()));
    let hold = async |key: &str| {
        let start = async |report: OwnedFd| {
            let server = acting(CASE, SERVER, folder.path())?.stderr(report).spawn()?;
            servers.borrow_mut().push(server.id());
            Ok(server)
        };
        endpoint.hold_or_start(&LeaseKey::try_new(key)?, DEADLINE, start).await
    };
    let standing = |keys: &[&str]| keys.iter().map(|key| Ok((LeaseKey::try_new(key)?, LeaseState::Held { holders: 1, expires_in_ms: None }))).collect::<Result<BTreeMap<_, _>, LeaseError>>();
    let work = async {
        assert_matches!(hold(&"long".repeat(1 << 20)).await, Err(LeaseError::Admission(_)));
        let mut callers = join_all(["catalog", "ledger", "search"].map(&hold)).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        assert_eq!(servers.borrow().len(), 2, "callers that start at once share one server, and a refused start leaves none");

        let mut holder = acting(CASE, "holder", folder.path())?.kill_on_drop(true).spawn()?;
        assert_eq!(heard(&events).await?, "held");
        holder.kill().await?;
        assert_eq!(heard(&events).await?, "cleaned holder");
        let mut observer = endpoint.connect().await?.ok_or("the server left its callers")?;
        assert_eq!(observer.status().await?.leases, standing(&["catalog", "ledger", "search"])?);

        kill_process(running(servers.borrow().last().copied().flatten())?, Signal::KILL)?;
        for caller in &mut callers {
            assert_matches!(caller.closed().await, LeaseError::Closed);
        }
        let leases = hold("jobs").await?.status().await?.leases;
        assert_eq!((servers.borrow().len(), leases), (3, standing(&["jobs"])?), "a server takes the place of a killed one");
        assert_eq!(heard(&events).await?, "cleaned jobs");
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(DEADLINE, work).await?
}

#[rstest]
#[case::refuses(
    r#"echo '{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"no space"}}'"#,
    |error: &LeaseError| matches!(error, LeaseError::Refused(refusal) if refusal.message == "no space")
)]
#[case::ends_without_a_word("exit 1", |error: &LeaseError| matches!(error, LeaseError::Start(source) if source.to_string().contains("exit status: 1")))]
#[case::is_ready_beside_another_listener(
    r#"echo '{"jsonrpc":"2.0","id":null,"result":"listening"}'"#,
    |error: &LeaseError| matches!(error, LeaseError::Peer { actual, .. } if *actual == Some(id()))
)]
#[tokio::test]
async fn a_failed_start_names_its_reason_and_leaves_no_process_where_the_server(#[case] script: &str, #[case] is_reason: fn(&LeaseError) -> bool) -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let endpoint = endpoint(folder.path());
    let (mut listener, mut started) = (None, None);
    let start = async |report: OwnedFd| {
        listener = Some(UnixListener::bind(&endpoint.socket)?);
        let server = Command::new("sh").args(["-c", &format!("{script}; exec sleep 60")]).stdout(report).stderr(Stdio::null()).spawn()?;
        started = server.id();
        Ok(server)
    };
    let refused = endpoint.hold_or_start(&LeaseKey::try_new("catalog")?, DEADLINE, start).await;
    assert!(refused.as_ref().is_err_and(is_reason), "{refused:?}");
    assert_eq!(test_kill_process(running(started)?), Err(Errno::SRCH), "the process that failed to serve still runs");
    drop(listener);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_idle_server_stays_for_a_client_on_its_way_and_keeps_its_place_until_it_is_gone() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let endpoint = endpoint(folder.path());
    let listener = endpoint.claim()?.bind()?;
    let coming = Lock::acquire(&endpoint.socket_lock, Access::Shared)?;
    let serving = listener.serve(POLICY, async |_: &LeaseKey| Ok::<_, io::Error>(()), pending());
    let calling = async {
        sleep(DEADLINE).await;
        let mut client = endpoint.connect().await?.ok_or("the server left before its client came")?;
        client.hold(&LeaseKey::try_new("catalog")?, None).await?;
        drop(coming);
        sleep(DEADLINE).await;
        Ok::<_, Box<dyn Error>>(client.ping().await?)
    };
    let ((outcome, locks), called) = timeout(DEADLINE * 4, async { tokio::join!(serving, calling) }).await?;
    called?;
    assert_eq!(outcome.stop?, Stop::Idle);
    assert_matches!(endpoint.try_reclaim(), Ok(None), "the stopped server still owns its endpoint");
    drop(locks?);
    assert!(!fs_err::exists(&endpoint.socket)?, "a stopped server takes its socket with it");
    assert_matches!(endpoint.try_reclaim(), Ok(Some(_)));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_caller_waits_out_a_stopping_server_up_to_its_own_deadline_and_starts_the_next() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let (endpoint, key) = (endpoint(folder.path()), LeaseKey::try_new("catalog")?);
    let (stopping, called) = (endpoint.claim()?, Instant::now());
    let start = async |_: OwnedFd| Err(io::Error::from(ErrorKind::QuotaExceeded));
    assert_matches!(endpoint.hold_or_start(&key, DEADLINE, start).await, Err(LeaseError::Timeout { limit, .. }) if limit == DEADLINE);
    assert_eq!(called.elapsed(), DEADLINE);
    let ending = async {
        sleep(DEADLINE / 2).await;
        drop(stopping);
    };
    let (started, ()) = tokio::join!(endpoint.hold_or_start(&key, DEADLINE, start), ending);
    assert_matches!(started, Err(LeaseError::Start(source)) if source.kind() == ErrorKind::QuotaExceeded);
    Ok(())
}

#[tokio::test]
async fn a_key_names_the_process_that_called_the_parent() -> Result<(), Box<dyn Error>> {
    if let Ok(caller) = env::var(ROLE) {
        let named = LeaseKey::of_caller()?;
        assert!(named.as_ref().starts_with(&format!("{caller}-")), "{named} called, expected {caller}");
        return Ok(());
    }
    let mut command = Command::new("sh");
    command.args(["-c", r#""$@"; exit $?"#, "sh"]).arg(env::current_exe()?).args(["--exact", "endpoint::a_key_names_the_process_that_called_the_parent"]);
    let called = command.env(ROLE, LeaseKey::of_this_process()?.to_string()).kill_on_drop(true).output().await?;
    assert!(called.status.success(), "{}", String::from_utf8_lossy(&called.stdout));
    Ok(())
}
