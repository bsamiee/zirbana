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

use super::{Postgres, begin, bounded, commit, timed_out};
use crate::errors::{Code, Fault};
use crate::leases::LEASE;
use crate::protocol::{self, PositiveDuration};

#[derive(Debug)]
struct Gathered {
    name: String,
    send: protocol::Send,
    reply: oneshot::Sender<Result<String, Fault>>,
    _permit: OwnedSemaphorePermit,
}

#[derive(Debug)]
enum Request {
    Send(Gathered),
    Flush(oneshot::Sender<()>),
}

#[derive(Debug)]
pub(super) struct Gathering {
    asks: mpsc::Sender<Request>,
    admission: Arc<Semaphore>,
    budget: u32,
    _task: AbortOnDropHandle<()>,
}

impl Gathering {
    async fn start(pool: &PgPool, changed: tokio::sync::watch::Sender<()>) -> Result<Self, Fault> {
        let limit = i32::try_from(Semaphore::MAX_PERMITS).unwrap_or(i32::MAX);
        let reading = sqlx::query_scalar::<_, i32>("SELECT least(pg_size_bytes(current_setting('work_mem')), $1::int)::int").bind(limit);
        let budget = bounded(pool, async |connection| reading.fetch_one(connection).await).await?;
        let budget = u32::try_from(budget).map_err(|source| sqlx::Error::Decode(Box::new(source)))?;
        let memory = usize::try_from(budget).unwrap_or(usize::MAX);
        let capacity = (memory / size_of::<Gathered>()).max(1);
        let (asks, asked) = mpsc::channel(capacity);
        let pool = pool.clone();
        let task = AbortOnDropHandle::new(tokio::spawn(async move {
            let mut closed = pool.close_event();
            drop(closed.do_until(gathered(pool, changed, asked)).await);
        }));
        Ok(Self { asks, admission: Arc::new(Semaphore::new(memory)), budget, _task: task })
    }
}

impl Postgres {
    pub async fn send(&self, name: &str, send: protocol::Send) -> Result<String, Fault> {
        let Self(database) = self;
        let gathering = database.gathering.get_or_try_init(|| Gathering::start(&database.pool, database.changed.clone())).await?;
        let permits = u32::try_from(cost(name, &send)).unwrap_or(u32::MAX).min(gathering.budget);
        let permit = gathering.admission.clone().acquire_many_owned(permits).await.map_err(|_| stopped(&database.pool))?;
        let (reply, answer) = oneshot::channel();
        gathering.asks.send(Request::Send(Gathered { name: name.to_owned(), send, reply, _permit: permit })).await.map_err(|_| stopped(&database.pool))?;
        answer.await.map_err(|_| stopped(&database.pool))?
    }

    pub async fn flush(&self) -> Result<(), Fault> {
        match self.0.gathering.get() {
            Some(gathering) => {
                let (reply, answer) = oneshot::channel();
                gathering.asks.send(Request::Flush(reply)).await.map_err(|_| stopped(&self.0.pool))?;
                answer.await.map_err(|_| stopped(&self.0.pool))
            }
            None => Ok(()),
        }
    }
}

fn stopped(pool: &PgPool) -> Fault { if pool.is_closed() { sqlx::Error::PoolClosed.into() } else { Fault::Ended { source: None } } }

fn cost(name: &str, send: &protocol::Send) -> usize {
    let payload = send.payload.get().len();
    let key = send.key.as_ref().map_or(0, String::len);
    let headers = send.headers.iter().map(|(header, value)| header.len().saturating_add(value.len()).saturating_mul(6).saturating_add(6)).fold(0, usize::saturating_add);
    size_of::<Gathered>().saturating_add(name.len()).saturating_add(payload).saturating_add(key).saturating_add(headers)
}

pub async fn send<'executor>(executor: impl PgExecutor<'executor>, name: &str, send: &protocol::Send) -> Result<String, Fault> { Ok(sending(name, send).fetch_one(executor).await?.to_string()) }

fn sending<'row>(name: &'row str, send: &'row protocol::Send) -> QueryScalar<'row, sqlx::Postgres, Uuid, PgArguments> {
    let protocol::Send { payload, key, delay, headers } = send;
    sqlx::query_scalar("SELECT zirbana.send($1, $2::json, $3, $4, $5)").bind(name).bind(payload.get()).bind(key.as_deref()).bind(delay.map(PositiveDuration::get)).bind(Json(headers))
}

pub async fn send_batch<'executor, 'row>(executor: impl PgExecutor<'executor>, rows: impl Iterator<Item = (&'row str, &'row protocol::Send)> + Clone + 'row) -> Result<Vec<String>, Fault> {
    Ok(carried(rows).fetch_all(executor).await?.into_iter().map(|id| id.to_string()).collect())
}

fn carried<'row>(rows: impl Iterator<Item = (&'row str, &'row protocol::Send)> + Clone + 'row) -> QueryScalar<'row, sqlx::Postgres, Uuid, PgArguments> {
    sqlx::query_scalar(
        "SELECT zirbana.send(s.name, s.message::json, s.key, s.delay, s.headers) \
         FROM unnest($1::text[], $2::text[], $3::text[], $4::interval[], $5::jsonb[]) \
         WITH ORDINALITY AS s (name, message, key, delay, headers, n) ORDER BY s.n",
    )
    .bind(rows.clone().map(|(name, _)| name).bind_iter())
    .bind(rows.clone().map(|(_, message)| message.payload.get()).bind_iter())
    .bind(rows.clone().map(|(_, message)| message.key.as_deref()).bind_iter())
    .bind(rows.clone().map(|(_, message)| message.delay.map(PositiveDuration::get)).bind_iter())
    .bind(rows.map(|(_, message)| Json(&message.headers)).bind_iter())
}

async fn gathered(pool: PgPool, changed: tokio::sync::watch::Sender<()>, mut asked: mpsc::Receiver<Request>) {
    let parallel = usize::try_from(pool.options().get_max_connections()).unwrap_or(usize::MAX);
    let mut requests = Vec::new();
    let capacity = asked.max_capacity();
    while asked.recv_many(&mut requests, capacity).await != 0 {
        let mut batch = Vec::new();
        for request in core::mem::take(&mut requests) {
            match request {
                Request::Send(row) => batch.push(row),
                Request::Flush(reply) => {
                    if !batch.is_empty() {
                        deliver(&pool, &changed, parallel, &mut batch).await;
                    }
                    let _acknowledged = reply.send(());
                }
            }
        }
        if !batch.is_empty() {
            deliver(&pool, &changed, parallel, &mut batch).await;
        }
    }
}

async fn deliver(pool: &PgPool, changed: &tokio::sync::watch::Sender<()>, parallel: usize, batch: &mut Vec<Gathered>) {
    let reading = carried(batch.iter().map(|row| (row.name.as_str(), &row.send)));
    match commit_rows(pool, reading).await {
        Ok((ids, committed)) => reply_batch(changed, batch.drain(..), ids, &committed),
        Err(error) if batch.len() > 1 && isolatable(&error) => {
            let single = batch.split_first().is_some_and(|(first, rest)| rest.iter().all(|row| row.name == first.name));
            if single && channel_wide(&error) {
                reply_error(batch.drain(..), &error);
            } else if single {
                send_each(pool, changed, batch.drain(..)).await;
            } else {
                let mut channels = BTreeMap::<String, Vec<Gathered>>::new();
                for row in batch.drain(..) {
                    channels.entry(row.name.clone()).or_default().push(row);
                }
                stream::iter(channels.into_values()).map(|rows| send_channel(pool, changed, rows)).buffer_unordered(parallel).for_each(|()| core::future::ready(())).await;
            }
        }
        Err(error) => reply_error(batch.drain(..), &error),
    }
}

async fn send_channel(pool: &PgPool, changed: &tokio::sync::watch::Sender<()>, rows: Vec<Gathered>) {
    if rows.len() > 1 {
        let query = carried(rows.iter().map(|row| (row.name.as_str(), &row.send)));
        match commit_rows(pool, query).await {
            Ok((ids, committed)) => return reply_batch(changed, rows, ids, &committed),
            Err(error) if isolatable(&error) && !channel_wide(&error) => {}
            Err(error) => return reply_error(rows, &error),
        }
    }
    send_each(pool, changed, rows).await;
}

async fn send_each(pool: &PgPool, changed: &tokio::sync::watch::Sender<()>, rows: impl IntoIterator<Item = Gathered>) {
    for row in rows {
        let result = commit_rows(pool, sending(&row.name, &row.send)).await.and_then(|(ids, committed)| {
            let id = ids.into_iter().next().ok_or(sqlx::Error::RowNotFound)?;
            sent(id, committed)
        });
        result.is_ok().then(|| changed.send_replace(()));
        drop(row.reply.send(result));
    }
}

fn reply_batch(changed: &tokio::sync::watch::Sender<()>, rows: impl IntoIterator<Item = Gathered>, ids: Vec<Uuid>, committed: &Result<(), Fault>) {
    (!ids.is_empty() && committed.is_ok()).then(|| changed.send_replace(()));
    let mut ids = ids.into_iter();
    rows.into_iter().for_each(|row| {
        let result = ids.next().ok_or_else(|| Fault::from(sqlx::Error::RowNotFound)).and_then(|id| sent(id, committed.clone()));
        drop(row.reply.send(result));
    });
}

fn reply_error(rows: impl IntoIterator<Item = Gathered>, error: &Fault) { rows.into_iter().for_each(|row| drop(row.reply.send(Err(error.clone())))); }

fn isolatable(error: &Fault) -> bool {
    matches!(error, Fault::Store { code: Code::Refused | Code::Unknown | Code::Misdirected | Code::Unfit | Code::Diverged, source } if source.as_database_error().is_some())
}

fn channel_wide(error: &Fault) -> bool {
    match error {
        Fault::Store { code: Code::Unknown | Code::Misdirected, .. } => true,
        Fault::Store { source, .. } => source.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref() == Some("42501"),
        _ => false,
    }
}

async fn commit_rows(pool: &PgPool, query: QueryScalar<'_, sqlx::Postgres, Uuid, PgArguments>) -> Result<(Vec<Uuid>, Result<(), Fault>), Fault> {
    let mut transaction = begin(pool).await?;
    let ids = tokio::time::timeout(LEASE, query.fetch_all(&mut *transaction)).await.map_err(timed_out)??;
    Ok((ids, commit(transaction).await))
}

fn sent(id: Uuid, committed: Result<(), Fault>) -> Result<String, Fault> {
    let id = id.to_string();
    match committed {
        Ok(()) => Ok(id),
        Err(Fault::CommitUnknown { source }) => Err(Fault::SendUnconfirmed { id, source }),
        Err(error) => Err(error),
    }
}
