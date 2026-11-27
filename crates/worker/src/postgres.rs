use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, btree_map};
use std::sync::PoisonError;

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tokio::sync::{Mutex, oneshot};

use crate::decisions::{Cron, Envelope, LEASE, Leases, Message, Next, Open, Outcome, Poll, Reason, Retry, Shutdown, Source, Step, next, slot};

const VERSION: i32 = 1;

#[derive(Debug, Clone, Copy)]
pub struct Home<'name> {
    pub name: &'name str,
    pub stream: bool,
    pub retention: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Disposition {
    Job,
    Merged,
    Event,
    Duplicate,
    Conflict,
}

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
    #[error("the send that carried this message was dropped before the server answered it")]
    Unanswered(#[from] oneshot::error::RecvError),
}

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

fn micros(length: Duration) -> Result<i64, core::num::TryFromIntError> { i64::try_from(length.as_nanos().div_ceil(1000)) }

fn decoded<T>(text: &str) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: DeserializeOwned {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(text))
}

fn held<T>(call: Result<T, sqlx::Error>) -> Result<bool, sqlx::Error> {
    match call {
        Ok(_) => Ok(true),
        Err(sqlx::Error::Database(answer)) if answer.code().as_deref() == Some("ZW001") => Ok(false),
        Err(other) => Err(other),
    }
}

#[derive(Debug)]
pub struct Postgres {
    pool: PgPool,
    name: String,
    retry: Retry,
    leases: Leases,
}

impl Postgres {
    pub fn new(pool: PgPool, open: Open) -> Result<Self, PostgresError> {
        let Open { source: Source::Postgres { url: _, name }, timeout, retry } = open else { return Err(PostgresError::Memory) };
        Ok(Self { pool, name, retry, leases: Leases::new(timeout) })
    }

    pub async fn schedule(&self, cron: &Cron, now: Timestamp) -> Result<Option<String>, PostgresError> {
        let Some(due) = slot(cron, now, croner::Direction::Backward) else { return Ok(None) };
        let sent = sqlx::query_scalar::<_, Option<String>>("SELECT zirbana.schedule($1, $2)::text").bind(&self.name).bind(jiff_sqlx::Timestamp::from(due)).fetch_one(&self.pool).await?;
        Ok(sent)
    }

    pub async fn poll(&mut self, now: Timestamp, lease: bool) -> Result<Option<Poll>, PostgresError> {
        if let Some(cancel) = self.leases.timed_out(now) {
            return Ok(Some(cancel));
        }
        for (id, delivery, made) in self.leases.renewing(now) {
            let renewed = sqlx::query("SELECT zirbana.renew($1::uuid, $2::uuid, $3 * interval '1 microsecond')").bind(&id).bind(delivery).bind(micros(LEASE)?).execute(&self.pool).await;
            if held(renewed)? { self.leases.renewed(&id, made) } else { self.leases.forget(&id) }
        }
        self.leases.lapsed(now).for_each(drop);
        match self.leases.stop(now) {
            Step::Answer(answer) => return Ok(answer),
            Step::Release(id, released) => {
                self.end(&id, &released.delivery, Next::Delayed(Duration::ZERO)).await?;
                return Ok(Some(Poll::Cancel { id, reason: Reason::Shutdown }));
            }
            Step::Lease if !lease => return Ok(None),
            Step::Lease => {}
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
        self.leases.hand(id.clone(), delivery.clone(), attempt, now);
        let envelope = Envelope { id, delivery, attempt, enqueued: enqueued.to_jiff(), headers: decoded(&headers)?, payload: RawValue::from_string(payload)? };
        Ok(Some(Poll::Work(envelope)))
    }

    pub async fn complete(&mut self, id: &str, delivery: &str, outcome: Outcome) -> Result<(), PostgresError> {
        let Some(lease) = self.leases.take(id, delivery) else { return Ok(()) };
        self.end(id, delivery, next(&self.retry, lease.attempt, outcome)).await
    }

    async fn end(&self, id: &str, delivery: &str, ended: Next) -> Result<(), PostgresError> {
        let statement = match ended {
            Next::Removed => sqlx::query("SELECT zirbana.complete($1::uuid, $2::uuid)").bind(id).bind(delivery),
            Next::Delayed(wait) => sqlx::query("SELECT zirbana.fail($1::uuid, $2::uuid, $3 * interval '1 microsecond', NULL)").bind(id).bind(delivery).bind(micros(wait)?),
            Next::Dead(cause) => sqlx::query("SELECT zirbana.fail($1::uuid, $2::uuid, NULL, $3)").bind(id).bind(delivery).bind(cause.to_string()),
        };
        held(statement.execute(&self.pool).await)?;
        Ok(())
    }

    pub fn shutdown(&mut self, asked: Shutdown, now: Timestamp) { self.leases.shutdown(asked, now); }

    pub(crate) fn due(&self, now: Timestamp) -> Option<Duration> { self.leases.due(now) }
}

pub(crate) fn pool(url: &str) -> Result<PgPool, PostgresError> {
    #[cfg_attr(dylint_lib = "rasm_lints", expect(interior_mutable_static, reason = "Decision 639: one pool per URL is a fact of the process"))]
    #[expect(clippy::disallowed_types, reason = "Decision 504: the `nonpoison` lock is a nightly feature, and no insert panics while it holds the lock")]
    static POOLS: std::sync::Mutex<BTreeMap<String, PgPool>> = std::sync::Mutex::new(BTreeMap::new());
    let mut pools = POOLS.lock().unwrap_or_else(PoisonError::into_inner);
    match pools.entry(url.to_owned()) {
        btree_map::Entry::Occupied(held) => Ok(held.get().clone()),
        btree_map::Entry::Vacant(first) => Ok(first.insert(PgPoolOptions::new().max_connections(4).connect_lazy_with(url.parse()?)).clone()),
    }
}

type Gathered = ((String, Message), oneshot::Sender<Result<String, PostgresError>>);

#[derive(Debug)]
pub struct Sender {
    pool: PgPool,
    gathered: Mutex<Vec<Gathered>>,
    turn: Mutex<()>,
}

#[derive(Serialize)]
struct Row<'sent> {
    name: &'sent str,
    message: &'sent RawValue,
    key: Option<&'sent str>,
    delay: Option<i64>,
    headers: &'sent BTreeMap<String, String>,
}

impl Sender {
    #[must_use]
    pub fn new(pool: PgPool) -> Self { Self { pool, gathered: Mutex::new(Vec::new()), turn: Mutex::new(()) } }

    pub async fn send(&self, name: &str, message: Message) -> Result<String, PostgresError> {
        let (reply, answer) = oneshot::channel();
        self.gathered.lock().await.push(((name.to_owned(), message), reply));
        let turn = self.turn.lock().await;
        let (sends, replies) = core::mem::take(&mut *self.gathered.lock().await).into_iter().unzip::<_, _, Vec<_>, Vec<_>>();
        let answers = |sent: Result<Vec<String>, PostgresError>| sent.map_or_else(|refused| vec![Err(refused)], |ids| ids.into_iter().map(Ok).collect::<Vec<_>>());
        let whole = if sends.is_empty() { Ok(Vec::new()) } else { self.sent(&sends).await };
        let ids = match whole {
            Err(_) if sends.len() > 1 => {
                let mut each = Vec::with_capacity(sends.len());
                for one in sends.chunks(1) {
                    each.extend(answers(self.sent(one).await));
                }
                each
            }
            whole => answers(whole),
        };
        drop(turn);
        iter::zip(replies, ids).for_each(|(waiting, id)| drop(waiting.send(id)));
        answer.await?
    }

    async fn sent(&self, sends: &[(String, Message)]) -> Result<Vec<String>, PostgresError> {
        let rows = sends
            .iter()
            .map(|(name, Message { payload, key, delay, headers })| Ok(Row { name, message: payload, key: key.as_deref(), delay: delay.map(micros).transpose()?, headers }))
            .collect::<Result<Vec<_>, PostgresError>>()?;
        let ids = sqlx::query_scalar::<_, String>(
            "SELECT zirbana.send(s.name, s.message, s.key, s.delay * interval '1 microsecond', s.headers)::text FROM ROWS FROM \
             (json_to_recordset($1::json) AS (name text, message json, key text, delay bigint, headers jsonb)) WITH ORDINALITY AS s (name, message, key, delay, headers, n) \
             ORDER BY s.n",
        )
        .bind(serde_json::to_string(&rows)?)
        .fetch_all(&self.pool)
        .await?;
        Ok(ids)
    }
}

#[derive(Debug, Deserialize)]
struct Answer {
    disposition: Disposition,
}

pub async fn transfer(source: &PgPool, home: &PgPool, bound: NonZero<u32>) -> Result<Vec<Disposition>, PostgresError> {
    let homed = sqlx::query_scalar::<_, String>("SELECT zirbana.homed()::text").fetch_one(home).await?;
    let taken = sqlx::query_scalar::<_, String>("SELECT zirbana.take($1::json, $2::int)::text").bind(homed).bind(NonZero::<i64>::from(bound).get()).fetch_one(source).await?;
    let answers = sqlx::query_scalar::<_, String>("SELECT zirbana.admit($1::json)::text").bind(taken).fetch_one(home).await?;
    sqlx::query("SELECT zirbana.ack($1::json)").bind(&answers).execute(source).await?;
    Ok(decoded::<Vec<Answer>>(&answers)?.into_iter().map(|Answer { disposition }| disposition).collect())
}

pub async fn retire(source: &PgPool, home: &PgPool) -> Result<i32, PostgresError> {
    let origin = sqlx::query_scalar::<_, String>("SELECT origin::text FROM zirbana.self").fetch_one(source).await?;
    let held = sqlx::query_scalar::<_, String>("SELECT zirbana.receipts($1::uuid)::text").bind(origin).fetch_one(home).await?;
    let settled = sqlx::query_scalar::<_, String>("SELECT zirbana.settled($1::uuid[])::text").bind(held).fetch_one(source).await?;
    Ok(sqlx::query_scalar::<_, i32>("SELECT zirbana.retire($1::uuid[])").bind(settled).fetch_one(home).await?)
}

pub async fn reopen(source: &PgPool, home: &PgPool) -> Result<i32, PostgresError> {
    let homed = sqlx::query_scalar::<_, String>("SELECT zirbana.homed()::text").fetch_one(home).await?;
    Ok(sqlx::query_scalar::<_, i32>("SELECT zirbana.reopen($1::json)").bind(homed).fetch_one(source).await?)
}

pub async fn sweep(pool: &PgPool, bound: NonZero<u32>) -> Result<i32, PostgresError> {
    Ok(sqlx::query_scalar::<_, i32>("SELECT zirbana.swept($1::int)").bind(NonZero::<i64>::from(bound).get()).fetch_one(pool).await?)
}

pub async fn log(pool: &PgPool, stream: &str, bound: NonZero<u32>) -> Result<i32, PostgresError> {
    sqlx::query("SELECT zirbana.ahead($1)").bind(stream).execute(pool).await?;
    Ok(sqlx::query_scalar::<_, i32>("SELECT zirbana.moved($1, $2::int)").bind(stream).bind(NonZero::<i64>::from(bound).get()).fetch_one(pool).await?)
}

pub async fn trim(pool: &PgPool) -> Result<i64, PostgresError> {
    let doomed = sqlx::query_as::<_, (String, String, String)>("SELECT stream, part, detach FROM zirbana.doomed()").fetch_all(pool).await?;
    let mut unread = 0;
    for (stream, part, detach) in doomed {
        sqlx::raw_sql(sqlx::AssertSqlSafe(detach)).execute(pool).await?;
        unread += sqlx::query_scalar::<_, i64>("SELECT zirbana.dropped($1, $2)").bind(stream).bind(part).fetch_one(pool).await?;
    }
    Ok(unread)
}
