use std::collections::BTreeMap;
use std::sync::Arc;

use futures::stream::{self, StreamExt};
use sqlx::postgres::{PgArguments, PgBindIterExt};
use sqlx::query::QueryScalar;
use sqlx::types::Json;
use sqlx::{PgExecutor, PgPool};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;

use super::notifications::Subscriptions;
use super::schema::Schema;
use super::{Database, Postgres, TimeLimits, commit};
use crate::duration::PositiveDuration;
use crate::errors::{ErrorCode, JobsError};
use crate::queue::NewJob;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct SendBatcher {
    requests: mpsc::Sender<Request>,
    admission: Arc<Semaphore>,
    budget: u32,
    _task: AbortOnDropHandle<()>,
}

#[derive(Debug)]
enum Request {
    Send(QueuedSend),
    Flush(oneshot::Sender<()>),
}

#[derive(Debug)]
struct QueuedSend {
    queue: String,
    job: NewJob,
    reply: oneshot::Sender<Result<String, JobsError>>,
    _permit: OwnedSemaphorePermit,
}

struct BatchWriter {
    pool: PgPool,
    schema: Schema,
    subscriptions: Arc<Subscriptions>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Schema {
    pub async fn send<'executor>(&self, executor: impl PgExecutor<'executor>, queue: &str, job: &NewJob) -> Result<String, JobsError> {
        Ok(self.send_query(queue, job).fetch_one(executor).await?.to_string())
    }

    pub async fn send_batch<'executor, 'row>(&self, executor: impl PgExecutor<'executor>, jobs: impl Iterator<Item = (&'row str, &'row NewJob)> + Clone + 'row) -> Result<Vec<String>, JobsError> {
        Ok(self.batch_query(jobs).fetch_all(executor).await?.into_iter().map(|id| id.to_string()).collect())
    }

    fn send_query<'row>(&self, queue: &'row str, job: &'row NewJob) -> QueryScalar<'row, sqlx::Postgres, Uuid, PgArguments> {
        let NewJob { payload, key, delay, headers } = job;
        let send = sqlx::query_scalar(self.sql("SELECT jobs.send($1, $2::json, $3, $4, $5)"));
        send.bind(queue).bind(payload.get()).bind(key.as_deref()).bind(delay.map(PositiveDuration::get)).bind(Json(headers))
    }

    fn batch_query<'row>(&self, jobs: impl Iterator<Item = (&'row str, &'row NewJob)> + Clone + 'row) -> QueryScalar<'row, sqlx::Postgres, Uuid, PgArguments> {
        sqlx::query_scalar(self.sql(
            "SELECT jobs.send(s.name, s.message::json, s.key, s.delay, s.headers) \
             FROM unnest($1::text[], $2::text[], $3::text[], $4::interval[], $5::jsonb[]) \
             WITH ORDINALITY AS s (name, message, key, delay, headers, n) ORDER BY s.n",
        ))
        .bind(jobs.clone().map(|(name, _)| name).bind_iter())
        .bind(jobs.clone().map(|(_, job)| job.payload.get()).bind_iter())
        .bind(jobs.clone().map(|(_, job)| job.key.as_deref()).bind_iter())
        .bind(jobs.clone().map(|(_, job)| job.delay.map(PositiveDuration::get)).bind_iter())
        .bind(jobs.map(|(_, job)| Json(&job.headers)).bind_iter())
    }
}

// --- [BATCHING]

impl Postgres {
    pub async fn send(&self, queue: &str, job: NewJob) -> Result<String, JobsError> {
        let Self(database) = self;
        let stopped = || stopped(&database.pool);
        let batcher = database.batcher.get_or_try_init(|| SendBatcher::start(database)).await?;
        let permits = u32::try_from(memory_estimate(queue, &job)).unwrap_or(u32::MAX).min(batcher.budget);
        let permit = batcher.admission.clone().acquire_many_owned(permits).await.map_err(|_| stopped())?;
        let (reply, answer) = oneshot::channel();
        batcher.requests.send(Request::Send(QueuedSend { queue: queue.to_owned(), job, reply, _permit: permit })).await.map_err(|_| stopped())?;
        answer.await.map_err(|_| stopped())?
    }

    pub async fn flush(&self) -> Result<(), JobsError> {
        match self.0.batcher.get() {
            Some(batcher) => {
                let (reply, answer) = oneshot::channel();
                batcher.requests.send(Request::Flush(reply)).await.map_err(|_| stopped(self.pool()))?;
                answer.await.map_err(|_| stopped(self.pool()))
            }
            None => Ok(()),
        }
    }
}

fn stopped(pool: &PgPool) -> JobsError { if pool.is_closed() { sqlx::Error::PoolClosed.into() } else { JobsError::WorkerStopped { source: None } } }

fn memory_estimate(queue: &str, job: &NewJob) -> usize {
    let payload = job.payload.get().len();
    let key = job.key.as_ref().map_or(0, String::len);
    let headers = job.headers.iter().map(|(header, value)| header.len().saturating_add(value.len()).saturating_mul(6).saturating_add(6)).fold(0, usize::saturating_add);
    size_of::<QueuedSend>().saturating_add(queue.len()).saturating_add(payload).saturating_add(key).saturating_add(headers)
}

impl SendBatcher {
    async fn start(database: &Database) -> Result<Self, JobsError> {
        let limit = i32::try_from(Semaphore::MAX_PERMITS).unwrap_or(i32::MAX);
        let reading = sqlx::query_scalar::<_, i32>("SELECT least(pg_size_bytes(current_setting('work_mem')), $1::int)::int").bind(limit);
        let budget = TimeLimits::default().run(&database.pool, async |connection| reading.fetch_one(connection).await).await?;
        let budget = u32::try_from(budget).map_err(|source| sqlx::Error::Decode(Box::new(source)))?;
        let memory = usize::try_from(budget).unwrap_or(usize::MAX);
        let (requests, received) = mpsc::channel((memory / size_of::<QueuedSend>()).max(1));
        let writer = BatchWriter { pool: database.pool.clone(), schema: database.schema.clone(), subscriptions: Arc::clone(&database.subscriptions) };
        let task = AbortOnDropHandle::new(tokio::spawn(async move {
            let mut closed = writer.pool.close_event();
            drop(closed.do_until(writer.run(received)).await);
        }));
        Ok(Self { requests, admission: Arc::new(Semaphore::new(memory)), budget, _task: task })
    }
}

impl BatchWriter {
    async fn run(&self, mut received: mpsc::Receiver<Request>) {
        let mut requests = Vec::new();
        let capacity = received.max_capacity();
        while received.recv_many(&mut requests, capacity).await != 0 {
            let mut batch = Vec::new();
            for request in core::mem::take(&mut requests) {
                match request {
                    Request::Send(row) => batch.push(row),
                    Request::Flush(reply) => {
                        self.write(core::mem::take(&mut batch)).await;
                        let _acknowledged = reply.send(());
                    }
                }
            }
            self.write(batch).await;
        }
    }

    async fn write(&self, batch: Vec<QueuedSend>) {
        if batch.is_empty() {
            return;
        }
        match self.commit_batch(&batch).await {
            Ok((ids, committed)) => self.reply_batch(batch, ids, &committed),
            Err(error) if batch.len() > 1 && is_row_failure(&error) => {
                let is_single = batch.split_first().is_some_and(|(first, rest)| rest.iter().all(|row| row.queue == first.queue));
                if is_single && is_queue_failure(&error) {
                    reply_error(batch, &error);
                } else if is_single {
                    self.write_each(batch).await;
                } else {
                    let mut queues = BTreeMap::<String, Vec<QueuedSend>>::new();
                    for row in batch {
                        queues.entry(row.queue.clone()).or_default().push(row);
                    }
                    let parallel = usize::try_from(self.pool.options().get_max_connections()).unwrap_or(usize::MAX);
                    stream::iter(queues.into_values()).map(|rows| self.write_queue(rows)).buffer_unordered(parallel).for_each(|()| core::future::ready(())).await;
                }
            }
            Err(error) => reply_error(batch, &error),
        }
    }

    async fn write_queue(&self, rows: Vec<QueuedSend>) {
        if rows.len() > 1 {
            match self.commit_batch(&rows).await {
                Ok((ids, committed)) => return self.reply_batch(rows, ids, &committed),
                Err(error) if is_row_failure(&error) && !is_queue_failure(&error) => {}
                Err(error) => return reply_error(rows, &error),
            }
        }
        self.write_each(rows).await;
    }

    async fn write_each(&self, rows: Vec<QueuedSend>) {
        for row in rows {
            let result = self.commit(self.schema.send_query(&row.queue, &row.job)).await.and_then(|(ids, committed)| {
                let id = ids.into_iter().next().ok_or(sqlx::Error::RowNotFound)?;
                confirmed(id, committed)
            });
            result.is_ok().then(|| self.subscriptions.notify(&row.queue));
            drop(row.reply.send(result));
        }
    }

    async fn commit_batch(&self, rows: &[QueuedSend]) -> Result<(Vec<Uuid>, Result<(), JobsError>), JobsError> {
        self.commit(self.schema.batch_query(rows.iter().map(|row| (row.queue.as_str(), &row.job)))).await
    }

    async fn commit(&self, query: QueryScalar<'_, sqlx::Postgres, Uuid, PgArguments>) -> Result<(Vec<Uuid>, Result<(), JobsError>), JobsError> {
        let limits = TimeLimits::default();
        let mut transaction = limits.begin(&self.pool).await?;
        let ids = limits.bound(query.fetch_all(&mut *transaction)).await?;
        Ok((ids, commit(transaction).await))
    }

    fn reply_batch(&self, rows: Vec<QueuedSend>, ids: Vec<Uuid>, committed: &Result<(), JobsError>) {
        committed.is_ok().then(|| rows.chunk_by(|row, next| row.queue == next.queue).filter_map(<[_]>::first).for_each(|row| self.subscriptions.notify(&row.queue)));
        let mut ids = ids.into_iter();
        rows.into_iter().for_each(|row| {
            let result = ids.next().ok_or_else(|| JobsError::from(sqlx::Error::RowNotFound)).and_then(|id| confirmed(id, committed.clone()));
            drop(row.reply.send(result));
        });
    }
}

fn reply_error(rows: Vec<QueuedSend>, error: &JobsError) { rows.into_iter().for_each(|row| drop(row.reply.send(Err(error.clone())))); }

fn is_row_failure(error: &JobsError) -> bool {
    match error {
        JobsError::Store { code: ErrorCode::Refused | ErrorCode::UnknownQueue | ErrorCode::WrongQueueKind | ErrorCode::InvalidArgument | ErrorCode::NonDeterministic, source } =>
            source.as_database_error().is_some(),
        _ => false,
    }
}

fn is_queue_failure(error: &JobsError) -> bool {
    match error {
        JobsError::Store { code: ErrorCode::UnknownQueue | ErrorCode::WrongQueueKind, .. } => true,
        JobsError::Store { source, .. } => source.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref() == Some("42501"),
        _ => false,
    }
}

fn confirmed(id: Uuid, committed: Result<(), JobsError>) -> Result<String, JobsError> {
    let id = id.to_string();
    match committed {
        Ok(()) => Ok(id),
        Err(JobsError::CommitUnknown { source }) => Err(JobsError::SendUnconfirmed { id, source }),
        Err(error) => Err(error),
    }
}
