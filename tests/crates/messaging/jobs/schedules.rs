use core::time::Duration;

use futures::future::join_all;
use jiff::{SignedDuration, Timestamp, tz::Offset};
use tokio::time::timeout;
use zirbana_jobs::{Cron, MissedTimes, Outcome, Schedule, ScheduleError, Worker, WorkerConfig};

use crate::{Failed, Store, work};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn replicas_send_missed_times_once(store: &impl Store, missed: MissedTimes) -> Result<(), Failed> {
    let hour = SignedDuration::from_hours(1).as_secs();
    let current_hour = Timestamp::constant(Timestamp::now().as_second().div_euclid(hour) * hour, 0);
    let ago = |hours| current_hour - SignedDuration::from_hours(hours);
    let daily = |hours: &[i64]| {
        let hours = hours.iter().map(|&hours| Offset::UTC.to_datetime(ago(hours)).hour().to_string()).collect::<Vec<_>>();
        let cron = format!("0 {} * * *", hours.join(",")).parse::<Cron>()?;
        Ok::<_, ScheduleError>(WorkerConfig { schedules: vec![Schedule { missed, name: "digest".to_owned(), ..cron.into() }], ..WorkerConfig::default() })
    };
    let first = store.worker(daily(&[5])?);
    if missed != MissedTimes::Skip {
        let initial = work(&first).await?;
        assert_eq!(initial.decode::<Timestamp>()?, ago(5), "initial run uses the newest occurrence");
        first.complete(initial.lease.completion(Outcome::Completed)).await?;
    }
    first.close().await?;

    let config = daily(&[4, 3, 2])?;
    let replicas = [(); 4].map(|()| store.worker(config.clone()));
    let collect_times = async |replica: &Worker| {
        let mut times = Vec::new();
        while let Some(job) = timeout(Duration::from_secs(1), work(replica)).await.ok().transpose()? {
            times.push(job.decode::<Timestamp>()?);
            replica.complete(job.lease.completion(Outcome::Completed)).await?;
        }
        Ok::<_, Failed>(times)
    };
    let observed = join_all(replicas.iter().map(collect_times)).await;
    let closed = join_all(replicas.map(Worker::close)).await;
    let mut times = observed.into_iter().collect::<Result<Vec<_>, _>>()?.concat();
    closed.into_iter().collect::<Result<(), _>>()?;
    times.sort_unstable();
    let expected = match missed {
        MissedTimes::All => vec![ago(4), ago(3), ago(2)],
        MissedTimes::Newest => vec![ago(2)],
        MissedTimes::Skip => Vec::new(),
    };
    assert_eq!(times, expected, "{missed:?} across replicas after the cron expression changed");
    Ok(())
}
