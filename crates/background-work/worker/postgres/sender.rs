use core::iter;
use std::sync::{Arc, OnceLock};

use futures::future::join_all;
use futures::stream::{self, StreamExt};
use sqlx::postgres::PgArguments;
use sqlx::query::QueryScalar;
use sqlx::types::Json;
use sqlx::{PgExecutor, PgPool};
use tokio::runtime::Handle;
use tokio::sync::mpsc::error::SendError;
use tokio::sync::oneshot::error::RecvError;
use tokio::sync::{AcquireError, OnceCell, OwnedSemaphorePermit, Semaphore, mpsc, oneshot};

use super::{Database, bounded};
use crate::error::{Code, WorkerError};
use crate::protocol::{self, PositiveDuration};
use crate::worker::Spawned;

#[derive(Debug)]
struct Gathered {
    name: String,
    send: protocol::Send,
    reply: oneshot::Sender<Result<String, WorkerError>>,
    permit: OwnedSemaphorePermit,
}

#[derive(Debug)]
struct Gathering {
    asks: mpsc::UnboundedSender<Gathered>,
    admission: Arc<Semaphore>,
    task: Spawned,
}

#[derive(Debug)]
pub(super) struct Admission {
    runtime: Handle,
    budget: OnceCell<u32>,
    senders: OnceLock<Gathering>,
}

impl Admission {
    pub(super) fn new(runtime: Handle) -> Self { Self { runtime, budget: OnceCell::new(), senders: OnceLock::new() } }

    async fn budget(&self, pool: &PgPool) -> Result<u32, WorkerError> {
        let read = async || {
            let limit = i32::try_from(Semaphore::MAX_PERMITS).unwrap_or(i32::MAX);
            let reading = sqlx::query_scalar::<_, i32>("SELECT least(pg_size_bytes(current_setting('work_mem')), $1::int)::int").bind(limit);
            let budget = bounded(pool, async |connection| reading.fetch_one(connection).await).await?;
            u32::try_from(budget).map_err(|source| WorkerError::from(sqlx::Error::Decode(Box::new(source))))
        };
        self.budget.get_or_try_init(read).await.copied()
    }
}

#[derive(Debug)]
pub struct Sender(Arc<Database>);

impl Sender {
    pub fn new(url: &str) -> Result<Self, WorkerError> { Database::opened(url).map(Self) }

    pub async fn send(&self, name: &str, send: protocol::Send) -> Result<String, WorkerError> {
        let Self(database) = self;
        let budget = database.gathering.budget(&database.pool).await?;
        let gathering = database.gathering.senders.get_or_init(|| {
            let (asks, asked) = mpsc::unbounded_channel();
            let task = Spawned::new(database.gathering.runtime.spawn(gathered(database.pool.clone(), asked)));
            Gathering { asks, admission: Arc::new(Semaphore::new(usize::try_from(budget).unwrap_or(usize::MAX))), task }
        });
        let permits = u32::try_from(send.cost(name)).unwrap_or(u32::MAX).min(budget);
        let asked = async {
            let permit = gathering.admission.clone().acquire_many_owned(permits).await.map_err(|AcquireError { .. }| WorkerError::Ended { source: None })?;
            let (reply, answer) = oneshot::channel();
            gathering.asks.send(Gathered { name: name.to_owned(), send, reply, permit }).map_err(|SendError(_unasked)| WorkerError::Ended { source: None })?;
            answer.await.map_err(|RecvError { .. }| WorkerError::Ended { source: None })
        };
        match asked.await {
            Ok(answered) => answered,
            Err(unanswered) => gathering.task.ended(Err(unanswered)).await,
        }
    }
}

pub async fn send<'executor>(executor: impl PgExecutor<'executor>, name: &str, send: &protocol::Send) -> Result<String, WorkerError> {
    let protocol::Send { payload, key, delay, headers } = send;
    let statement = sqlx::query_scalar::<_, String>("SELECT zirbana.send($1, $2::json, $3, $4, $5)::text")
        .bind(name)
        .bind(payload.get())
        .bind(key.as_deref())
        .bind(delay.map(PositiveDuration::get))
        .bind(Json(headers));
    Ok(statement.fetch_one(executor).await?)
}

fn carried<'rows>(rows: impl Iterator<Item = &'rows Gathered>) -> QueryScalar<'rows, sqlx::Postgres, String, PgArguments> {
    let (names, payloads, keys, delays, headers) = rows
        .map(|Gathered { name, send: protocol::Send { payload, key, delay, headers }, .. }| (name.as_str(), payload.get(), key.as_deref(), delay.map(PositiveDuration::get), Json(headers)))
        .collect::<(Vec<_>, Vec<_>, Vec<_>, Vec<_>, Vec<_>)>();
    sqlx::query_scalar(
        "SELECT zirbana.send(s.name, s.message::json, s.key, s.delay, s.headers)::text \
         FROM unnest($1::text[], $2::text[], $3::text[], $4::interval[], $5::jsonb[]) \
         WITH ORDINALITY AS s (name, message, key, delay, headers, n) ORDER BY s.n",
    )
    .bind(names)
    .bind(payloads)
    .bind(keys)
    .bind(delays)
    .bind(headers)
}

async fn gathered(pool: PgPool, asked: mpsc::UnboundedReceiver<Gathered>) {
    let parallel = usize::try_from(pool.options().get_max_connections()).unwrap_or(usize::MAX);
    stream::unfold(asked, async |mut inbox| {
        let mut batch = Vec::new();
        (inbox.recv_many(&mut batch, usize::MAX).await != 0).then_some((batch, inbox))
    })
    .for_each(|batch| {
        let pool = &pool;
        async move {
            let reading = carried(batch.iter());
            let answers: Vec<Result<String, WorkerError>> = match bounded(pool, async |connection| reading.fetch_all(connection).await).await {
                Ok(ids) => ids.into_iter().map(Ok).collect(),
                Err(failure @ sqlx::Error::Database(_)) if batch.len() > 1 && !Code::from(&failure).transient() => {
                    let mut sent = Vec::with_capacity(batch.len());
                    for chunk in batch.chunks(parallel) {
                        sent.extend(join_all(chunk.iter().map(async |row| bounded(pool, async |connection| send(connection, &row.name, &row.send).await).await)).await);
                    }
                    sent
                }
                Err(failure) => iter::repeat_n(WorkerError::from(failure), batch.len()).map(Err).collect(),
            };
            iter::zip(batch, answers).for_each(|(Gathered { reply, permit, .. }, answer)| {
                drop(permit);
                drop(reply.send(answer));
            });
        }
    })
    .await;
}
