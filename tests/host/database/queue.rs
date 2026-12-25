use core::error::Error;
use core::num::NonZero;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;

use proptest::prelude::{ProptestConfig, Strategy, TestCaseError, any};
use proptest::sample::Index;
use proptest::test_runner::TestRunner;
use rstest::rstest;
use sqlx::postgres::PgConnectOptions;
use sqlx::{PgConnection, PgPool};
use tokio::runtime::Builder;
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana_jobs::postgres::schema::{Destination, QueueDefinition, QueueLocation, RemoteQueue, Schema, StreamStorage};
use zirbana_jobs::postgres::{OutboxRelay, RelayGroup};
use zirbana_jobs::{DeadLetter, GroupChange, InitialPosition, JobStatus, JobsError, Lease, NewJob, Operation, OperationKind, PositiveDuration, Postgres, Replay, Worker, WorkerConfig};
use zirbana_jobs_tests::{Command, Counts, Leased, Store, commands, follows};

use super::server::until;
use crate::support::shared::{self, Shared};

// --- [VALUES] --------------------------------------------------------------------------

const GROUP: &str = "mail";

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn local(name: &str) -> QueueDefinition {
    QueueDefinition { name: name.to_owned(), senders: Vec::new(), location: QueueLocation::Local { retention: PositiveDuration::week(), stream: None } }
}

pub(super) fn remote(name: &str) -> QueueDefinition {
    let destination = RemoteQueue { app: "mail".to_owned(), database: None };
    QueueDefinition { location: QueueLocation::Remote { destination, is_stream: false }, ..local(name) }
}

pub(super) fn stream(name: &str, storage: StreamStorage) -> QueueDefinition {
    QueueDefinition { location: QueueLocation::Local { retention: PositiveDuration::week(), stream: Some(storage) }, ..local(name) }
}

pub(super) async fn installed(server: &Shared, purpose: &str, queues: &[QueueDefinition]) -> Result<PgPool, Box<dyn Error>> {
    let (pool, schema) = (server.pool(purpose).await?, Schema::default());
    schema.install(&mut *pool.acquire().await?).await?;
    for queue in queues {
        schema.define(&pool, queue).await?;
    }
    Ok(pool)
}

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

    async fn send(&self, job: &NewJob) -> Result<Uuid, JobsError> { self.twice(async |connection| self.jobs.schema().send(connection, &self.name, job).await).await }

    async fn signal(&self, name: &str, payload: u32) -> Result<usize, JobsError> { self.twice(async |connection| self.jobs.schema().signal(connection, &self.name, name, &payload).await).await }

    async fn replay(&self, id: Uuid) -> Result<Replay, JobsError> { self.twice(async |connection| self.jobs.schema().replay(connection, id).await).await }

    async fn dead_letters(&self) -> Result<Vec<DeadLetter>, JobsError> { self.jobs.schema().dead_letters(&self.pool, &self.name, NonZero::<u16>::MAX).await }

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

    async fn cancel(&self, id: Uuid) -> Result<Option<bool>, JobsError> { self.twice(async |connection| self.jobs.schema().cancel(connection, &self.name, id).await).await.map(Some) }

    async fn complete(&self, lease: &Lease) -> Option<Result<bool, JobsError>> { Some(self.twice(async |connection| self.jobs.schema().complete(connection, lease).await).await) }

    async fn status(&self, id: Uuid) -> Result<Option<JobStatus>, JobsError> { self.jobs.schema().status(&self.pool, &self.name, id).await }

    async fn counts(&self) -> Result<Option<Counts>, JobsError> {
        let held = self.jobs.schema().statistics(&self.pool).await?.queues.into_iter().find(|queue| queue.name == self.name);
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

    async fn send(&self, job: &NewJob) -> Result<Uuid, JobsError> {
        let id = self.0.send(job).await?;
        while sqlx::query_scalar("SELECT EXISTS (SELECT FROM jobs.stream_buffer)").fetch_one(&self.0.pool).await? {
            self.0.jobs.schema().maintain(&self.0.pool).await?;
        }
        Ok(id)
    }

    async fn signal(&self, name: &str, payload: u32) -> Result<usize, JobsError> { self.0.signal(name, payload).await }

    async fn replay(&self, id: Uuid) -> Result<Replay, JobsError> { self.0.replay(id).await }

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
                Some(target) => schema.seek(connection, stream, GROUP, target).await,
                None => schema.delete_group(connection, stream, GROUP).await,
            })
            .await
    }

    async fn counts(&self) -> Result<Option<Counts>, JobsError> {
        let held = self.0.jobs.schema().statistics(&self.0.pool).await?.consumer_groups.into_iter().find(|group| group.stream == self.0.name);
        let count = |number| usize::try_from(number).unwrap_or(usize::MAX);
        Ok(Some(held.map_or_else(Counts::default, |held| Counts {
            position: usize::try_from(held.position).unwrap_or(usize::MAX),
            lag: count(held.lag),
            leased: count(held.leased),
            ..Counts::default()
        })))
    }
}

struct Relayed {
    source: PgPool,
    target: Held,
    _relays: RelayGroup<&'static str>,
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

    async fn send(&self, job: &NewJob) -> Result<Uuid, JobsError> { self.delivered(Schema::default().send(&self.source, &self.target.name, job).await).await }

    async fn signal(&self, name: &str, payload: u32) -> Result<usize, JobsError> { self.delivered(Schema::default().signal(&self.source, &self.target.name, name, &payload).await).await }

    async fn replay(&self, id: Uuid) -> Result<Replay, JobsError> { self.target.replay(id).await }

    async fn dead_letters(&self) -> Result<Vec<DeadLetter>, JobsError> { self.target.dead_letters().await }

    async fn pass(&self, time: Duration) -> Result<(), JobsError> { self.target.pass(time).await }

    async fn maintain(&self) -> Result<(), JobsError> { self.target.maintain().await }

    async fn status(&self, id: Uuid) -> Result<Option<JobStatus>, JobsError> { self.target.status(id).await }

    async fn counts(&self) -> Result<Option<Counts>, JobsError> { self.target.counts().await }
}

fn modelled<S: Store>(cases: u32, commands: &impl Strategy<Value = Vec<Command>>, open: &impl AsyncFn(&Shared, Held) -> Result<S, Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let opening = runtime.block_on(async {
        let server = shared::postgres().await?;
        let pool = installed(&server, "model", &[]).await?;
        Ok::<_, Box<dyn Error>>((server, Postgres::new(pool.clone(), Schema::default()), pool))
    });
    let ((server, jobs, pool), queues) = (opening?, AtomicUsize::new(0));
    TestRunner::new(ProptestConfig { max_shrink_iters: 128, ..ProptestConfig::with_cases(cases) }).run(commands, |commands| {
        let held = Held { pool: pool.clone(), jobs: jobs.clone(), name: format!("orders-{}", queues.fetch_add(1, Ordering::Relaxed)) };
        runtime.block_on(async {
            let store = open(&server, held).await.map_err(|failure| TestCaseError::fail(failure.to_string()))?;
            Ok(follows(&store, &commands).await?)
        })
    })?;
    Ok(runtime.block_on(server.dropped(&pool))?)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [MODEL]

#[test]
fn a_queue_in_postgresql_follows_the_model() -> Result<(), Box<dyn Error>> {
    modelled(64, &commands(), &async |_, held| {
        Schema::default().define(&held.pool, &local(&held.name)).await?;
        Ok(held)
    })
}

#[rstest]
fn a_worker_whose_job_ended_elsewhere_follows_the_model(#[values(OperationKind::Step, OperationKind::Sleep, OperationKind::Wait)] kind: OperationKind) -> Result<(), Box<dyn Error>> {
    let ended = any::<Index>().prop_map(|only| {
        let (lease, operation) = (Leased::InHand(only), Operation { kind, name: "paid".to_owned() });
        let asked = Command::Operate { lease, operation, delay: 3, is_replaying: false, has_result: false };
        vec![Command::Send { key: None, delay: 0 }, Command::Take { worker: 0 }, Command::Complete { lease }, asked]
    });
    modelled(1, &ended, &async |_, held| {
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
        let source = sending.get_or_try_init(async || installed(server, "source", &[]).await).await?.clone();
        schema.define(&held.pool, &local(&held.name)).await?;
        schema.define(&source, &remote(&held.name)).await?;
        let [from, to] = [&source, &held.pool].map(|pool| PgConnectOptions::clone(&pool.connect_options()));
        let mut relays = RelayGroup::default();
        relays.start("source", OutboxRelay::new(from, Schema::default()).with_destination(Destination::App("mail".to_owned()), to, Schema::default())).await;
        Ok(Relayed { source, target: held, _relays: relays })
    })
}
