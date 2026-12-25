use core::time::Duration;

use futures::future::join_all;
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};
use tokio::time::timeout;
use zirbana_jobs::{Cron, MissedTimes, Outcome, Schedule, ScheduleError, WorkerConfig};

use crate::{Failed, Store, work};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn replicas_send_missed_times_once(store: &impl Store, missed: MissedTimes) -> Result<(), Failed> {
    const HOUR: i64 = 3_600;
    let now = Timestamp::constant(Timestamp::now().as_second().div_euclid(HOUR) * HOUR, 0);
    let ago = |hours: i64| now - SignedDuration::from_hours(hours);
    let daily = |name: &str, hours: &[i64]| {
        let hours = hours.iter().map(|&hours| Offset::UTC.to_datetime(ago(hours)).hour().to_string()).collect::<Vec<_>>();
        let cron = format!("0 {} * * *", hours.join(",")).parse::<Cron>()?;
        Ok::<_, ScheduleError>(WorkerConfig { schedule: Some(Schedule { missed, name: name.to_owned(), ..cron.into() }), ..WorkerConfig::default() })
    };
    let opened = async |name| {
        let first = store.worker(daily(name, &[5])?);
        if missed != MissedTimes::Skip {
            let opening = work(&first).await?;
            assert_eq!(opening.decode::<Timestamp>()?, ago(5), "schedule {name} opens with its newest time");
            first.complete(opening.lease.completion(Outcome::Completed)).await?;
        }
        Ok::<_, Failed>(first.close().await?)
    };
    opened("digest").await?;

    let config = daily("digest", &[4, 3, 2])?;
    let replicas = [(); 4].map(|()| store.worker(config.clone()));
    let taken = join_all(replicas.iter().map(async |replica| {
        let mut times = Vec::new();
        while let Ok(due) = timeout(Duration::from_secs(1), work(replica)).await {
            let due = due?;
            times.push(due.decode::<Timestamp>()?);
            replica.complete(due.lease.completion(Outcome::Completed)).await?;
        }
        Ok::<_, Failed>(times)
    }));
    let mut times = taken.await.into_iter().collect::<Result<Vec<_>, _>>()?.concat();
    times.sort_unstable();
    let expected = match missed {
        MissedTimes::All => vec![ago(4), ago(3), ago(2)],
        MissedTimes::Newest => vec![ago(2)],
        MissedTimes::Skip => Vec::new(),
    };
    assert_eq!(times, expected, "the times {missed:?} sends across four replicas after the expression changed");
    opened("report").await
}
