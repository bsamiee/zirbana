use core::{iter, slice};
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

use super::Database;
use crate::WorkerError;
use crate::messages::{self, PositiveDuration};
use crate::task::Spawned;

#[derive(Debug)]
struct Gathered {
    name: String,
    send: messages::Send,
    reply: oneshot::Sender<Result<String, WorkerError>>,
    permit: OwnedSemaphorePermit,
}

#[derive(Debug)]
struct Gathering {
    asks: mpsc::UnboundedSender<Gathered>,
    admission: Arc<Semaphore>,
    budget: u32,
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
            let budget = sqlx::query_scalar::<_, i32>("SELECT least(pg_size_bytes(current_setting('work_mem')), $1::int)::int").bind(limit).fetch_one(pool).await?;
            u32::try_from(budget).map_err(|source| WorkerError::from(sqlx::Error::Decode(Box::new(source))))
        };
        self.budget.get_or_try_init(read).await.copied()
    }
}

#[derive(Debug)]
pub struct Sender(Arc<Database>);

impl Sender {
    pub fn new(url: &str) -> Result<Self, WorkerError> { Database::opened(url).map(Self) }

    pub async fn send(&self, name: &str, send: messages::Send) -> Result<String, WorkerError> {
        let Self(database) = self;
        let budget = database.gathering.budget(&database.pool).await?;
        let gathering = database.gathering.senders.get_or_init(|| {
            let (asks, asked) = mpsc::unbounded_channel();
            let task = Spawned::new(database.gathering.runtime.spawn(gathered(database.pool.clone(), budget, asked)));
            Gathering { asks, admission: Arc::new(Semaphore::new(usize::try_from(budget).unwrap_or(usize::MAX))), budget, task }
        });
        let permits = u32::try_from(send.cost(name)).map_or(gathering.budget, |cost| cost.min(gathering.budget));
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

pub async fn send<'executor>(executor: impl PgExecutor<'executor>, name: &str, send: &messages::Send) -> Result<String, WorkerError> {
    let messages::Send { payload, key, delay, headers } = send;
    let statement = sqlx::query_scalar::<_, String>("SELECT zirbana.send($1, $2::json, $3, $4, $5)::text")
        .bind(name)
        .bind(payload.get())
        .bind(key.as_deref())
        .bind(delay.map(PositiveDuration::get))
        .bind(Json(headers));
    Ok(statement.fetch_one(executor).await?)
}

fn carried<'rows>(rows: &'rows [(String, &'rows messages::Send)]) -> QueryScalar<'rows, sqlx::Postgres, String, PgArguments> {
    let (names, payloads, keys, delays, headers) = rows
        .iter()
        .map(|(name, messages::Send { payload, key, delay, headers })| (name.as_str(), payload.get(), key.as_deref(), delay.map(PositiveDuration::get), Json(headers)))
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

async fn gathered(pool: PgPool, budget: u32, asked: mpsc::UnboundedReceiver<Gathered>) {
    async fn sent(pool: &PgPool, batch: Vec<Gathered>) {
        let (rows, replies) = batch.into_iter().map(|Gathered { name, send, reply, permit }| ((name, send), (reply, permit))).unzip::<_, _, Vec<_>, Vec<_>>();
        let borrowed = rows.iter().map(|(name, send)| (name.clone(), send)).collect::<Vec<_>>();
        let answers: Vec<Result<String, WorkerError>> = match carried(&borrowed).fetch_all(pool).await.map_err(WorkerError::from) {
            Ok(ids) => ids.into_iter().map(Ok).collect(),
            Err(failure) if rows.len() == 1 || failure.transient() => iter::repeat_n(failure, rows.len()).map(Err).collect(),
            Err(_refused) => join_all(borrowed.iter().map(|row| carried(slice::from_ref(row)).fetch_one(pool))).await.into_iter().map(|sent| sent.map_err(WorkerError::from)).collect(),
        };
        iter::zip(replies, answers).for_each(|((reply, permit), answer)| {
            drop(permit);
            drop(reply.send(answer));
        });
    }
    let batches = stream::unfold((asked, Vec::new()), async |(mut inbox, mut taken)| {
        let available = if taken.is_empty() { inbox.recv_many(&mut taken, usize::MAX).await } else { taken.len() };
        (available > 0).then(|| {
            let totals = taken.iter().scan(0_usize, |spent, Gathered { name, send, reply: _, permit: _ }| {
                *spent = spent.saturating_add(send.cost(name));
                Some(*spent)
            });
            let fits = totals.take_while(|&spent| spent <= budget as usize).count().max(1);
            let rest = taken.split_off(fits);
            (taken, (inbox, rest))
        })
    });
    batches.for_each(|batch| sent(&pool, batch)).await;
}
