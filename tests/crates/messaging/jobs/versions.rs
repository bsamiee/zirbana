use core::time::Duration;

use tokio::time::timeout;
use zirbana_jobs::{JobsError, NewJob, Outcome, PositiveDuration, WorkerConfig};

use crate::{Failed, Store, work};

// --- [VALUES] --------------------------------------------------------------------------

const LEASE: PositiveDuration = PositiveDuration::new(Duration::from_secs(4)).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn runs_stay_with_their_version_while_one_of_its_workers_lives(store: &impl Store) -> Result<(), Failed> {
    let worker = |version: Option<&str>| store.worker(WorkerConfig { version: version.map(str::to_owned), lease: LEASE, ..WorkerConfig::default() });
    let [older, newer, plain] = [Some("v1"), Some("v2"), None].map(worker);
    let id = store.send(&NewJob::new(&"started")?).await?;
    let mut started = work(&older).await?;
    started.step("charge", async |_| Ok::<_, JobsError>(1)).await.map_err(JobsError::from)?;
    started.complete(Outcome::Retry { delay: Some(Duration::ZERO), reason: None }).await?;
    for other in [&newer, &plain] {
        let unexpected = timeout(Duration::from_millis(200), work(other)).await;
        assert!(unexpected.is_err(), "{unexpected:?} went to a worker of another version while v1 lives");
    }
    let mut resumed = work(&older).await?;
    assert_eq!((resumed.envelope().lease.id, resumed.envelope().lease.attempt.get()), (id, 2), "the run returns to its version");
    assert_eq!(resumed.step("charge", async |_| Ok::<_, JobsError>(2)).await.map_err(JobsError::from)?, 1, "the retry reads the recorded charge");
    resumed.complete(Outcome::Retry { delay: Some(Duration::ZERO), reason: None }).await?;
    older.close().await?;
    let mut adopted = work(&plain).await?;
    assert_eq!((adopted.envelope().lease.id, adopted.envelope().lease.attempt.get()), (id, 3), "any worker takes the run once the last worker of v1 has ended");
    assert_eq!(adopted.step("charge", async |_| Ok::<_, JobsError>(3)).await.map_err(JobsError::from)?, 1, "the worker that took the run over reads the recorded charge");
    adopted.complete(Outcome::Completed).await?;
    for number in 0..2 {
        store.send(&NewJob::new(&number)?).await?;
    }
    let returned = worker(Some("v1"));
    for live in [&returned, &newer] {
        work(live).await?.complete(Outcome::Completed).await?;
    }
    Ok(())
}
