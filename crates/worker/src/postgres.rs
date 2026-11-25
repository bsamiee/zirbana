//! The PostgreSQL store: the work schema of the worker's own, one SQL file in every database that names a queue or a stream, a queue's send,
//! poll, complete, and schedule over it, and the mover's steps between a source's outbox and a home: transfer, retirement, reopening after a
//! home's restore, retention, and a stream's log.
//!
//! The server's `clock_timestamp()` holds every lease, delay, and window, and the process clock a caller passes holds a handler's `timeout`, its
//! renewals, and a shutdown's grace, as the memory store's does.

use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;
use sqlx::PgPool;

use crate::decisions::{Cron, Envelope, LEASE, Message, Next, Open, Outcome, Poll, Reason, Retry, Shutdown, Source, next, renewals, shutdown, slot};
use crate::memory::Stopping;

/// The version of the work schema this worker writes and reads, the row `zirbana.self` holds.
const VERSION: i32 = 1;

/// A queue or a stream homed in a database `install` writes, its finished and dead work or its entries kept for `retention`.
#[derive(Debug, Clone, Copy)]
pub struct Home<'name> {
    pub name: &'name str,
    pub stream: bool,
    pub retention: Duration,
}

/// How a home admitted one row of a source's outbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Disposition {
    /// A job or a log entry was made of it.
    Job,
    /// A waiting job holding its key took it.
    Merged,
    /// An event of its queue was made of it.
    Event,
    /// Its id was admitted before, with the same digest.
    Duplicate,
    /// Its id was admitted before, with another digest.
    Conflict,
}

/// A failure of the PostgreSQL store.
#[derive(Debug, thiserror::Error)]
pub enum PostgresError {
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
    #[error("the database holds version {installed} of the work schema, where this worker reads version {VERSION}")]
    Version { installed: i32 },
    #[error("a worker opened on the memory store reads no PostgreSQL queue")]
    Memory,
    #[error("the server answered a message the core cannot read")]
    Answer(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("headers the core cannot write")]
    Headers(#[from] serde_json::Error),
    #[error("a number past what the server holds, or an attempt below one")]
    Range(#[from] core::num::TryFromIntError),
}

/// Installs the work schema where the database `pool` reaches holds none, and makes each of `homes` homed there.
///
/// One transaction under one lock holds both, so a second install waits on the first and changes nothing but the rows of its homes.
pub async fn install(pool: &PgPool, homes: impl IntoIterator<Item = Home<'_>>) -> Result<(), PostgresError> {
    let mut transaction = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('zirbana.install', 0))").execute(&mut *transaction).await?;
    let present = sqlx::query_scalar::<_, bool>("SELECT to_regclass('zirbana.self') IS NOT NULL").fetch_one(&mut *transaction).await?;
    if present {
        let installed = sqlx::query_scalar::<_, i32>("SELECT version FROM zirbana.self").fetch_one(&mut *transaction).await?;
        (installed == VERSION).ok_or(PostgresError::Version { installed })?;
    } else {
        sqlx::raw_sql(include_str!("postgres.sql")).execute(&mut *transaction).await?;
    }
    for Home { name, stream, retention } in homes {
        sqlx::query("SELECT zirbana.home($1, $2, $3 * interval '1 microsecond')").bind(name).bind(stream).bind(micros(retention)?).execute(&mut *transaction).await?;
    }
    transaction.commit().await?;
    Ok(())
}

/// Microseconds of `length`, the server's resolution, rounded up so nothing is visible before its time.
fn micros(length: Duration) -> Result<i64, core::num::TryFromIntError> { i64::try_from(length.as_nanos().div_ceil(1000)) }

/// `text` the server wrote, decoded as `T`, a refusal naming the path of the field it refuses.
fn decoded<T>(text: &str) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: DeserializeOwned {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(text))
}

/// Whether `failure` is the server's answer to a delivery that no longer holds its lease, `ZW001`, which a call of the core takes as a late
/// holder's and changes nothing for.
fn lapsed(failure: &sqlx::Error) -> bool { matches!(failure, sqlx::Error::Database(answer) if answer.code().as_deref() == Some("ZW001")) }

/// Nothing where `call` failed as a late holder's, and its other failures as they are.
fn held<T>(call: Result<T, sqlx::Error>) -> Result<(), sqlx::Error> {
    match call {
        Ok(_) => Ok(()),
        Err(failure) if lapsed(&failure) => Ok(()),
        Err(other) => Err(other),
    }
}

/// A lease the core holds for a running handler.
#[derive(Debug)]
struct Held {
    delivery: String,
    attempt: NonZero<u32>,
    since: Timestamp,
    /// Renewals made since `since`, none once its `timeout` cancelled it.
    renewed: Option<usize>,
}

/// One queue of a database, read and written by one worker.
#[derive(Debug)]
pub struct Postgres {
    pool: PgPool,
    name: String,
    retry: Retry,
    timeout: Option<Duration>,
    running: BTreeMap<String, Held>,
    stopping: Option<Stopping>,
}

impl Postgres {
    /// The queue of the worker `open` opens on the PostgreSQL store, in the database `pool` reaches, under the `timeout` and `retry` it states.
    pub fn new(pool: PgPool, open: Open) -> Result<Self, PostgresError> {
        let Open { source: Source::Postgres { url: _, name }, timeout, retry } = open else { return Err(PostgresError::Memory) };
        Ok(Self { pool, name, retry, timeout, running: BTreeMap::new(), stopping: None })
    }

    /// Sends `message` into this queue by `zirbana.send` and returns its id, or the id of the waiting job that holds its key.
    pub async fn send(&self, message: Message) -> Result<String, PostgresError> {
        let Message { payload, key, delay, headers } = message;
        let sent = sqlx::query_scalar::<_, String>("SELECT zirbana.send($1, $2::json, $3, $4 * interval '1 microsecond', $5::jsonb)::text")
            .bind(&self.name)
            .bind(payload.get())
            .bind(key)
            .bind(delay.map(micros).transpose()?)
            .bind(serde_json::to_string(&headers)?)
            .fetch_one(&self.pool)
            .await?;
        Ok(sent)
    }

    /// The job of the newest slot of `cron` at or before `now`, where no copy of its schedule enqueued that slot before, and none otherwise.
    pub async fn schedule(&self, cron: &Cron, now: Timestamp) -> Result<Option<String>, PostgresError> {
        let Some(due) = slot(cron, now, croner::Direction::Backward) else { return Ok(None) };
        let sent = sqlx::query_scalar::<_, Option<String>>("SELECT zirbana.schedule($1, $2)::text").bind(&self.name).bind(jiff_sqlx::Timestamp::from(due)).fetch_one(&self.pool).await?;
        Ok(sent)
    }

    /// What a binding receives at `now`, nothing while none is due, in the memory store's order: a cancel of work whose `timeout` ended, then
    /// under shutdown what its order returns, else a lease of the next visible job, each running lease renewed first where a renewal fell due.
    pub async fn poll(&mut self, now: Timestamp) -> Result<Option<Poll>, PostgresError> {
        let passed = |from: Timestamp, wait: Duration| from.checked_add(wait).is_ok_and(|due| due <= now);
        if let Some(timeout) = self.timeout
            && let Some((id, held)) = self.running.iter_mut().find(|(_, held)| held.renewed.is_some() && passed(held.since, timeout))
        {
            held.renewed = None;
            return Ok(Some(Poll::Cancel { id: id.clone(), reason: Reason::Timeout }));
        }
        self.renew(now).await?;
        match self.stopping {
            None => {}
            Some(Stopping::Ended) => return Ok(None),
            Some(Stopping::Grace { began, grace }) => {
                let elapsed = now.duration_since(began).max(SignedDuration::ZERO).unsigned_abs();
                let running = self.running.iter().find(|(_, held)| held.renewed.is_some()).map(|(id, _)| id.clone());
                let result = shutdown(grace, elapsed, running).next();
                let released = match &result {
                    Some(Poll::Cancel { id, reason: _ }) => self.running.remove_entry(id),
                    Some(Poll::Shutdown) => {
                        self.stopping = Some(Stopping::Ended);
                        None
                    }
                    Some(Poll::Work(_)) | None => None,
                };
                if let Some((id, Held { delivery, attempt: _, since: _, renewed: _ })) = released {
                    held(sqlx::query("SELECT zirbana.fail($1::uuid, $2::uuid, interval '0', NULL)").bind(id).bind(delivery).execute(&self.pool).await)?;
                }
                return Ok(result);
            }
        }
        let leased = sqlx::query_as::<_, (String, String, i32, jiff_sqlx::Timestamp, String, String)>(
            "SELECT id, delivery, attempt, enqueued_at, headers::text, message FROM zirbana.lease($1, $2::int, $3 * interval '1 microsecond')",
        )
        .bind(&self.name)
        .bind(NonZero::<i64>::from(self.retry.attempts).get())
        .bind(micros(LEASE)?)
        .fetch_optional(&self.pool)
        .await?;
        let Some((id, delivery, attempt, enqueued, headers, payload)) = leased else { return Ok(None) };
        let attempt = NonZero::<u32>::try_from(u32::try_from(attempt)?)?;
        self.running.insert(id.clone(), Held { delivery: delivery.clone(), attempt, since: now, renewed: Some(0) });
        let envelope = Envelope { id, delivery, attempt, enqueued: enqueued.to_jiff(), headers: decoded(&headers)?, payload: RawValue::from_string(payload)? };
        Ok(Some(Poll::Work(envelope)))
    }

    /// Renews each running lease whose next renewal fell due by `now`, forgetting each a renewal finds no longer held.
    async fn renew(&mut self, now: Timestamp) -> Result<(), PostgresError> {
        let mut lost = Vec::new();
        for (id, held) in &mut self.running {
            let elapsed = now.duration_since(held.since).max(SignedDuration::ZERO).unsigned_abs();
            let due = renewals(self.timeout).take_while(|offset| *offset <= elapsed).count();
            let Some(made) = held.renewed.filter(|made| *made < due) else { continue };
            held.renewed = Some(due.max(made));
            let renewed = sqlx::query("SELECT zirbana.renew($1::uuid, $2::uuid, $3 * interval '1 microsecond')").bind(id).bind(&held.delivery).bind(micros(LEASE)?).execute(&self.pool).await;
            match renewed {
                Ok(_) => {}
                Err(failure) if lapsed(&failure) => lost.push(id.clone()),
                Err(other) => return Err(other.into()),
            }
        }
        for id in lost {
            self.running.remove(&id);
        }
        Ok(())
    }

    /// Ends the work of `id` under `delivery` by `outcome` as `next` decides, changing nothing unless that delivery is the lease this core
    /// handed out and still holds it, and nothing where the handler's own transaction completed it first.
    pub async fn complete(&mut self, id: &str, delivery: &str, outcome: Outcome) -> Result<(), PostgresError> {
        let Some(attempt) = self.running.get(id).filter(|held| held.delivery == delivery).map(|held| held.attempt) else { return Ok(()) };
        self.running.remove(id);
        let ended = match next(&self.retry, attempt, outcome) {
            Next::Removed => sqlx::query("SELECT zirbana.complete($1::uuid, $2::uuid)").bind(id).bind(delivery).execute(&self.pool).await,
            Next::Delayed(wait) => sqlx::query("SELECT zirbana.fail($1::uuid, $2::uuid, $3 * interval '1 microsecond', NULL)").bind(id).bind(delivery).bind(micros(wait)?).execute(&self.pool).await,
            Next::Dead(cause) => sqlx::query("SELECT zirbana.fail($1::uuid, $2::uuid, NULL, $3)").bind(id).bind(delivery).bind(cause.to_string()).execute(&self.pool).await,
        };
        Ok(held(ended)?)
    }

    /// Starts at `now` the shutdown `asked` states, whose running work has its grace to finish, after which no poll hands out work, unless
    /// one started before.
    pub fn shutdown(&mut self, asked: Shutdown, now: Timestamp) { self.stopping.get_or_insert(Stopping::Grace { began: now, grace: asked.grace }); }
}

/// One answer of a home's admission, as `zirbana.admit` writes it.
#[derive(Debug, Deserialize)]
struct Answer {
    disposition: Disposition,
}

/// Moves up to `bound` unacknowledged rows of the outbox `source` holds for queues homed at `home`, returning how the home admitted each.
///
/// A read holding no lock, one admission in the home's transaction, then each row's acknowledgment with its acceptance number (decision 562).
pub async fn transfer(source: &PgPool, home: &PgPool, bound: NonZero<u32>) -> Result<Vec<Disposition>, PostgresError> {
    let homed = sqlx::query_scalar::<_, String>("SELECT zirbana.homed()::text").fetch_one(home).await?;
    let taken = sqlx::query_scalar::<_, String>("SELECT zirbana.take($1::json, $2::int)::text").bind(homed).bind(NonZero::<i64>::from(bound).get()).fetch_one(source).await?;
    let answers = sqlx::query_scalar::<_, String>("SELECT zirbana.admit($1::json)::text").bind(taken).fetch_one(home).await?;
    sqlx::query("SELECT zirbana.ack($1::json)").bind(&answers).execute(source).await?;
    Ok(decoded::<Vec<Answer>>(&answers)?.into_iter().map(|Answer { disposition }| disposition).collect())
}

/// Drops each receipt `home` holds of `source` that `source` reports settled, returning how many went.
pub async fn retire(source: &PgPool, home: &PgPool) -> Result<i32, PostgresError> {
    let origin = sqlx::query_scalar::<_, String>("SELECT origin::text FROM zirbana.self").fetch_one(source).await?;
    let held = sqlx::query_scalar::<_, String>("SELECT zirbana.receipts($1::uuid)::text").bind(origin).fetch_one(home).await?;
    let settled = sqlx::query_scalar::<_, String>("SELECT zirbana.settled($1::uuid[])::text").bind(held).fetch_one(source).await?;
    Ok(sqlx::query_scalar::<_, i32>("SELECT zirbana.retire($1::uuid[])").bind(settled).fetch_one(home).await?)
}

/// After `home` is restored, reopens each row `source` acknowledged with an acceptance number past the restored high-water, returning how many.
pub async fn reopen(source: &PgPool, home: &PgPool) -> Result<i32, PostgresError> {
    let homed = sqlx::query_scalar::<_, String>("SELECT zirbana.homed()::text").fetch_one(home).await?;
    Ok(sqlx::query_scalar::<_, i32>("SELECT zirbana.reopen($1::json)").bind(homed).fetch_one(source).await?)
}

/// One batch of `bound` of the retention `zirbana.swept` holds, returning the rows it removed.
pub async fn sweep(pool: &PgPool, bound: NonZero<u32>) -> Result<i32, PostgresError> {
    Ok(sqlx::query_scalar::<_, i32>("SELECT zirbana.swept($1::int)").bind(NonZero::<i64>::from(bound).get()).fetch_one(pool).await?)
}

/// Gives up to `bound` entries of the intake of the stream `stream` its positions in its log, its partitions attached ahead first, returning how
/// many moved.
pub async fn log(pool: &PgPool, stream: &str, bound: NonZero<u32>) -> Result<i32, PostgresError> {
    sqlx::query("SELECT zirbana.ahead($1)").bind(stream).execute(pool).await?;
    Ok(sqlx::query_scalar::<_, i32>("SELECT zirbana.moved($1, $2::int)").bind(stream).bind(NonZero::<i64>::from(bound).get()).fetch_one(pool).await?)
}

/// Detaches with no lock a reader waits on, then drops, each partition past its stream's retention or its allocation, returning the entries of
/// them no group read.
pub async fn trim(pool: &PgPool) -> Result<i64, PostgresError> {
    let doomed = sqlx::query_as::<_, (String, String, String)>("SELECT stream, part, detach FROM zirbana.doomed()").fetch_all(pool).await?;
    let mut unread = 0;
    for (stream, part, detach) in doomed {
        sqlx::raw_sql(sqlx::AssertSqlSafe(detach)).execute(pool).await?;
        unread += sqlx::query_scalar::<_, i64>("SELECT zirbana.dropped($1, $2)").bind(stream).bind(part).fetch_one(pool).await?;
    }
    Ok(unread)
}
