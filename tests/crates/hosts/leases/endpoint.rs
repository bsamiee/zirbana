use core::assert_matches;
use core::future::pending;
use core::pin::pin;
use core::time::Duration;
use std::io;
use std::path::Path;

use tempfile::TempDir;
use tokio::time::timeout;
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::server::{Policy, Stop};
use zirbana_leases::{LeaseError, LeaseKey};

use super::fixtures::{DEADLINE, Failure};

// --- [FIXTURES] ------------------------------------------------------------------------

const WAITING: Duration = Duration::from_millis(100);

fn endpoint(folder: &Path) -> Endpoint { Endpoint { socket: folder.join("leases.sock"), socket_lock: folder.join("leases.sock.lock"), session_lock: folder.join("leases.lock") } }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_idle_server_serves_the_client_that_holds_its_lock_and_stops_once_the_lock_is_free() -> Result<(), Failure> {
    let folder = TempDir::new()?;
    let endpoint = endpoint(folder.path());
    let listener = endpoint.claim()?.bind()?;
    let starting = Lock::acquire(&endpoint.socket_lock, Access::Shared)?;
    let policy = Policy { grace: Duration::ZERO, idle: Some(Duration::from_millis(1)), connection_timeout: Some(DEADLINE), .. };
    let mut serving = pin!(listener.serve(policy, async |_: &LeaseKey| Ok::<_, io::Error>(()), pending()));
    assert_matches!(timeout(WAITING, &mut serving).await, Err(_), "a client between its lock and its first hold keeps the server");
    let late = async {
        let mut client = endpoint.connect().await?.ok_or(LeaseError::Closed)?;
        client.hold(&LeaseKey::try_new("catalog")?, None).await?;
        drop(starting);
        tokio::time::sleep(WAITING).await;
        client.ping().await?;
        Ok::<_, Failure>(())
    };
    let ((outcome, locks), held) = timeout(DEADLINE, async { tokio::join!(serving, late) }).await?;
    held?;
    assert_matches!(outcome.stop, Ok(Stop::Idle));
    assert_matches!(endpoint.try_reclaim(), Ok(None), "the stopped server still owns its endpoint");
    drop(locks?);
    assert_matches!(endpoint.try_reclaim(), Ok(Some(_)));
    assert!(!fs_err::exists(&endpoint.socket)?);
    Ok(())
}

#[tokio::test]
async fn a_caller_that_meets_a_stopping_server_starts_the_next_one_once_it_is_gone() -> Result<(), Failure> {
    let folder = TempDir::new()?;
    let endpoint = endpoint(folder.path());
    let stopping = endpoint.claim()?;
    let key = LeaseKey::try_new("catalog")?;
    let mut starting = pin!(endpoint.hold_or_start(&key, DEADLINE, async |_| Err(io::Error::other("the next server starts"))));
    assert_matches!(timeout(WAITING, &mut starting).await, Err(_), "the stopping server still cleans up");
    drop(stopping);
    assert_matches!(starting.await, Err(LeaseError::Start(source)) if source.to_string() == "the next server starts");
    Ok(())
}

#[tokio::test]
async fn a_caller_waits_for_the_lock_of_another_start_until_its_own_deadline() -> Result<(), Failure> {
    let folder = TempDir::new()?;
    let endpoint = endpoint(folder.path());
    let starting = Lock::acquire(&endpoint.socket_lock, Access::Exclusive)?;
    let refused = endpoint.hold_or_start(&LeaseKey::try_new("catalog")?, WAITING, async |_| Err(io::Error::other("a second server was started"))).await;
    assert_matches!(refused, Err(LeaseError::Timeout { limit, .. }) if limit == WAITING);
    let (connected, ()) = timeout(DEADLINE, async { tokio::join!(endpoint.connect(), async { drop(starting) }) }).await?;
    assert_matches!(connected, Ok(None), "the released lock wakes its waiter, and no server listens");
    Ok(())
}
