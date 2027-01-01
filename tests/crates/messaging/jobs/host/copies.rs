use core::{assert_matches, error::Error, time::Duration};
use std::collections::BTreeMap;

use jiff::Timestamp;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_jobs::postgres::schema::{Discarded, History};
use zirbana_jobs::{CancellationReason, Cron, ErrorCode, JobsError, NewJob, Outcome, PositiveDuration, WorkerConfig};
use zirbana_jobs_tests::postgres::{Jobs, local, remote};
use zirbana_jobs_tests::work;
use zirbana_postgres_tests::SharedServer;

use super::{EVENTS, MAIL, ORDERS, code, events};

// --- [VALUES] --------------------------------------------------------------------------

const GROUPS: [&str; 2] = ["audit", "billing"];

// --- [TYPES] ---------------------------------------------------------------------------

struct Original {
    jobs: Jobs,
    copy: Jobs,
    paid: Uuid,
    open: Uuid,
}

impl Original {
    async fn copied() -> Result<Self, Box<dyn Error>> {
        let jobs = Jobs::of(&[local(ORDERS), events(), remote(MAIL)]).await?;
        let worker = jobs.worker(ORDERS, WorkerConfig::default());
        let paid = jobs.queue(ORDERS).typed().send(jobs.pool(), &order("paid")?).await?;
        work(&worker).await?.complete(Outcome::Completed).await?;
        jobs.send(ORDERS, "declined").await?;
        work(&worker).await?.complete(Outcome::Failed { reason: None }).await?;
        jobs.send(ORDERS, "unapproved").await?;
        assert_matches!(work(&worker).await?.wait("approved", PositiveDuration::week()).await, Err(JobsError::Revoked { reason: CancellationReason::Suspended, .. }), "an approval nobody sent");
        worker.close().await?;
        let open = jobs.queue(ORDERS).typed().send(jobs.pool(), &order("open")?).await?;
        jobs.queue(ORDERS).signal(jobs.pool(), "shipped", &1).await?;
        jobs.send(MAIL, "welcome").await?;
        jobs.send(EVENTS, "read").await?;
        for group in GROUPS {
            let reader = jobs.reader(EVENTS, group);
            work(&reader).await?.complete(Outcome::Completed).await?;
            reader.close().await?;
        }
        jobs.send_all(EVENTS, 0..2).await?;
        jobs.execute("ANALYZE").await?;
        let copy = jobs.copy().await?;
        copy.execute("UPDATE jobs.installation SET clock_read_at = clock_read_at + interval '1 hour'").await?;
        Ok(Self { jobs, copy, paid, open })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn fork(jobs: &Jobs, history: History) -> Result<BTreeMap<String, Discarded>, JobsError> {
    let mut transaction = jobs.pool().begin().await?;
    let discarded = jobs.schema().fork(&mut transaction, history).await?;
    transaction.commit().await?;
    Ok(discarded)
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn order(key: &str) -> serde_json::Result<NewJob<&str>> { Ok(NewJob::new(&key)?.with_retained_key(key.to_owned(), PositiveDuration::week())) }

fn discarded<const QUEUES: usize>(counts: [(&str, [u64; 4]); QUEUES]) -> BTreeMap<String, Discarded> {
    counts.map(|(queue, [jobs, dead_letters, messages, records])| (queue.to_owned(), Discarded { jobs, dead_letters, messages, records })).into()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_forked_copy_repeats_nothing_and_leaves_the_original_its_work() -> Result<(), Box<dyn Error>> {
    let Original { jobs, copy, paid, open } = Original::copied().await?;
    assert_eq!(fork(&copy, History::Keep).await?, discarded([(EVENTS, [0, 0, 0, 2]), (MAIL, [0, 0, 1, 0]), (ORDERS, [2, 1, 0, 0])]));
    assert_ne!(copy.schema().identity(copy.pool()).await?, jobs.schema().identity(jobs.pool()).await?, "receivers tell the two apart");
    assert!(copy.value::<bool>("SELECT jobs.now() <= clock_timestamp()").await?, "the time of the copy stands still until its server reaches the clock of the original");
    let send = async |key: &str| copy.queue(ORDERS).typed().send(copy.pool(), &order(key)?).await;
    assert_eq!(send("paid").await?, paid, "a finished job keeps its key");
    let reopened = send("open").await?;
    assert_ne!(reopened, open, "the key of a job that was left out is free");
    copy.send(EVENTS, "new").await?;
    let orders = copy.worker(ORDERS, WorkerConfig::default());
    assert_eq!(work(&orders).await?.envelope().lease.id, reopened, "the copy's own job is its only one");
    assert!(timeout(Duration::from_millis(500), orders.poll(1)).await.is_err(), "the copy handed out another job");
    for group in GROUPS {
        assert_eq!(work(&copy.reader(EVENTS, group)).await?.envelope().decode::<&str>()?, "new", "{group} starts behind the original's records");
    }
    assert_eq!(work(&jobs.worker(ORDERS, WorkerConfig::default())).await?.envelope().lease.id, open);
    Ok(())
}

#[tokio::test]
async fn a_copy_without_history_keeps_definitions_alone() -> Result<(), Box<dyn Error>> {
    const LEFT: &str = "SELECT (SELECT count(*) FROM jobs.job) + (SELECT count(*) FROM jobs.workflow_step) + (SELECT count(*) FROM jobs.key_claim) + (SELECT count(*) FROM jobs.signal)
        + (SELECT count(*) FROM jobs.outbox) + (SELECT count(*) FROM jobs.stream_record) + (SELECT count(*) FROM jobs.stream_buffer)";
    const SAMPLED: &str = "SELECT count(*) > 0 FROM pg_stats WHERE schemaname = 'jobs' AND concat(most_common_vals, histogram_bounds) LIKE '%paid%'";
    let Original { jobs, copy, .. } = Original::copied().await?;
    assert_eq!(fork(&copy, History::Discard).await?, discarded([(EVENTS, [2, 0, 0, 3]), (MAIL, [0, 0, 1, 0]), (ORDERS, [3, 1, 0, 0])]));
    assert_eq!(copy.value::<i64>(LEFT).await?, 0, "what senders and handlers left");
    assert_eq!([jobs.value::<bool>(SAMPLED).await?, copy.value(SAMPLED).await?], [true, false], "whether the planner's statistics of the original and of its copy hold the key of an order");
    let groups = copy.value::<Vec<String>>("SELECT array_agg(name ORDER BY name) FROM jobs.consumer_group").await?;
    assert_eq!((copy.schema().queues(copy.pool()).await?.len(), groups), (3, GROUPS.map(str::to_owned).to_vec()));
    Ok(())
}

#[tokio::test]
async fn a_copy_sends_no_scheduled_job_until_told_to_and_then_none_of_the_times_it_passed() -> Result<(), Box<dyn Error>> {
    const REWIND: &str = "WITH passed AS (UPDATE jobs.schedule SET last_scheduled_at = last_scheduled_at - interval '2 days')
        UPDATE jobs.installation SET schedules_from = schedules_from - interval '2 days' WHERE schedules_from < 'infinity'";
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let (pool, schema) = (jobs.pool(), jobs.schema());
    let sent = async |within: Duration| {
        let worker = jobs.worker(ORDERS, WorkerConfig { schedules: vec!["0 3 * * *".parse::<Cron>()?.into()], ..WorkerConfig::default() });
        let due = timeout(within, worker.poll(1)).await.ok().transpose()?.flatten();
        let is_sent = due.is_some();
        if let Some(delivery) = due {
            delivery.envelope().decode::<Timestamp>()?;
            delivery.complete(Outcome::Completed).await?;
        }
        worker.close().await?;
        jobs.execute(REWIND).await?;
        Ok::<_, Box<dyn Error>>(is_sent)
    };
    let (long, short) = (Duration::from_secs(60), Duration::from_millis(500));
    assert!(sent(long).await?, "the original sends no job for its last time");
    fork(&jobs, History::Keep).await?;
    assert_eq!((sent(short).await?, schema.statistics(pool).await?.runs_schedules), (false, false), "jobs of the copy for a time that passed, and whether it says that its schedules run");
    assert_eq!(
        [schema.start_schedules(pool).await?, schema.start_schedules(pool).await?, schema.stop_schedules(pool).await?, schema.start_schedules(pool).await?],
        [true, false, true, true],
        "which calls change something"
    );
    assert_eq!((sent(short).await?, schema.statistics(pool).await?.runs_schedules), (false, true), "jobs for the times that passed while schedules were off");
    assert!(sent(long).await?, "no job for a time that passed since");
    Ok(())
}

#[tokio::test]
async fn a_schema_that_cannot_fork_is_refused_and_a_database_without_one_has_nothing_to_leave_out() -> Result<(), Box<dyn Error>> {
    let (database, jobs) = (SharedServer::of_this_run()?.database("forks").await?, Jobs::of(&[]).await?);
    let mut transaction = database.pool.begin().await?;
    assert_eq!(jobs.schema().fork(&mut transaction, History::Discard).await?, BTreeMap::new());
    transaction.rollback().await?;
    jobs.execute("DROP FUNCTION jobs.fork").await?;
    assert_eq!(code(fork(&jobs, History::Discard).await), Some(ErrorCode::Refused));
    Ok(())
}
