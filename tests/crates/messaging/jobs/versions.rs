use core::{error::Error, time::Duration};

use tokio::time::timeout;
use zirbana_jobs::{JobsError, NewJob, Outcome, PositiveDuration, WorkerConfig};

use crate::{Store, work};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn runs_stay_with_their_version_while_one_of_its_workers_lives(store: &impl Store) -> Result<(), Box<dyn Error>> {
    let lease = const { PositiveDuration::new(Duration::from_secs(4)).unwrap() };
    let worker = |version: Option<&str>| store.worker(WorkerConfig { version: version.map(str::to_owned), lease, ..WorkerConfig::default() });
    let [older, newer, plain] = [Some("v1"), Some("v2"), None].map(worker);
    let id = store.send(&NewJob::new(&0)?).await?;
    let again = || Outcome::Retry { delay: Some(Duration::ZERO), reason: None };
    let mut started = work(&older).await?;
    started.step("charge", async |_| Ok::<_, JobsError>(1)).await.map_err(JobsError::from)?;
    started.complete(again()).await?;
    for other in [&newer, &plain] {
        let unexpected = timeout(Duration::from_millis(200), work(other)).await;
        assert!(unexpected.is_err(), "{unexpected:?} went to a worker of another version while v1 lives");
    }
    let resumed = work(&older).await?;
    assert_eq!((resumed.envelope().lease.id, resumed.envelope().lease.attempt.get()), (id, 2), "the run returns to its version");
    assert_eq!([store.route_to_version("v2").await?, store.route_to_version("v2").await?], [true, false], "whether the started run changes its version");
    resumed.complete(again()).await?;
    let routed = work(&newer).await?;
    assert_eq!((routed.envelope().lease.id, routed.envelope().lease.attempt.get()), (id, 3), "v2 takes the run it was given while v1 lives");
    routed.complete(again()).await?;
    newer.close().await?;
    let mut adopted = work(&plain).await?;
    assert_eq!((adopted.envelope().lease.id, adopted.envelope().lease.attempt.get()), (id, 4), "any worker takes the run once the last worker of v2 has ended");
    assert_eq!(adopted.step("charge", async |_| Ok::<_, JobsError>(4)).await.map_err(JobsError::from)?, 1, "the worker that took the run over reads the recorded charge");
    adopted.complete(Outcome::Completed).await?;
    for number in 1..3 {
        store.send(&NewJob::new(&number)?).await?;
    }
    for live in [&older, &worker(Some("v2"))] {
        work(live).await?.complete(Outcome::Completed).await?;
    }
    Ok(())
}
