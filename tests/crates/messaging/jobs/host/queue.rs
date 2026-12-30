use core::error::Error;
use core::num::NonZero;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;

use proptest::prelude::{ProptestConfig, Strategy, TestCaseError};
use proptest::test_runner::TestRunner;
use sqlx::postgres::PgConnectOptions;
use sqlx::{PgConnection, PgPool};
use tokio::runtime::Builder;
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana_jobs::postgres::schema::{Schema, StreamStorage};
use zirbana_jobs::postgres::{GroupStatistics, OutboxRelay, RunningRelay};
use zirbana_jobs::{DeadLetter, GroupChange, InitialPosition, JobStatus, JobsError, Lease, NewJob, Occurrence, Postgres, Replay, Worker, WorkerConfig};
use zirbana_jobs_tests::postgres::{installed, local, receiver, remote, stream};
use zirbana_jobs_tests::{Command, Counts, Store, commands, follows};
use zirbana_postgres_tests::{SharedServer, until};

// --- [VALUES] --------------------------------------------------------------------------

const GROUP: &str = "mail";

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) struct Held {
    pub(super) pool: PgPool,
    pub(super) jobs: Postgres,
    pub(super) name: String,
}

impl Held {
    async fn twice<T>(&self, change: impl AsyncFn(&mut PgConnection) -> Result<T, JobsError>) -> Result<T, JobsError> {
        let mut undone = self.pool.begin().await?;
        drop(change(&mut undone).await);
        undone.rollback().await?;
        change(&mut *self.pool.acquire().await?).await
    }
}

impl Store for Held {
    fn worker(&self, config: WorkerConfig) -> Worker { self.jobs.queue(self.name.clone(), config) }

    async fn send<M: Clone>(&self, job: &NewJob<M>) -> Result<Uuid, JobsError> { self.twice(async |connection| self.jobs.schema().queue(&self.name).typed().send(connection, job).await).await }

    async fn signal(&self, name: &str, payload: u32) -> Result<usize, JobsError> { self.twice(async |connection| self.jobs.schema().queue(&self.name).signal(connection, name, &payload).await).await }

    async fn replay(&self, occurrence: Occurrence) -> Result<Replay, JobsError> { self.twice(async |connection| self.jobs.schema().queue(&self.name).replay(connection, occurrence).await).await }

    async fn dead_letters(&self) -> Result<Vec<DeadLetter>, JobsError> {
        sqlx::query("SELECT jobs.end_expired(ARRAY[$1], 1000)").bind(&self.name).execute(&self.pool).await?;
        self.jobs.schema().queue(&self.name).dead_letters(&self.pool, NonZero::<u16>::MAX.into()).await
    }

    async fn pass(&self, time: Duration) -> Result<(), JobsError> {
        if time >= Duration::from_secs(1) {
            let mut alone = self.pool.begin().await?;
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('jobs.maintain', 0))").execute(&mut *alone).await?;
            sqlx::query("UPDATE jobs.installation SET clock_offset = clock_offset + $1").bind(time).execute(&mut *alone).await?;
            alone.commit().await?;
        }
        Ok(())
    }

    async fn maintain(&self) -> Result<(), JobsError> {
        self.jobs.schema().maintain(&self.pool).await?;
        let mut alone = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('jobs.maintain', 0))").execute(&mut *alone).await?;
        self.jobs.schema().maintain(&mut *alone).await?;
        sqlx::query("UPDATE jobs.installation SET clock_offset = clock_offset - interval '1 hour'").execute(&mut *alone).await?;
        self.jobs.schema().maintain(&mut *alone).await?;
        Ok(alone.commit().await?)
    }

    async fn cancel(&self, id: Uuid) -> Result<Option<bool>, JobsError> { self.twice(async |connection| self.jobs.schema().queue(&self.name).cancel(connection, id).await).await.map(Some) }

    async fn complete(&self, lease: &Lease) -> Option<Result<bool, JobsError>> { Some(self.twice(async |connection| self.jobs.schema().complete(connection, lease).await).await) }

    async fn status(&self, id: Uuid) -> Result<Option<JobStatus>, JobsError> { self.jobs.schema().queue(&self.name).status(&self.pool, id).await }

    async fn counts(&self) -> Result<Option<Counts>, JobsError> {
        let held = self.jobs.schema().queue(&self.name).statistics(&self.pool).await?.queues.into_iter().next();
        let count = |number| usize::try_from(number).unwrap_or(usize::MAX);
        Ok(held.map(|held| Counts {
            ready: count(held.ready),
            delayed: count(held.delayed),
            leased: count(held.leased),
            suspended: count(held.suspended),
            dead: count(held.dead),
            ..Counts::default()
        }))
    }
}

struct Streamed(Held);

impl Store for Streamed {
    const IS_STREAM: bool = true;

    fn worker(&self, config: WorkerConfig) -> Worker { self.0.jobs.stream(self.0.name.clone(), GROUP.to_owned(), InitialPosition::Start, config) }

    async fn send<M: Clone>(&self, job: &NewJob<M>) -> Result<Uuid, JobsError> {
        let id = self.0.send(job).await?;
        while sqlx::query_scalar("SELECT EXISTS (SELECT FROM jobs.stream_buffer)").fetch_one(&self.0.pool).await? {
            self.0.jobs.schema().maintain(&self.0.pool).await?;
        }
        Ok(id)
    }

    async fn signal(&self, name: &str, payload: u32) -> Result<usize, JobsError> { self.0.signal(name, payload).await }

    async fn replay(&self, occurrence: Occurrence) -> Result<Replay, JobsError> { self.0.replay(occurrence).await }

    async fn dead_letters(&self) -> Result<Vec<DeadLetter>, JobsError> { self.0.dead_letters().await }

    async fn pass(&self, time: Duration) -> Result<(), JobsError> { self.0.pass(time).await }

    async fn maintain(&self) -> Result<(), JobsError> { self.0.maintain().await }

    async fn cancel(&self, id: Uuid) -> Result<Option<bool>, JobsError> { self.0.cancel(id).await }

    async fn complete(&self, lease: &Lease) -> Option<Result<bool, JobsError>> { self.0.complete(lease).await }

    async fn status(&self, id: Uuid) -> Result<Option<JobStatus>, JobsError> { self.0.status(id).await }

    async fn move_group(&self, to: Option<u64>) -> Result<GroupChange, JobsError> {
        let (schema, stream) = (self.0.jobs.schema(), &self.0.name);
        let target = to.map(|position| match position {
            0 => InitialPosition::Start,
            u64::MAX => InitialPosition::End,
            position => InitialPosition::At(position),
        });
        self.0
            .twice(async |connection| match target {
                Some(target) => schema.stream(stream).group(GROUP).seek(connection, target).await,
                None => schema.stream(stream).group(GROUP).delete(connection).await,
            })
            .await
    }

    async fn counts(&self) -> Result<Option<Counts>, JobsError> {
        let held = self.0.jobs.schema().queue(&self.0.name).statistics(&self.0.pool).await?.consumer_groups.into_iter().next();
        let count = |number| usize::try_from(number).unwrap_or(usize::MAX);
        Ok(Some(held.map_or_else(Counts::default, |held| Counts {
            finished_through: usize::try_from(held.oldest_unfinished.unwrap_or(held.position)).unwrap_or(usize::MAX),
            lag: count(held.lag),
            leased: count(held.leased),
            ..Counts::default()
        })))
    }
}

struct Relayed {
    source: PgPool,
    target: Held,
}

impl Relayed {
    async fn delivered<T>(&self, sent: Result<T, JobsError>) -> Result<T, JobsError> {
        until(&self.source, "NOT EXISTS (SELECT FROM jobs.outbox WHERE acknowledged_at IS NULL)").await.map_err(|_late| JobsError::WorkerStopped { source: None })?;
        sent
    }
}

impl Store for Relayed {
    const ANSWERS_SENDERS: bool = false;

    fn worker(&self, config: WorkerConfig) -> Worker { self.target.worker(config) }

    async fn send<M: Clone>(&self, job: &NewJob<M>) -> Result<Uuid, JobsError> { self.delivered(Schema::default().queue(&self.target.name).typed().send(&self.source, job).await).await }

    async fn signal(&self, name: &str, payload: u32) -> Result<usize, JobsError> { self.delivered(Schema::default().queue(&self.target.name).signal(&self.source, name, &payload).await).await }

    async fn replay(&self, occurrence: Occurrence) -> Result<Replay, JobsError> { self.target.replay(occurrence).await }

    async fn dead_letters(&self) -> Result<Vec<DeadLetter>, JobsError> { self.target.dead_letters().await }

    async fn pass(&self, time: Duration) -> Result<(), JobsError> { self.target.pass(time).await }

    async fn maintain(&self) -> Result<(), JobsError> { self.target.maintain().await }

    async fn status(&self, id: Uuid) -> Result<Option<JobStatus>, JobsError> { self.target.status(id).await }

    async fn counts(&self) -> Result<Option<Counts>, JobsError> { self.target.counts().await }
}

fn modelled<S: Store>(cases: u32, commands: &impl Strategy<Value = Vec<Command>>, open: &impl AsyncFn(&SharedServer, Held) -> Result<S, Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let opening = runtime.block_on(async {
        let server = SharedServer::of_this_run()?;
        let pool = installed(&server, "model", &[]).await?;
        Ok::<_, Box<dyn Error>>((server, Postgres::new(pool.clone(), Schema::default()), pool))
    });
    let ((server, jobs, pool), queues) = (opening?, AtomicUsize::new(0));
    TestRunner::new(ProptestConfig { max_shrink_iters: 128, max_shrink_time: 20_000, ..ProptestConfig::with_cases(cases) }).run(commands, |commands| {
        let held = Held { pool: pool.clone(), jobs: jobs.clone(), name: format!("orders-{}", queues.fetch_add(1, Ordering::Relaxed)) };
        runtime.block_on(async {
            let store = open(&server, held).await.map_err(|failure| TestCaseError::fail(failure.to_string()))?;
            Ok(follows(&store, &commands).await?)
        })
    })?;
    Ok(runtime.block_on(server.drop_database(&pool))?)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DELIVERY]

#[test]
fn a_queue_in_postgresql_follows_the_model() -> Result<(), Box<dyn Error>> {
    modelled(64, &commands(), &async |_, held| {
        Schema::default().define(&held.pool, &local(&held.name)).await?;
        Ok(held)
    })
}

#[test]
fn a_consumer_group_follows_the_model_in_the_order_of_each_key() -> Result<(), Box<dyn Error>> {
    modelled(24, &commands(), &async |_, held| {
        let storage = StreamStorage { partition_size: const { NonZero::new(4).unwrap() }, max_bytes: None };
        Schema::default().define(&held.pool, &stream(&held.name, storage)).await?;
        Ok(Streamed(held))
    })
}

#[test]
fn a_queue_behind_a_relay_follows_the_model() -> Result<(), Box<dyn Error>> {
    let sending = OnceCell::new();
    modelled(24, &commands(), &async |server, held| {
        let schema = Schema::default();
        let opening = async || {
            let source = installed(server, "source", &[]).await?;
            let [from, to] = [&source, &held.pool].map(|pool| PgConnectOptions::clone(&pool.connect_options()));
            let relaying = OutboxRelay::new(from, Schema::default()).with_destination("mail".to_owned(), to, Schema::default()).spawn();
            Ok::<_, Box<dyn Error>>((source, relaying))
        };
        let (source, _relaying): &(PgPool, RunningRelay) = sending.get_or_try_init(opening).await?;
        schema.define(&held.pool, &local(&held.name)).await?;
        schema.define(source, &remote(&held.name)).await?;
        Ok(Relayed { source: source.clone(), target: held })
    })
}

#[tokio::test]
async fn a_batch_settles_only_the_current_attempt_of_the_same_job() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "attempts", &[local("orders")]).await?;
    let id = schema.queue("orders").typed().send(&pool, &NewJob::new(&1)?).await?;
    let lease = || sqlx::query_scalar::<_, Uuid>("SELECT delivery FROM jobs.lease('orders', ARRAY[uuidv7()], 5, '1 min', NULL)").fetch_one(&pool);
    let expired = lease().await?;
    sqlx::query("UPDATE jobs.installation SET clock_offset = clock_offset + interval '1 minute'").execute(&pool).await?;
    let current = lease().await?;
    let accepted = sqlx::query_scalar::<_, Uuid>(
        "SELECT d.delivery FROM unnest($2::uuid[]) WITH ORDINALITY d(delivery, turn)
         JOIN jobs.update_deliveries(ARRAY[$1::uuid, $1], $2, '{done,done}', NULL, NULL) WITH ORDINALITY a(status, turn) USING (turn)
         WHERE a.status = 'applied'",
    )
    .bind(id)
    .bind([expired, current].as_slice())
    .fetch_all(&pool)
    .await?;
    assert_eq!(accepted, [current], "two deliveries of job {id}");
    Ok(server.drop_database(&pool).await?)
}

// --- [CLOCK]

#[tokio::test]
async fn a_store_whose_server_lost_months_counts_on_in_hours_that_every_time_zone_adds_alike() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "clock", &[]).await?;
    sqlx::query("UPDATE jobs.installation SET clock_read_at = clock_timestamp() + interval '200 days'").execute(&pool).await?;
    schema.maintain(&pool).await?;
    let ahead = "SELECT clock_offset > interval '199 days', extract(day FROM clock_offset)::int FROM jobs.installation";
    assert_eq!(sqlx::query_as::<_, (bool, i32)>(ahead).fetch_one(&pool).await?, (true, 0), "how far the store is ahead, and the calendar days in it");
    Ok(server.drop_database(&pool).await?)
}

// --- [RETENTION]

#[tokio::test]
async fn forgetting_a_destination_clears_its_last_acknowledgement() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let source = installed(&server, "sender", &[remote("orders")]).await?;
    let target = installed(&server, "receiver", &[local("orders")]).await?;
    schema.queue("orders").typed().send(&source, &NewJob::new(&1)?).await?;
    let route = receiver(&source, &target, "mail").await?;
    let batch = sqlx::query_scalar::<_, String>("SELECT batch::text FROM jobs.next_batch($1::json, NULL)").bind(&route).fetch_one(&source).await?;
    let reply = sqlx::query_scalar::<_, String>("SELECT jobs.accept_messages($1::json)::text").bind(batch).fetch_one(&target).await?;
    let mut relay = source.begin().await?;
    let pid = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid() FROM jobs.next_batch($1::json, $2::json)").bind(route).bind(reply).fetch_one(&mut *relay).await?;
    let mut forgetting = core::pin::pin!(schema.queue("orders").forget_destination(&source));
    tokio::select! {
        early = &mut forgetting => return Err(format!("destination changed with its acknowledgement still pending: {early:?}").into()),
        waiting = until(&source, format!("EXISTS (SELECT FROM pg_stat_activity WHERE {pid} = ANY(pg_blocking_pids(pid)))")) => waiting?,
    }
    relay.commit().await?;
    forgetting.await?;
    let replacement = local("orders");
    schema.define(&source, &replacement).await?;
    assert_eq!(schema.queue(&replacement.name).find(&source).await?.map(|queue| queue.definition()), Some(replacement));
    server.drop_database(&target).await?;
    Ok(server.drop_database(&source).await?)
}

#[tokio::test]
async fn an_unfinished_record_holds_the_reader_across_a_retention_gap() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let storage = StreamStorage { partition_size: const { NonZero::new(2).unwrap() }, max_bytes: Some(NonZero::<u64>::MIN) };
    let events = stream("events", storage);
    let pool = installed(&server, "gap", &[events]).await?;
    let lease = || sqlx::query_as::<_, (Uuid, i64)>("SELECT id, position FROM jobs.lease('events', ARRAY[uuidv7()], 5, '1 min', NULL, $1, true)").bind(GROUP);
    let reader = async || -> Result<GroupStatistics, Box<dyn Error>> {
        let groups = schema.statistics(&pool).await?.consumer_groups;
        let [group] = <[GroupStatistics; 1]>::try_from(groups).map_err(|groups| format!("expected one group, got {groups:?}"))?;
        Ok(group)
    };
    let job = NewJob::new(&1)?;
    schema.queue("events").typed().send(&pool, &job).await?;
    let (first, position) = lease().fetch_one(&pool).await?;
    schema.send_batch(&pool, core::iter::repeat_n(("events", &job), 4)).await?;
    schema.maintain(&pool).await?;
    schema.maintain(&pool).await?;
    let early = lease().fetch_optional(&pool).await?;
    let stalled = reader().await?;
    let limit = position + i64::from(storage.partition_size.get());
    assert_eq!((early, stalled.position, stalled.dropped, stalled.blocked, stalled.lag), (None, limit, 1, true, 4), "loss beyond the stalled reader's window is still unread");
    schema.queue("events").cancel(&pool, first).await?;
    let resumed = lease().fetch_optional(&pool).await?;
    let group = reader().await?;
    assert_eq!((resumed.map(|(_, at)| at), group.dropped, group.lag), (Some(position + 4), 3, 1), "the reader resumes at the surviving record and counts each loss once");
    Ok(server.drop_database(&pool).await?)
}
