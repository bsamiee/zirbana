use core::{error::Error, time::Duration};

use futures::future::join_all;
use jiff::{Timestamp, tz::Offset};
use tokio::time::timeout;
use zirbana_jobs::{Cron, JobsError, MissedTimes, Outcome, Schedule, ScheduleError, Worker, WorkerConfig};

use crate::{Store, work};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn replicas_send_missed_times_once(store: &impl Store) -> Result<(), Box<dyn Error>> {
    let hour = Timestamp::now().as_second().div_euclid(3_600);
    let ago = |hours: i64| Timestamp::constant((hour - hours) * 3_600, 0);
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
    let sent = async |replica: Worker| {
        let mut times = Vec::new();
        while let Some(job) = timeout(Duration::from_secs(1), work(&replica)).await.ok().transpose()? {
            times.push(job.envelope().decode::<Timestamp>()?);
            job.complete(Outcome::Completed).await?;
        }
        replica.close().await?;
        Ok::<_, JobsError>(times)
    };
    let replicas = [(); 4].map(|()| store.worker(config.clone()));
    let mut times = join_all(replicas.map(sent)).await.into_iter().collect::<Result<Vec<_>, _>>()?.concat();
    times.sort_unstable();
    assert_eq!(times, [ago(4), ago(3), ago(2)], "times that four replicas sent between them after the cron expression changed");
    Ok(())
}
