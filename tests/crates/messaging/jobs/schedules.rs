use core::time::Duration;

use futures::future::join_all;
use jiff::{SignedDuration, Timestamp, tz::Offset};
use tokio::time::timeout;
use zirbana_jobs::{Cron, MissedTimes, Outcome, Schedule, ScheduleError, Worker, WorkerConfig};

use crate::{Failed, Store, work};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn replicas_send_missed_times_once(store: &impl Store) -> Result<(), Failed> {
    let hour = SignedDuration::from_hours(1).as_secs();
    let current_hour = Timestamp::constant(Timestamp::now().as_second().div_euclid(hour) * hour, 0);
    let ago = |hours| current_hour - SignedDuration::from_hours(hours);
    let daily = |hours: &[i64]| {
        let hours = hours.iter().map(|&hours| Offset::UTC.to_datetime(ago(hours)).hour().to_string()).collect::<Vec<_>>();
        let cron = format!("0 {} * * *", hours.join(",")).parse::<Cron>()?;
        Ok::<_, ScheduleError>(WorkerConfig { schedules: vec![Schedule { missed: MissedTimes::All, name: "digest".to_owned(), ..cron.into() }], ..WorkerConfig::default() })
    };
    let first = store.worker(daily(&[5])?);
    let initial = work(&first).await?;
    assert_eq!(initial.envelope().decode::<Timestamp>()?, ago(5), "a new name starts at its latest past time");
    initial.complete(Outcome::Completed).await?;
    first.close().await?;

    let config = daily(&[4, 3, 2])?;
    let replicas = [(); 4].map(|()| store.worker(config.clone()));
    let collect_times = async |replica: &Worker| {
        let mut times = Vec::new();
        while let Some(job) = timeout(Duration::from_secs(1), work(replica)).await.ok().transpose()? {
            times.push(job.envelope().decode::<Timestamp>()?);
            job.complete(Outcome::Completed).await?;
        }
        Ok::<_, Failed>(times)
    };
    let observed = join_all(replicas.iter().map(collect_times)).await;
    let closed = join_all(replicas.map(Worker::close)).await;
    let mut times = observed.into_iter().collect::<Result<Vec<_>, _>>()?.concat();
    closed.into_iter().collect::<Result<(), _>>()?;
    times.sort_unstable();
    assert_eq!(times, [ago(4), ago(3), ago(2)], "times that four replicas sent between them after the cron expression changed");
    Ok(())
}
