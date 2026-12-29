use core::time::Duration;

use tokio::time::timeout;
use zirbana_jobs::{JobsError, NewJob, Outcome, WorkerConfig};

use crate::{Failed, Store, work};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn an_older_version_finishes_its_runs_and_takes_no_new_job(store: &impl Store) -> Result<(), Failed> {
    let worker = |version: &str| store.worker(WorkerConfig { version: Some(version.to_owned()), ..WorkerConfig::default() });
    let older = worker("v1");
    store.send(&NewJob::new(&"started")?).await?;
    let started = work(&older).await?;
    let id = started.envelope().lease.id;
    started.step("charge", async || Ok::<_, JobsError>(1)).await.map_err(JobsError::from)?;
    started.complete(Outcome::Retry { delay: Some(Duration::ZERO), reason: None }).await?;
    store.send(&NewJob::new(&"fresh")?).await?;
    let newer = worker("v2");
    assert_eq!(work(&newer).await?.envelope().decode::<&str>()?, "fresh", "new workers skip jobs assigned to an active older version");
    let resumed = work(&older).await?;
    assert_eq!((resumed.envelope().lease.id, resumed.envelope().lease.attempt.get()), (id, 2), "old worker retries the original job");
    assert_eq!(resumed.step("charge", async || Ok::<_, JobsError>(2)).await.map_err(JobsError::from)?, 1, "retry reads the recorded charge");
    resumed.complete(Outcome::Completed).await?;
    store.send(&NewJob::new(&"later")?).await?;
    let unexpected = timeout(Duration::from_millis(500), work(&older)).await;
    assert!(unexpected.is_err(), "old worker received a new job {unexpected:?}");
    assert_eq!(work(&newer).await?.envelope().decode::<&str>()?, "later");
    Ok(())
}
