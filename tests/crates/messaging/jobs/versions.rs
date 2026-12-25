use core::num::NonZero;
use core::time::Duration;

use serde_json::value::to_raw_value;
use tokio::time::timeout;
use zirbana_jobs::{NewJob, Outcome, WorkerConfig};

use crate::{Failed, Store, work};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn an_older_version_finishes_its_runs_and_takes_no_new_job(store: &impl Store) -> Result<(), Failed> {
    let worker = |version: &str| store.worker(WorkerConfig { version: Some(version.to_owned()), ..WorkerConfig::default() });
    let older = worker("v1");
    store.send(&NewJob::new(&"started")?).await?;
    let started = work(&older).await?.lease;
    older.step(&started, "charge", NonZero::<u32>::MIN, Some(to_raw_value(&1)?)).await?;
    older.complete(started.completion(Outcome::Retry { delay: Some(Duration::ZERO), reason: None })).await?;
    store.send(&NewJob::new(&"fresh")?).await?;
    let newer = worker("v2");
    let fresh = work(&newer).await?;
    assert_eq!(fresh.decode::<&str>()?, "fresh", "the newest version passes a run of an older one that is present");
    let resumed = work(&older).await?;
    assert_eq!((resumed.lease.id, resumed.lease.attempt.get()), (started.id, 2), "the older version goes on with its run");
    assert!(older.step(&resumed.lease, "charge", NonZero::<u32>::MIN, None).await?.is_some(), "the run reads its step back");
    older.complete(resumed.lease.completion(Outcome::Completed)).await?;
    store.send(&NewJob::new(&"later")?).await?;
    let taken = timeout(Duration::from_millis(500), work(&older)).await;
    assert!(taken.is_err(), "{taken:?} went to an older version, which has to run empty");
    assert_eq!(work(&newer).await?.decode::<&str>()?, "later");
    Ok(())
}
