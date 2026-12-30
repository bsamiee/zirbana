use core::{assert_matches, error::Error, time::Duration};
use std::collections::BTreeMap;

use jiff::Timestamp;
use sqlx::PgPool;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_jobs::postgres::schema::{Discarded, History, Schema, StreamStorage};
use zirbana_jobs::{Cron, ErrorCode, InitialPosition, JobsError, NewJob, Outcome, Pause, PositiveDuration, Postgres, WorkerConfig};
use zirbana_jobs_tests::postgres::{installed, local, remote, stream};
use zirbana_jobs_tests::work;
use zirbana_postgres_tests::{SharedServer, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

const ORDERS: &str = "orders";
const EVENTS: &str = "events";
const MAIL: &str = "mail";
const GROUPS: [&str; 2] = ["audit", "billing"];

struct Original {
    pool: PgPool,
    copy: PgPool,
    paid: Uuid,
    open: Uuid,
}

impl Original {
    async fn copied(server: &SharedServer) -> Result<Self, Box<dyn Error>> {
        let schema = Schema::default();
        let pool = installed(server, "original", &[local(ORDERS), stream(EVENTS, StreamStorage::default()), remote(MAIL)]).await?;
        let jobs = Postgres::new(pool.clone(), schema.clone());
        let worker = jobs.queue(ORDERS.to_owned(), WorkerConfig::default());
        let paid = schema.queue(ORDERS).typed().send(&pool, &order("paid")?).await?;
        work(&worker).await?.complete(Outcome::Completed).await?;
        schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&"declined")?).await?;
        work(&worker).await?.complete(Outcome::Failed { reason: None }).await?;
        schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&"unapproved")?).await?;
        assert_matches!(work(&worker).await?.wait("approved", PositiveDuration::week()).await, Err(Pause::Suspended), "an approval nobody sent");
        worker.close().await?;
        let open = schema.queue(ORDERS).typed().send(&pool, &order("open")?).await?;
        schema.queue(ORDERS).signal(&pool, "shipped", &1).await?;
        schema.queue(MAIL).typed().send(&pool, &NewJob::new(&"welcome")?).await?;
        schema.queue(EVENTS).typed().send(&pool, &NewJob::new(&"read")?).await?;
        for group in GROUPS {
            let reader = jobs.stream(EVENTS.to_owned(), group.to_owned(), InitialPosition::Start, WorkerConfig::default());
            work(&reader).await?.complete(Outcome::Completed).await?;
            reader.close().await?;
        }
        for number in 0..2 {
            schema.queue(EVENTS).typed().send(&pool, &NewJob::new(&number)?).await?;
        }
        sqlx::query("ANALYZE").execute(&pool).await?;
        let name = pool.connect_options().get_database().ok_or("the original has a name")?.to_owned();
        pool.close().await;
        let copy = unique("copy").replace('-', "_");
        server.administer(format!("CREATE DATABASE {copy} TEMPLATE {name}")).await?;
        sqlx::query("UPDATE jobs.installation SET clock_read_at = clock_read_at + interval '1 hour'").execute(&server.connect(&copy)).await?;
        Ok(Self { pool: server.connect(&name), copy: server.connect(&copy), paid, open })
    }

    async fn fork(&self, history: History) -> Result<BTreeMap<String, Discarded>, JobsError> {
        let mut transaction = self.copy.begin().await?;
        let discarded = Schema::default().fork(&mut transaction, history).await?;
        transaction.commit().await?;
        Ok(discarded)
    }

    async fn dropped(self, server: &SharedServer) -> Result<(), sqlx::Error> {
        server.drop_database(&self.copy).await?;
        server.drop_database(&self.pool).await
    }
}

fn order(key: &str) -> serde_json::Result<NewJob<&str>> { Ok(NewJob::new(&key)?.with_retained_key(key.to_owned(), PositiveDuration::week())) }

fn discarded<const QUEUES: usize>(counts: [(&str, [u64; 4]); QUEUES]) -> BTreeMap<String, Discarded> {
    counts.map(|(queue, [jobs, dead_letters, messages, records])| (queue.to_owned(), Discarded { jobs, dead_letters, messages, records })).into()
}

async fn origin(pool: &PgPool) -> Result<Uuid, sqlx::Error> { sqlx::query_scalar("SELECT origin FROM jobs.installation").fetch_one(pool).await }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_forked_copy_repeats_nothing_and_leaves_the_original_its_work() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let original = Original::copied(&server).await?;
    assert_eq!(original.fork(History::Keep).await?, discarded([(EVENTS, [0, 0, 0, 2]), (MAIL, [0, 0, 1, 0]), (ORDERS, [2, 1, 0, 0])]));
    assert_ne!(origin(&original.copy).await?, origin(&original.pool).await?, "receivers tell the two apart");
    let is_passing = sqlx::query_scalar::<_, bool>("SELECT jobs.now() <= clock_timestamp()").fetch_one(&original.copy).await?;
    assert!(is_passing, "the time of the copy stands still until its server reaches the clock of the original");
    assert_eq!(schema.queue(ORDERS).typed().send(&original.copy, &order("paid")?).await?, original.paid, "a finished job keeps its key");
    let reopened = schema.queue(ORDERS).typed().send(&original.copy, &order("open")?).await?;
    assert_ne!(reopened, original.open, "the key of a job that was left out is free");
    schema.queue(EVENTS).typed().send(&original.copy, &NewJob::new(&"new")?).await?;
    let copied = Postgres::new(original.copy.clone(), schema.clone());
    let orders = copied.queue(ORDERS.to_owned(), WorkerConfig::default());
    assert_eq!(work(&orders).await?.envelope().lease.id, reopened, "the copy's own job is its only one");
    assert!(timeout(Duration::from_millis(500), orders.poll(1)).await.is_err(), "the copy handed out another job");
    for group in GROUPS {
        let reader = copied.stream(EVENTS.to_owned(), group.to_owned(), InitialPosition::Start, WorkerConfig::default());
        assert_eq!(work(&reader).await?.envelope().decode::<&str>()?, "new", "{group} starts behind the original's records");
    }
    let originals = Postgres::new(original.pool.clone(), schema).queue(ORDERS.to_owned(), WorkerConfig::default());
    assert_eq!(work(&originals).await?.envelope().lease.id, original.open);
    Ok(original.dropped(&server).await?)
}

#[tokio::test]
async fn a_copy_without_history_keeps_definitions_alone() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let original = Original::copied(&server).await?;
    assert_eq!(original.fork(History::Discard).await?, discarded([(EVENTS, [2, 0, 0, 3]), (MAIL, [0, 0, 1, 0]), (ORDERS, [3, 1, 0, 0])]));
    let left = "SELECT (SELECT count(*) FROM jobs.job) + (SELECT count(*) FROM jobs.workflow_step) + (SELECT count(*) FROM jobs.key_claim) + (SELECT count(*) FROM jobs.signal)
                     + (SELECT count(*) FROM jobs.outbox) + (SELECT count(*) FROM jobs.stream_record) + (SELECT count(*) FROM jobs.stream_buffer)";
    assert_eq!(sqlx::query_scalar::<_, i64>(left).fetch_one(&original.copy).await?, 0, "what senders and handlers left");
    let estimates = "SELECT count(*) > 0 FROM pg_stats WHERE schemaname = 'jobs' AND concat(most_common_vals, histogram_bounds) LIKE '%paid%'";
    let samples = async |pool: &PgPool| sqlx::query_scalar::<_, bool>(estimates).fetch_one(pool).await;
    assert_eq!([samples(&original.pool).await?, samples(&original.copy).await?], [true, false], "whether the planner's statistics of the original and of its copy hold the key of an order");
    let groups = sqlx::query_scalar::<_, String>("SELECT name FROM jobs.consumer_group ORDER BY name").fetch_all(&original.copy).await?;
    assert_eq!((schema.queues(&original.copy).await?.len(), groups), (3, GROUPS.map(str::to_owned).to_vec()));
    Ok(original.dropped(&server).await?)
}

#[tokio::test]
async fn a_copy_sends_no_scheduled_job_until_told_to_and_then_none_of_the_times_it_passed() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "nightly", &[local(ORDERS)]).await?;
    let jobs = Postgres::new(pool.clone(), schema.clone());
    let nightly = || Ok::<_, Box<dyn Error>>(jobs.queue(ORDERS.to_owned(), WorkerConfig { schedules: vec!["0 3 * * *".parse::<Cron>()?.into()], ..WorkerConfig::default() }));
    let rewind = "WITH passed AS (UPDATE jobs.schedule SET last_scheduled_at = last_scheduled_at - interval '2 days')
                  UPDATE jobs.installation SET schedules_from = schedules_from - interval '2 days' WHERE schedules_from < 'infinity'";
    let sent = async |within: Duration| {
        let worker = nightly()?;
        let due = timeout(within, worker.poll(1)).await.ok().transpose()?.flatten();
        let is_sent = due.is_some();
        if let Some(delivery) = due {
            delivery.envelope().decode::<Timestamp>()?;
            delivery.complete(Outcome::Completed).await?;
        }
        worker.close().await?;
        sqlx::query(rewind).execute(&pool).await?;
        Ok::<_, Box<dyn Error>>(is_sent)
    };
    let (long, short) = (Duration::from_secs(60), Duration::from_millis(500));
    assert!(sent(long).await?, "the original sends no job for its last time");
    let mut transaction = pool.begin().await?;
    schema.fork(&mut transaction, History::Keep).await?;
    transaction.commit().await?;
    assert_eq!((sent(short).await?, schema.statistics(&pool).await?.runs_schedules), (false, false), "jobs of the copy for a time that passed, and whether it says that its schedules run");
    assert_eq!([schema.run_schedules(&pool, true).await?, schema.run_schedules(&pool, true).await?], [true, false], "turning them on twice");
    assert_eq!((sent(short).await?, schema.statistics(&pool).await?.runs_schedules), (false, true), "jobs for the times that passed while schedules were off");
    assert!(sent(long).await?, "no job for a time that passed since");
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_schema_that_cannot_fork_is_refused_and_a_database_without_one_has_nothing_to_leave_out() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = server.pool("forks").await?;
    let mut transaction = pool.begin().await?;
    assert_eq!(schema.fork(&mut transaction, History::Discard).await?, BTreeMap::new());
    schema.reconcile(&mut transaction, None).await?;
    sqlx::query("DROP FUNCTION jobs.fork").execute(&mut *transaction).await?;
    assert_eq!(schema.fork(&mut transaction, History::Discard).await.err().and_then(|refusal| refusal.code()), Some(ErrorCode::Refused));
    transaction.rollback().await?;
    Ok(server.drop_database(&pool).await?)
}
