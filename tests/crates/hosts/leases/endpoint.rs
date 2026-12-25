use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::error::Error;
use core::future::pending;
use core::time::Duration;
use std::env;
use std::io::{self, ErrorKind};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::{Stdio, id};

use futures::FutureExt;
use futures::future::join_all;
use rustix::io::Errno;
use rustix::process::{Pid, Signal, getpid, kill_process, test_kill_process};
use tempfile::TempDir;
use tokio::net::{UnixDatagram, UnixListener};
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::server::{Policy, Stop, report_ready};
use zirbana_leases::{LeaseError, LeaseKey};

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(30);
const POLICY: Policy = Policy { grace: Duration::ZERO, idle: Some(Duration::from_millis(1)), connection_timeout: Some(DEADLINE), .. };
const PROCESSES: &str = "endpoint::callers_share_one_server_that_cleans_up_after_a_killed_one_and_is_replaced_once_killed";
const ROLE: &str = "LEASE_ROLE";
const EVENTS: &str = "events";

fn endpoint(folder: &Path) -> Endpoint {
    let [socket, socket_lock, session_lock] = ["leases.sock", "leases.sock.lock", "leases.lock"].map(|name| folder.join(name));
    Endpoint { socket, socket_lock, session_lock }
}

fn pid(child: &Child) -> Option<Pid> { child.id().and_then(|id| Pid::from_raw(id.cast_signed())) }

fn acting(mut command: Command, role: &str, folder: &Path) -> Command {
    command.args(["--exact", PROCESSES]).env(ROLE, role).current_dir(folder);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    command
}

async fn act(role: &str) -> Result<(), Box<dyn Error>> {
    let endpoint = endpoint(Path::new("."));
    if role == "holder" {
        let _held = endpoint.hold_or_start(&LeaseKey::of_caller()?, DEADLINE, async |_| Err(ErrorKind::AlreadyExists.into())).await?;
        return Ok(kill_process(getpid(), Signal::KILL)?);
    }
    let listener = endpoint.claim()?.bind()?;
    report_ready(io::stderr(), Ok(()))?;
    let clean = async |key: &LeaseKey| UnixDatagram::unbound()?.send_to(key.as_ref().as_bytes(), EVENTS).await.map(drop);
    let (outcome, locks) = listener.serve(POLICY, clean, pending()).await;
    outcome.stop?;
    drop(locks?);
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn callers_share_one_server_that_cleans_up_after_a_killed_one_and_is_replaced_once_killed() -> Result<(), Box<dyn Error>> {
    if let Ok(role) = env::var(ROLE) {
        return act(&role).await;
    }
    let (folder, servers) = (TempDir::new()?, RefCell::new(Vec::new()));
    let (endpoint, events) = (endpoint(folder.path()), UnixDatagram::bind(folder.path().join(EVENTS))?);
    let hold = async |key: &str| {
        let start = async |report: OwnedFd| {
            let server = acting(Command::new(env::current_exe()?), "server", folder.path()).stderr(report).spawn()?;
            servers.borrow_mut().extend(pid(&server));
            Ok(server)
        };
        endpoint.hold_or_start(&LeaseKey::try_new(key)?, DEADLINE, start).await
    };
    let work = async {
        let mut callers = join_all(["catalog", "ledger", "search"].map(&hold)).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        assert_eq!(servers.borrow().len(), 1, "callers that start at once share one server");

        let mut shell = Command::new("sh");
        shell.args(["-c", r#""$@"; exit $?"#, "sh"]).arg(env::current_exe()?);
        acting(shell, "holder", folder.path()).status().await?;
        let mut cleaned = Vec::with_capacity(256);
        events.recv_buf(&mut cleaned).await?;
        let (cleaned, caller) = (String::from_utf8(cleaned)?, LeaseKey::of_this_process()?);
        assert!(cleaned.starts_with(&format!("{caller}-")), "a command called by {caller} held {cleaned}");

        kill_process(*servers.borrow().last().ok_or("a server was started")?, Signal::KILL)?;
        assert_matches!(callers.last_mut().ok_or("a caller holds")?.closed().await, LeaseError::Closed);
        drop(hold("jobs").await?);
        assert_eq!(servers.borrow().len(), 2);
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(DEADLINE, work).await?
}

#[tokio::test]
async fn a_server_that_is_not_the_one_started_is_refused_and_the_started_process_ends() -> Result<(), Box<dyn Error>> {
    const LISTENING: &str = r#"echo '{"jsonrpc":"2.0","id":null,"result":"listening"}'; exec sleep 60"#;
    let folder = TempDir::new()?;
    let (endpoint, mut started) = (endpoint(folder.path()), None);
    let start = async |report: OwnedFd| {
        let listener = UnixListener::bind(&endpoint.socket)?;
        let server = Command::new("sh").args(["-c", LISTENING]).stdout(report).stderr(Stdio::null()).spawn()?;
        started = pid(&server).map(|server| (server, listener));
        Ok(server)
    };
    let refused = endpoint.hold_or_start(&LeaseKey::try_new("catalog")?, Duration::from_secs(4), start).await;
    assert_matches!(refused, Err(LeaseError::Peer { actual, .. }) if actual == Some(id()));
    let (server, _listener) = started.ok_or("the server was never started")?;
    assert_eq!(test_kill_process(server), Err(Errno::SRCH), "the process that failed to serve still runs");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_server_stays_until_its_last_key_is_cleaned_and_the_next_waits_until_it_is_gone() -> Result<(), Box<dyn Error>> {
    let (folder, key, cleaned) = (TempDir::new()?, LeaseKey::try_new("catalog")?, Cell::new(false));
    let endpoint = endpoint(folder.path());
    let listener = endpoint.claim()?.bind()?;
    let coming = Lock::acquire(&endpoint.socket_lock, Access::Shared)?;
    let clean = async |_: &LeaseKey| {
        cleaned.set(true);
        Ok::<_, io::Error>(())
    };
    let serving = listener.serve(Policy { grace: DEADLINE, ..POLICY }, clean, pending());
    let calling = async {
        sleep(DEADLINE).await;
        let mut client = endpoint.connect().await?.ok_or("the server left before its client came")?;
        client.hold(&key, None).await?;
        drop(coming);
        sleep(DEADLINE).await;
        Ok::<_, Box<dyn Error>>(client.ping().await?)
    };
    let ((outcome, locks), called) = timeout(DEADLINE * 5, async { tokio::join!(serving, calling) }).await?;
    called?;
    assert_eq!((outcome.stop?, cleaned.get()), (Stop::Idle, true));

    let [socket, stopping] = locks?;
    drop(socket);
    let start = async |_: OwnedFd| Err(io::Error::from(ErrorKind::QuotaExceeded));
    assert_matches!(endpoint.hold_or_start(&key, DEADLINE, start).await, Err(LeaseError::Timeout { limit, .. }) if limit == DEADLINE);
    let ending = sleep(DEADLINE / 2).map(|()| drop(stopping));
    let (started, ()) = tokio::join!(endpoint.hold_or_start(&key, DEADLINE, start), ending);
    assert_matches!(started, Err(LeaseError::Start(source)) if source.kind() == ErrorKind::QuotaExceeded);
    Ok(())
}
