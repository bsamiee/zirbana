use core::assert_matches;
use core::cell::Cell;
use core::future::{pending, ready};
use core::{error::Error, time::Duration};
use std::env;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::{Stdio, id};

use futures::{FutureExt, future::join_all};
use rstest::rstest;
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use tempfile::TempDir;
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use zirbana_filesystem::locks::{Access, LockFile};
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::pool::{Drain, Pool, Shared};
use zirbana_leases::server::{Broker, Unreleased};
use zirbana_leases::{LeaseError, Refusal};

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(30);
const IDLE: Duration = Duration::from_millis(1);
const PROCESS_TEST: &str = "endpoint::callers_share_one_server_and_start_another_once_it_was_killed";
const PEER_ROLE_ENV: &str = "LEASE_ROLE";

struct Names;

impl Shared for Names {
    type Key = &'static str;
    type Value = ();
    type Error = io::Error;

    fn close(&self, _: &&'static str) -> impl Future<Output = io::Result<()>> { ready(Ok(())) }
}

struct Register(Pool<Names>);

impl Broker for Register {
    type Request = String;
    type Resource = ();
    type Values = ();
    type Action = ();
    type Status = ();
    type Error = io::Error;

    fn acquire(&self, _: String, _: CancellationToken) -> impl Future<Output = io::Result<((), ())>> { ready(Ok(((), ()))) }

    fn perform(&self, (): &mut (), (): ()) -> impl Future<Output = io::Result<()>> { ready(Ok(())) }

    fn release(&self, (): ()) -> impl Future<Output = Result<(), Unreleased<(), io::Error>>> { ready(Ok(())) }

    fn status(&self) {}

    fn pools(&self) -> Vec<&dyn Drain<io::Error>> { vec![&self.0] }
}

fn endpoint(folder: &Path) -> Endpoint { Endpoint { socket: folder.join("leases.sock") } }

fn shell(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]).stdin(Stdio::null()).stderr(Stdio::null());
    command
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn callers_share_one_server_and_start_another_once_it_was_killed() -> Result<(), Box<dyn Error>> {
    if env::var_os(PEER_ROLE_ENV).is_some() {
        let listener = endpoint(Path::new(".")).claim()?.bind(io::stderr())?;
        drop(listener.serve(&Register(Pool::new(Names, IDLE)), IDLE, pending()).await);
        return Ok(());
    }
    let (folder, starts) = (TempDir::new()?, Cell::new(0));
    let endpoint = endpoint(folder.path());
    let connect = async || {
        let server = async || {
            starts.set(starts.get() + 1);
            let mut command = shell(r#"exec "$0" "$@" 2>&1 >/dev/null"#);
            command.arg(env::current_exe()?).args(["--exact", PROCESS_TEST]).env(PEER_ROLE_ENV, "server").current_dir(folder.path());
            Ok::<_, io::Error>(command)
        };
        endpoint.connect_or_start(DEADLINE, server).await
    };
    let work = async {
        let mut callers = join_all([(); 3].map(|()| connect())).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        assert_eq!(starts.get(), 1, "callers that start at once share one server");
        let server = UnixStream::connect(&endpoint.socket).await?.peer_cred()?.pid().and_then(Pid::from_raw).ok_or("the server has no process ID")?;
        kill_process(server, Signal::KILL)?;
        assert_matches!(callers.last_mut().ok_or("a caller is connected")?.closed().await, LeaseError::Closed);
        drop(connect().await?);
        assert_eq!(starts.get(), 2);
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(DEADLINE, work).await?
}

#[tokio::test]
async fn a_server_that_is_not_the_one_started_is_refused_and_the_started_process_ends() -> Result<(), Box<dyn Error>> {
    const LISTENING: &str = r#"echo $$ >process; echo '{"jsonrpc":"2.0","id":null,"result":null}'; exec sleep 60"#;
    let folder = TempDir::new()?;
    let (endpoint, mut listener) = (endpoint(folder.path()), None);
    let server = async || {
        listener = Some(UnixListener::bind(&endpoint.socket)?);
        let mut command = shell(LISTENING);
        command.current_dir(folder.path());
        Ok::<_, io::Error>(command)
    };
    let refused = endpoint.connect_or_start(Duration::from_secs(4), server).await;
    assert_matches!(refused, Err(LeaseError::Peer { actual, .. }) if actual == Some(id()));
    let started = fs_err::read_to_string(folder.path().join("process"))?;
    let started = Pid::from_raw(started.trim_end().parse()?).ok_or("the server was never started")?;
    assert_eq!(test_kill_process(started), Err(Errno::SRCH), "the process that failed to serve still runs");
    drop(listener);
    Ok(())
}

#[rstest]
#[case::with_a_reason(
    |_: &Path| shell(r#"echo '{"jsonrpc":"2.0","id":null,"error":{"code":7,"message":"no room"}}'"#),
    |failure: &LeaseError| matches!(failure, LeaseError::Refused(Refusal { code: 7, .. }))
)]
#[case::without_a_word(|_: &Path| shell("exit 3"), |failure: &LeaseError| matches!(failure, LeaseError::Exited { status } if status.code() == Some(3)))]
#[case::for_want_of_its_program(|folder: &Path| Command::new(folder.join("missing")), |failure: &LeaseError| failure.kind() == ErrorKind::NotFound)]
#[tokio::test]
async fn a_server_ends_before_it_serves(#[case] server: fn(&Path) -> Command, #[case] is_expected: fn(&LeaseError) -> bool) -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let failure = endpoint(folder.path()).connect_or_start(DEADLINE, async || Ok(server(folder.path()))).await.err().ok_or("the server started")?;
    assert!(is_expected(&failure), "{failure:?}");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_server_stays_for_a_caller_on_its_way_and_the_next_waits_until_it_is_gone() -> Result<(), Box<dyn Error>> {
    let (folder, register) = (TempDir::new()?, Register(Pool::new(Names, IDLE)));
    let endpoint = endpoint(folder.path());
    let listener = endpoint.claim()?.bind(io::sink())?;
    assert_matches!(endpoint.claim().map(drop), Err(LeaseError::Locked { .. }), "a second server at the same endpoint");
    let coming = LockFile::new(endpoint.socket.with_added_extension("start.lock")).lock(Access::Shared)?;
    let member = register.0.join("shared", async || Ok(())).await?;
    let calling = async {
        sleep(DEADLINE).await;
        drop(member);
        sleep(DEADLINE).await;
        let mut client = endpoint.connect().await?.ok_or("the server left before its caller came")?;
        drop(coming);
        sleep(DEADLINE).await;
        Ok::<_, Box<dyn Error>>(client.status::<()>().await?)
    };
    let (served, called) = timeout(DEADLINE * 5, async { tokio::join!(listener.serve(&register, IDLE, pending()), calling) }).await?;
    called?;

    let server = async || Err(io::Error::from(ErrorKind::QuotaExceeded));
    assert_matches!(endpoint.connect_or_start(DEADLINE, server).await, Err(LeaseError::Timeout { limit }) if limit == DEADLINE);
    let ending = sleep(DEADLINE / 2).map(|()| drop(served));
    let (started, ()) = tokio::join!(endpoint.connect_or_start(DEADLINE, server), ending);
    assert_matches!(started, Err(LeaseError::Start(source)) if source.kind() == ErrorKind::QuotaExceeded);
    Ok(())
}

#[test]
fn a_file_that_is_no_socket_stays_where_a_server_would_listen() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let endpoint = endpoint(folder.path());
    fs_err::write(&endpoint.socket, "notes")?;
    assert_matches!(endpoint.claim()?.bind(io::sink()), Err(LeaseError::Endpoint { .. }));
    assert_eq!(fs_err::read_to_string(&endpoint.socket)?, "notes");
    Ok(())
}
