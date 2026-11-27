use core::num::NonZero;
use core::time::Duration;
use core::{iter, mem, slice};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::{Arc, LazyLock, PoisonError};

use futures::future::join_all;
use jiff::Timestamp;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use sqlx::PgPool;
use sqlx::postgres::types::PgInterval;
use sqlx::postgres::{PgArguments, PgPoolOptions};
use sqlx::query::QueryScalar;
use sqlx::types::Json;
use tokio::runtime::{Handle, Id};
use tokio::sync::mpsc::error::SendError;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::decisions::{Cron, LEASE, Leases, Lessor, Next, Step, next, slot};
use crate::error::WorkerError;
use crate::messages::{Envelope, Message, Open, Outcome, Poll, Queue, Reason, Retry, Shutdown, Source, StoreKind, Time};

// --- [TYPES] ---------------------------------------------------------------------------

type Gathered = ((String, Option<PgInterval>, Message), oneshot::Sender<Result<String, WorkerError>>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Disposition {
    Job,
    Merged,
    Event,
    Duplicate,
    Conflict,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const VERSION: i32 = include!("postgres.version");

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Home<'name> {
    pub name: &'name str,
    pub stream: bool,
    pub retention: Duration,
}

#[derive(Debug, Clone, Copy)]
enum Call {
    Renew,
    End(Next),
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
pub struct Postgres {
    pool: PgPool,
    name: String,
    retry: Retry,
    leases: Leases,
}

impl Postgres {
    // --- [OPEN]

    pub fn new(open: &Open) -> Result<Self, WorkerError> {
        fn pooled(url: &str) -> Result<PgPool, WorkerError> {
            #[cfg_attr(dylint_lib = "rasm_lints", expect(interior_mutable_static, reason = "One pool per runtime and URL is a fact of the process"))]
            #[expect(clippy::disallowed_types, reason = "The `nonpoison` lock is a nightly feature, and no insert panics while it holds the lock")]
            static POOLS: LazyLock<std::sync::Mutex<HashMap<(Id, String), PgPool>>> = LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
            let runtime = Handle::try_current()?.id();
            let mut pools = POOLS.lock().unwrap_or_else(PoisonError::into_inner);
            match pools.entry((runtime, url.to_owned())) {
                Entry::Occupied(held) => Ok(held.get().clone()),
                Entry::Vacant(first) => Ok(first.insert(PgPoolOptions::new().max_connections(4).connect_lazy_with(url.parse()?)).clone()),
            }
        }
        let Open { source: Source::Queue(queue), timeout, retry } = open;
        let Queue::Postgres { url, name } = queue else { return Err(WorkerError::Opened { store: StoreKind::Memory }) };
        Ok(Self { pool: pooled(url)?, name: name.clone(), retry: *retry, leases: Leases::new(timeout.map(Time::get), Lessor::Database) })
    }

    // --- [WORK]

    pub async fn schedule(&self, cron: &Cron, now: Timestamp) -> Result<Option<String>, WorkerError> {
        let Some(due) = slot(cron, now, croner::Direction::Backward) else { return Ok(None) };
        let sent = sqlx::query_scalar::<_, Option<String>>("SELECT zirbana.schedule($1, $2)::text").bind(&self.name).bind(jiff_sqlx::Timestamp::from(due));
        Ok(sent.fetch_one(&self.pool).await?)
    }

    pub async fn poll(&mut self, now: Timestamp, lease: bool) -> Result<Option<Poll>, WorkerError> {
        if let Some(cancel) = self.leases.timed_out(now) {
            return Ok(Some(cancel));
        }
        self.leases.lapsed(now).for_each(drop);
        let leasing = match self.leases.stop(now) {
            Step::Answer(Some(answer)) => return Ok(Some(answer)),
            Step::Release { id, delivery } => {
                self.ended(&id, &delivery, Next::Delayed(Duration::ZERO)).await?;
                return Ok(Some(Poll::Cancel { id, reason: Reason::Shutdown }));
            }
            Step::Answer(None) => false,
            Step::Lease => lease,
        };
        self.renewed(now).await?;
        if !leasing {
            return Ok(None);
        }
        let leased = sqlx::query_as::<_, (String, String, i32, jiff_sqlx::Timestamp, String, String)>(
            "SELECT id, delivery, attempt, enqueued_at, headers::text, message \
             FROM zirbana.lease($1, $2, $3)",
        )
        .bind(&self.name)
        .bind(self.retry.attempts.get().cast_signed())
        .bind(interval(LEASE)?)
        .fetch_optional(&self.pool)
        .await?;
        let Some((id, delivery, attempt, enqueued, headers, payload)) = leased else { return Ok(None) };
        let counted = u32::try_from(attempt).and_then(NonZero::<u32>::try_from).map_err(|source| WorkerError::Attempt { attempt, source })?;
        let envelope = Envelope { id, delivery, attempt: counted, enqueued: enqueued.to_jiff(), headers: decoded(&headers)?, payload: decoded(&payload)? };
        self.leases.hand(envelope.id.clone(), envelope.delivery.clone(), envelope.attempt, now);
        Ok(Some(Poll::Work(envelope)))
    }

    pub async fn complete(&mut self, id: &str, delivery: &str, outcome: Outcome) -> Result<(), WorkerError> {
        let Some(lease) = self.leases.answered(id, delivery) else { return Ok(()) };
        let ended = next(&self.retry, lease.attempt, outcome);
        self.ended(id, delivery, ended).await
    }

    pub fn shutdown(&mut self, asked: Shutdown, now: Timestamp) { self.leases.shutdown(asked, now); }

    // --- [READ]

    pub(crate) fn due(&self, now: Timestamp) -> Option<Duration> { self.leases.due(now) }

    // --- [CALLS]

    async fn renewed(&mut self, now: Timestamp) -> Result<(), WorkerError> {
        let pool = &self.pool;
        let answers = join_all(self.leases.renewing(now).into_iter().map(async move |(id, delivery, made)| {
            let held = called(pool, &id, &delivery, Call::Renew).await;
            (id, delivery, made, held)
        }))
        .await;
        let failures = answers.into_iter().filter_map(|(id, delivery, made, held)| match held {
            Ok(true) => {
                self.leases.renewed(&id, made, now);
                None
            }
            Ok(false) => {
                self.leases.take(&id, &delivery);
                None
            }
            Err(failure) => Some(failure),
        });
        failures.reduce(|first, _later| first).map_or(Ok(()), Err)
    }

    async fn ended(&mut self, id: &str, delivery: &str, ended: Next) -> Result<(), WorkerError> {
        called(&self.pool, id, delivery, Call::End(ended)).await?;
        self.leases.take(id, delivery);
        Ok(())
    }
}

#[derive(Debug)]
pub struct Sender {
    asks: mpsc::UnboundedSender<Gathered>,
    task: JoinHandle<()>,
}

impl Drop for Sender {
    fn drop(&mut self) { self.task.abort(); }
}

impl Sender {
    pub fn new(pool: PgPool) -> Result<Self, WorkerError> {
        async fn gathered(pool: PgPool, mut asked: mpsc::UnboundedReceiver<Gathered>) {
            fn carried(rows: &[(String, Option<PgInterval>, Message)]) -> QueryScalar<'_, sqlx::Postgres, String, PgArguments> {
                let (names, payloads, keys, delays, headers) = rows
                    .iter()
                    .map(|(name, delay, Message { payload, key, delay: _, headers })| (name.as_str(), payload.get(), key.as_deref(), *delay, Json(headers)))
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
            let mut taken = Vec::new();
            while asked.recv_many(&mut taken, usize::MAX).await > 0 {
                let (rows, replies) = mem::take(&mut taken).into_iter().unzip::<_, _, Vec<_>, Vec<_>>();
                let answers: Vec<Result<String, WorkerError>> = match carried(&rows).fetch_all(&pool).await.map_err(WorkerError::from) {
                    Ok(ids) => ids.into_iter().map(Ok).collect(),
                    Err(WorkerError::Refused(_)) if rows.len() > 1 =>
                        join_all(rows.iter().map(|row| carried(slice::from_ref(row)).fetch_one(&pool))).await.into_iter().map(|sent| sent.map_err(WorkerError::from)).collect(),
                    Err(WorkerError::Store(failure)) if rows.len() > 1 =>
                        iter::repeat_n(Arc::new(failure), rows.len()).map(|source| Err(WorkerError::Gathered { sends: rows.len(), source })).collect(),
                    Err(
                        failure @ (WorkerError::Fields { expression: _, count: _ }
                        | WorkerError::Element { expression: _ }
                        | WorkerError::Cron { expression: _, source: _ }
                        | WorkerError::Opened { store: _ }
                        | WorkerError::Runtime { source: _ }
                        | WorkerError::Unentered(_)
                        | WorkerError::Version { installed: _ }
                        | WorkerError::Store(_)
                        | WorkerError::Refused(_)
                        | WorkerError::Stalled { deadline: _ }
                        | WorkerError::Answer(_)
                        | WorkerError::Attempt { attempt: _, source: _ }
                        | WorkerError::Length { length: _, source: _ }
                        | WorkerError::Gathered { sends: _, source: _ }
                        | WorkerError::Unanswered(_)
                        | WorkerError::Shared
                        | WorkerError::Task { source: _ }
                        | WorkerError::Ended),
                    ) => vec![Err(failure)],
                };
                iter::zip(replies, answers).for_each(|(reply, answer)| drop(reply.send(answer)));
            }
        }
        let (asks, asked) = mpsc::unbounded_channel();
        let task = Handle::try_current()?.spawn(gathered(pool, asked));
        Ok(Self { asks, task })
    }

    pub async fn send(&self, name: &str, message: Message) -> Result<String, WorkerError> {
        let delay = message.delay.map(Time::get).map(interval).transpose()?;
        let (reply, answer) = oneshot::channel();
        if let Err(SendError(unsent)) = self.asks.send(((name.to_owned(), delay, message), reply)) {
            drop(unsent);
        }
        answer.await?
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn install(pool: &PgPool, homes: impl IntoIterator<Item = Home<'_>>) -> Result<(), WorkerError> {
    let rows = homes.into_iter().map(|Home { name, stream, retention }| Ok((name, stream, interval(retention)?)));
    let (names, streams, retentions) = rows.collect::<Result<(Vec<_>, Vec<_>, Vec<_>), WorkerError>>()?;
    let mut transaction = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('zirbana.install', 0))").execute(&mut *transaction).await?;
    let present = sqlx::query_scalar::<_, bool>("SELECT to_regclass('zirbana.self') IS NOT NULL").fetch_one(&mut *transaction).await?;
    if present {
        let installed = sqlx::query_scalar::<_, i32>("SELECT version FROM zirbana.self").fetch_one(&mut *transaction).await?;
        (installed == VERSION).ok_or(WorkerError::Version { installed })?;
    } else {
        sqlx::query("SELECT set_config('zirbana.version', $1::text, true)").bind(VERSION).execute(&mut *transaction).await?;
        sqlx::raw_sql(include_str!("postgres.sql")).execute(&mut *transaction).await?;
    }
    sqlx::query(
        "SELECT zirbana.home(h.name, h.stream, h.retention) \
         FROM unnest($1::text[], $2::bool[], $3::interval[]) AS h (name, stream, retention)",
    )
    .bind(names)
    .bind(streams)
    .bind(retentions)
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(())
}

pub async fn transfer(source: &PgPool, home: &PgPool) -> Result<Vec<Disposition>, WorkerError> {
    #[derive(Debug, Deserialize)]
    struct Admitted {
        disposition: Disposition,
    }
    let homed = sqlx::query_scalar::<_, String>("SELECT zirbana.homed()::text").fetch_one(home).await?;
    let taken = sqlx::query_scalar::<_, String>("SELECT zirbana.take($1::json)::text").bind(homed).fetch_one(source).await?;
    let answers = sqlx::query_scalar::<_, String>("SELECT zirbana.admit($1::json)::text").bind(taken).fetch_one(home).await?;
    sqlx::query("SELECT zirbana.ack($1::json)").bind(&answers).execute(source).await?;
    Ok(decoded::<Vec<Admitted>>(&answers)?.into_iter().map(|Admitted { disposition }| disposition).collect())
}

pub async fn retire(source: &PgPool, home: &PgPool) -> Result<i64, WorkerError> {
    let origin = sqlx::query_scalar::<_, String>("SELECT origin::text FROM zirbana.self").fetch_one(source).await?;
    let (mut after, mut retired) = (None::<String>, 0);
    loop {
        let paged = sqlx::query_scalar::<_, Vec<String>>("SELECT zirbana.receipts($1::uuid, $2::uuid)::text[]").bind(&origin).bind(&after);
        let page = paged.fetch_one(home).await?;
        let Some(last) = page.last().cloned() else { return Ok(retired) };
        let settled = sqlx::query_scalar::<_, Vec<String>>("SELECT zirbana.settled($1::uuid[])::text[]").bind(page).fetch_one(source).await?;
        retired += i64::from(sqlx::query_scalar::<_, i32>("SELECT zirbana.retire($1::uuid[])").bind(settled).fetch_one(home).await?);
        after = Some(last);
    }
}

pub async fn reopen(source: &PgPool, home: &PgPool) -> Result<i32, WorkerError> {
    let homed = sqlx::query_scalar::<_, String>("SELECT zirbana.homed()::text").fetch_one(home).await?;
    Ok(sqlx::query_scalar::<_, i32>("SELECT zirbana.reopen($1::json)").bind(homed).fetch_one(source).await?)
}

pub async fn sweep(pool: &PgPool) -> Result<i32, WorkerError> { Ok(sqlx::query_scalar::<_, i32>("SELECT zirbana.swept()").fetch_one(pool).await?) }

pub async fn lift(pool: &PgPool) -> Result<bool, WorkerError> { Ok(sqlx::query_scalar::<_, bool>("SELECT zirbana.lift()").fetch_one(pool).await?) }

pub async fn log(pool: &PgPool, stream: &str) -> Result<i32, WorkerError> { Ok(sqlx::query_scalar::<_, i32>("SELECT zirbana.moved($1)").bind(stream).fetch_one(pool).await?) }

pub async fn trim(pool: &PgPool) -> Result<i64, WorkerError> {
    let doomed = sqlx::query_as::<_, (String, String, Option<String>)>("SELECT stream, part, detach FROM zirbana.doomed()").fetch_all(pool).await?;
    let mut unread = 0;
    for (stream, part, detach) in doomed {
        if let Some(statement) = detach {
            sqlx::raw_sql(sqlx::AssertSqlSafe(statement)).execute(pool).await?;
        }
        unread += sqlx::query_scalar::<_, i64>("SELECT zirbana.dropped($1, $2)").bind(stream).bind(part).fetch_one(pool).await?;
    }
    Ok(unread)
}

fn interval(length: Duration) -> Result<PgInterval, WorkerError> {
    let microseconds = i64::try_from(length.as_nanos().div_ceil(1000)).map_err(|source| WorkerError::Length { length, source })?;
    Ok(PgInterval { months: 0, days: 0, microseconds })
}

fn decoded<T>(text: &str) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: DeserializeOwned {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(text))
}

async fn called(pool: &PgPool, id: &str, delivery: &str, call: Call) -> Result<bool, WorkerError> {
    let statement = match call {
        Call::Renew => sqlx::query("SELECT zirbana.renew($1::uuid, $2::uuid, $3)").bind(id).bind(delivery).bind(interval(LEASE)?),
        Call::End(Next::Removed) => sqlx::query("SELECT zirbana.complete($1::uuid, $2::uuid)").bind(id).bind(delivery),
        Call::End(Next::Delayed(wait)) => sqlx::query("SELECT zirbana.fail($1::uuid, $2::uuid, $3, NULL)").bind(id).bind(delivery).bind(interval(wait)?),
        Call::End(Next::Dead(cause)) => sqlx::query("SELECT zirbana.fail($1::uuid, $2::uuid, NULL, $3)").bind(id).bind(delivery).bind(cause.to_string()),
    };
    match statement.execute(pool).await {
        Ok(_) => Ok(true),
        Err(sqlx::Error::Database(answer)) if answer.code().as_deref() == Some("ZW001") => Ok(false),
        Err(failure) => Err(failure.into()),
    }
}
