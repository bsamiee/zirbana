use core::{error::Error, fmt::Debug, ops::Range, pin::pin};

use serde::Serialize;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;
use zirbana_jobs::postgres::schema::{QueueDefinition, Schema, StreamStorage};
use zirbana_jobs::postgres::{Queue, Stream};
use zirbana_jobs::{ErrorCode, InitialPosition, JobsError, NewJob, Postgres, Worker, WorkerConfig};
use zirbana_jobs_tests::postgres::{installed, stream};
use zirbana_postgres_tests::{Database, SharedServer, until};

// --- [MODULES] -------------------------------------------------------------------------

mod bindings;
mod copies;
mod delivery;
mod installation;
mod moves;
mod queue;
mod queues;
mod relay;
mod streams;
mod typescript;

// --- [FIXTURES] ------------------------------------------------------------------------

const ORDERS: &str = "orders";
const EVENTS: &str = "events";
const MAIL: &str = "mail";

struct Jobs {
    postgres: Postgres,
    database: Database,
}

impl Jobs {
    async fn of(queues: &[QueueDefinition]) -> Result<Self, Box<dyn Error>> {
        let database = installed(&SharedServer::of_this_run()?, "jobs", queues).await?;
        Ok(Self { postgres: Postgres::new(database.pool.clone(), Schema::default()), database })
    }

    fn pool(&self) -> &PgPool { self.postgres.pool() }

    fn schema(&self) -> &Schema { self.postgres.schema() }

    fn orders(&self) -> Queue<'_> { self.schema().queue(ORDERS) }

    fn events(&self) -> Stream<'_> { self.schema().stream(EVENTS) }

    fn worker(&self, config: WorkerConfig) -> Worker { self.postgres.queue(ORDERS.to_owned(), config) }

    fn reader(&self) -> Worker { self.postgres.stream(EVENTS.to_owned(), MAIL.to_owned(), InitialPosition::Start, WorkerConfig::default()) }

    async fn send(&self, queue: &str, message: impl Serialize) -> Result<Uuid, Box<dyn Error>> { Ok(self.schema().queue(queue).typed().send(self.pool(), &NewJob::new(&message)?).await?) }

    async fn send_all(&self, queue: &str, numbers: Range<u32>) -> Result<(), Box<dyn Error>> {
        let jobs = numbers.map(|number| NewJob::new(&number)).collect::<Result<Vec<_>, _>>()?;
        Ok(self.schema().send_batch(self.pool(), jobs.iter().map(|job| (queue, job))).await.map(drop)?)
    }

    async fn maintained(&self) -> Result<(), Box<dyn Error>> { until(self.pool(), "pg_try_advisory_xact_lock(hashtextextended('jobs.maintain', 0)) AND jobs.maintain() >= '0'").await }

    async fn blocked_by<T: Debug>(&self, holding: &mut PgConnection, ending: &'static str, blocked: impl Future<Output = T>) -> Result<T, Box<dyn Error>> {
        let holder = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&mut *holding).await?;
        let mut blocked = pin!(blocked);
        tokio::select! {
            early = &mut blocked => return Err(format!("{early:?} beside a session that holds what it needs").into()),
            waiting = until(self.pool(), format!("EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND {holder} = ANY(pg_blocking_pids(pid)))")) => waiting?,
        }
        sqlx::raw_sql(ending).execute(holding).await?;
        Ok(blocked.await)
    }
}

fn events() -> QueueDefinition { stream(EVENTS, StreamStorage::default()) }

fn code<T>(answer: Result<T, JobsError>) -> Option<ErrorCode> { answer.err().and_then(|refusal| refusal.code()) }
