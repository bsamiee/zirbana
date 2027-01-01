use core::error::Error;
use core::fmt::Debug;
use core::num::NonZero;
use core::ops::Range;
use core::pin::pin;
use core::time::Duration;

use futures::future::OptionFuture;
use serde::Serialize;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{AssertSqlSafe, Decode, PgConnection, PgPool, Type};
use uuid::Uuid;
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueLocation, QueueStorage, Schema, StreamStorage};
use zirbana_jobs::postgres::{OutboxRelay, Queue, Stream};
use zirbana_jobs::{InitialPosition, Lease, NewJob, PositiveDuration, Postgres, Worker, WorkerConfig};
use zirbana_postgres_tests::{Database, SharedServer, until};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Jobs {
    pub postgres: Postgres,
    database: Option<Database>,
}

impl Jobs {
    pub async fn of(queues: &[QueueDefinition]) -> Result<Self, Box<dyn Error>> {
        let database = SharedServer::of_this_run()?.database("jobs").await?;
        Self::installed(database.pool.clone(), Some(database), queues).await
    }

    pub async fn at(port: NonZero<u16>, name: &str, queues: &[QueueDefinition]) -> Result<Self, Box<dyn Error>> {
        sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE {name}"))).execute(&trusted(port, "postgres")).await?;
        Self::installed(trusted(port, name), None, queues).await
    }

    pub async fn copy(&self) -> Result<Self, Box<dyn Error>> {
        let Database { name, server, .. } = self.database.as_ref().ok_or("a database of the shared server")?;
        let copy = server.reserve("copy");
        for statement in [
            format!("ALTER DATABASE {name} ALLOW_CONNECTIONS false"),
            format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{name}'"),
            format!("CREATE DATABASE {} TEMPLATE {name}", copy.name),
            format!("ALTER DATABASE {name} ALLOW_CONNECTIONS true"),
        ] {
            server.administer(statement).await?;
        }
        Ok(Self { postgres: Postgres::new(copy.pool.clone(), self.schema().clone()), database: Some(copy) })
    }

    pub fn pool(&self) -> &PgPool { self.postgres.pool() }
    pub fn schema(&self) -> &Schema { self.postgres.schema() }
    pub fn login(&self) -> PgConnectOptions { PgConnectOptions::clone(&self.pool().connect_options()) }
    pub fn queue<'queue>(&'queue self, name: &'queue str) -> Queue<'queue> { self.schema().queue(name) }
    pub fn stream<'stream>(&'stream self, name: &'stream str) -> Stream<'stream> { self.schema().stream(name) }
    pub fn worker(&self, queue: &str, config: WorkerConfig) -> Worker { self.postgres.queue(queue.to_owned(), config) }
    pub fn reader(&self, stream: &str, group: &str) -> Worker { self.postgres.stream(stream.to_owned(), group.to_owned(), InitialPosition::Start, WorkerConfig::default()) }

    pub async fn execute(&self, statements: impl Into<String>) -> Result<(), sqlx::Error> { sqlx::raw_sql(AssertSqlSafe(statements.into())).execute(self.pool()).await.map(drop) }

    pub async fn value<T>(&self, query: impl Into<String>) -> Result<T, sqlx::Error>
    where T: for<'row> Decode<'row, sqlx::Postgres> + Type<sqlx::Postgres> + Send + Unpin {
        sqlx::query_scalar(AssertSqlSafe(query.into())).fetch_one(self.pool()).await
    }

    pub async fn send(&self, queue: &str, message: impl Serialize) -> Result<Uuid, Box<dyn Error>> { Ok(self.queue(queue).typed().send(self.pool(), &NewJob::new(&message)?).await?) }

    pub async fn send_all(&self, queue: &str, numbers: Range<u32>) -> Result<(), Box<dyn Error>> {
        let jobs = numbers.map(|number| NewJob::new(&number)).collect::<Result<Vec<_>, _>>()?;
        Ok(self.schema().send_batch(self.pool(), jobs.iter().map(|job| (queue, job))).await.map(drop)?)
    }

    pub async fn lease(&self, queue: &str, group: Option<&str>, WorkerConfig { version, origin, retry, lease, .. }: &WorkerConfig) -> Result<Option<Lease>, sqlx::Error> {
        let leasing = sqlx::query_as::<_, (Uuid, Uuid, i32)>(
            "SELECT job.* FROM json_array_elements(jobs.lease($1, ARRAY[uuidv7()], $2, $3, $4, coalesce($5, ''), $6, $7, $8)->'grants') lease
            CROSS JOIN LATERAL json_to_record(lease->'envelope') job (id uuid, delivery uuid, attempt int)",
        );
        let leasing = leasing.bind(queue).bind(retry.attempts.get().cast_signed()).bind(lease.get()).bind(version).bind(group).bind(group.map(|_| "start"));
        let origin = origin.as_ref();
        let leased = leasing.bind(origin.map(|origin| &origin.process)).bind(origin.map(|origin| &origin.release)).fetch_optional(self.pool()).await?;
        Ok(leased.and_then(|(id, delivery, attempt)| Some(Lease { id, delivery, attempt: NonZero::new(attempt.cast_unsigned())? })))
    }

    pub async fn payloads(&self, queue: &str) -> Result<Vec<String>, sqlx::Error> {
        const STORED: &str = "SELECT payload #>> '{}' FROM (
            SELECT message, visible_at, id FROM jobs.job WHERE queue = $1 AND stream_group = ''
            UNION ALL SELECT payload, sent_at, id FROM jobs.stream_record WHERE stream = $1
            UNION ALL SELECT payload, sent_at, id FROM jobs.stream_buffer WHERE stream = $1) stored (payload, at, id) ORDER BY at, id";
        sqlx::query_scalar(STORED).bind(queue).fetch_all(self.pool()).await
    }

    pub async fn handled(&self, queue: &str) -> Result<Vec<String>, sqlx::Error> {
        const FINISH: &str = "SELECT jobs.finish(array_agg(ROW(id, NULL, 'done', NULL)::jobs.settlement)) FROM jobs.job WHERE queue = $1 HAVING count(*) > 0";
        const DELETE: &str = "WITH gone AS (DELETE FROM jobs.job WHERE queue = $1 RETURNING *) SELECT message #>> '{}' FROM gone ORDER BY enqueued_at, id";
        sqlx::query(FINISH).bind(queue).execute(self.pool()).await?;
        sqlx::query_scalar(DELETE).bind(queue).fetch_all(self.pool()).await
    }

    pub async fn age(&self, by: Duration) -> Result<(), sqlx::Error> { self.execute(aged(by)).await }
    pub async fn maintained(&self) -> Result<(), Box<dyn Error>> { until(self.pool(), "pg_try_advisory_xact_lock(hashtextextended('jobs.maintain', 0)) AND jobs.maintain() >= '0'").await }

    pub async fn blocked_by<T: Debug>(&self, holding: &mut PgConnection, ending: &'static str, blocked: impl Future<Output = T>) -> Result<T, Box<dyn Error>> {
        let holder = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&mut *holding).await?;
        let mut blocked = pin!(blocked);
        tokio::select! {
            early = &mut blocked => return Err(format!("{early:?} beside a session that holds what it needs").into()),
            waiting = until(self.pool(), format!("EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND {holder} = ANY(pg_blocking_pids(pid)))")) => waiting?,
        }
        sqlx::raw_sql(ending).execute(holding).await?;
        Ok(blocked.await)
    }

    pub async fn relay(&self, destinations: impl IntoIterator<Item = (&str, &Self)>) -> Result<(), Box<dyn Error>> {
        relay(&self.login(), destinations.into_iter().map(|(name, database)| (name.to_owned(), database.login()))).await
    }

    pub async fn exchange(&self, target: &Self, destination: &str, reply: Option<String>) -> Result<Option<String>, sqlx::Error> {
        let asking = sqlx::query_scalar::<_, Option<String>>("SELECT batch::text FROM jobs.next_batch($1, $2::json)").bind(destination).bind(reply);
        let accepting = |batch: String| sqlx::query_scalar("SELECT jobs.accept_messages($1::json)::text").bind(batch).fetch_one(target.pool());
        OptionFuture::from(asking.fetch_one(self.pool()).await?.map(accepting)).await.transpose()
    }

    async fn installed(pool: PgPool, database: Option<Database>, queues: &[QueueDefinition]) -> Result<Self, Box<dyn Error>> {
        let jobs = Self { postgres: Postgres::new(pool, Schema::default()), database };
        jobs.schema().install(&mut *jobs.pool().acquire().await?).await?;
        for queue in queues {
            jobs.schema().define(jobs.pool(), queue).await?;
        }
        Ok(jobs)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DATABASES]

pub fn trusted(port: NonZero<u16>, database: &str) -> PgPool {
    let options = PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(port.get()).username("postgres").database(database).ssl_mode(PgSslMode::Disable);
    PgPoolOptions::new().max_connections(4).connect_lazy_with(options)
}

pub fn aged(by: Duration) -> String {
    format!(
        "DO $$ DECLARE part record; BEGIN
            PERFORM pg_advisory_xact_lock(hashtextextended('jobs.maintain', 0));
            FOR part IN SELECT c.oid::regclass AS name, string_agg(format(CASE a.atttypid
                    WHEN 'timestamptz'::regtype THEN '%1$I = %1$I - %2$L::interval'
                    ELSE '%1$I = %1$I - jobs.microseconds(%2$L) * (%1$I > 0)::int' END, a.attname, '{} microseconds'), ', ') AS times
                FROM pg_class c JOIN pg_attribute a ON a.attrelid = c.oid WHERE c.relnamespace = 'jobs'::regnamespace AND c.relkind = 'r'
                    AND (a.atttypid = 'timestamptz'::regtype OR a.attname IN ('accepted', 'accepted_position', 'pruned_accepted_position')) GROUP BY c.oid LOOP
                EXECUTE format('UPDATE %s SET %s', part.name, part.times);
            END LOOP;
            PERFORM jobs.maintain();
        END $$;",
        by.as_micros()
    )
}

pub async fn relay(source: &PgConnectOptions, destinations: impl IntoIterator<Item = (String, PgConnectOptions)>) -> Result<(), Box<dyn Error>> {
    const SETTLED: &str = "NOT EXISTS (SELECT FROM jobs.outbox WHERE settled_at IS NULL)
        AND NOT EXISTS (SELECT FROM jobs.queue q WHERE q.stage = 'sending' AND q.pruned_through > q.receipts_pruned_through
            AND NOT EXISTS (SELECT FROM jobs.outbox o WHERE o.queue = q.name AND o.refusal IS NOT NULL))";
    let relaying = OutboxRelay::spawn(source.clone().into(), destinations.into_iter().map(|(name, login)| (name, login.into())));
    let settled = until(&PgPoolOptions::new().max_connections(1).connect_lazy_with(source.clone()), SETTLED).await;
    let failures = relaying.close().await;
    settled.map_err(|late| format!("{late}, {failures:?}").into())
}

// --- [QUEUES]

pub fn stored(name: &str, stream: Option<StreamStorage>) -> QueueDefinition<QueueStorage> {
    QueueDefinition { name: name.to_owned(), address: None, senders: Vec::new(), location: QueueStorage { retention: PositiveDuration::week(), stream } }
}

pub fn local(name: &str) -> QueueDefinition {
    let QueueDefinition { name, address, senders, location } = stored(name, None);
    QueueDefinition { name, address, senders, location: QueueLocation::Local(location) }
}

pub fn remote(name: &str) -> QueueDefinition { relayed_to("mail", name) }

pub fn relayed_to(destination: &str, name: &str) -> QueueDefinition {
    QueueDefinition { location: QueueLocation::Remote { destination: Some(destination.to_owned()), receiver: None, is_stream: false }, ..local(name) }
}

pub fn stream(name: &str, storage: StreamStorage) -> QueueDefinition {
    QueueDefinition { location: QueueLocation::Local(QueueStorage { retention: PositiveDuration::week(), stream: Some(storage) }), ..local(name) }
}
