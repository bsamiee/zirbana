//! The PostgreSQL store: the work schema of the worker's own, one SQL file in every database that names a queue or a stream, a queue's send,
//! poll, complete, and schedule over it, a database's sends gathered into one statement, the one pool a process holds per database URL, and
//! the mover's steps between a source's outbox and a home: transfer, retirement, reopening after a home's restore, retention, and a stream's
//! log.
//!
//! The server's `clock_timestamp()` holds every lease, delay, and window, and the process clock a caller passes holds a handler's `timeout`, its
//! renewals, and a shutdown's grace, as the memory store's does.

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
    #[error("the send that carried this message was dropped before the server answered it")]
    Unanswered(#[from] oneshot::error::RecvError),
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

/// Whether the delivery `call` named still held its lease, false where the server answered `ZW001`, which a call of the core takes as a
/// late holder's and changes nothing for, and its other failures as they are.
fn held<T>(call: Result<T, sqlx::Error>) -> Result<bool, sqlx::Error> {
    match call {
        Ok(_) => Ok(true),
        Err(sqlx::Error::Database(answer)) if answer.code().as_deref() == Some("ZW001") => Ok(false),
        Err(other) => Err(other),
    }
}

/// One queue of a database, read by one worker.
#[derive(Debug)]
pub struct Postgres {
    pool: PgPool,
    name: String,
    retry: Retry,
    leases: Leases,
}

impl Postgres {
    /// The queue of the worker `open` opens on the PostgreSQL store, in the database `pool` reaches, under the `timeout` and `retry` it states.
    pub fn new(pool: PgPool, open: Open) -> Result<Self, PostgresError> {
        let Open { source: Source::Postgres { url: _, name }, timeout, retry } = open else { return Err(PostgresError::Memory) };
        Ok(Self { pool, name, retry, leases: Leases::new(timeout) })
    }

    /// The job of the newest slot of `cron` at or before `now`, where no copy of its schedule enqueued that slot before, and none otherwise.
    pub async fn schedule(&self, cron: &Cron, now: Timestamp) -> Result<Option<String>, PostgresError> {
        let Some(due) = slot(cron, now, croner::Direction::Backward) else { return Ok(None) };
        let sent = sqlx::query_scalar::<_, Option<String>>("SELECT zirbana.schedule($1, $2)::text").bind(&self.name).bind(jiff_sqlx::Timestamp::from(due)).fetch_one(&self.pool).await?;
        Ok(sent)
    }

    /// What a binding receives at `now`, nothing while none is due, in the memory store's order: a cancel of work whose `timeout` ended, then
    /// under shutdown what its order returns, else where it may `lease` a lease of the next visible job, each running lease renewed first
    /// where a renewal fell due, so a binding whose handlers are all busy polls on to renew them and to hear their cancels (decision 305).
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

    /// Ends the work of `id` under `delivery` by `outcome` as `next` decides, changing nothing unless that delivery is the lease this core
    /// handed out and still holds it, and nothing where the handler's own transaction completed it first.
    pub async fn complete(&mut self, id: &str, delivery: &str, outcome: Outcome) -> Result<(), PostgresError> {
        let Some(lease) = self.leases.take(id, delivery) else { return Ok(()) };
        self.end(id, delivery, next(&self.retry, lease.attempt, outcome)).await
    }

    /// Ends the job of `id` under `delivery` as `ended` states, nothing where that delivery no longer holds it.
    async fn end(&self, id: &str, delivery: &str, ended: Next) -> Result<(), PostgresError> {
        let statement = match ended {
            Next::Removed => sqlx::query("SELECT zirbana.complete($1::uuid, $2::uuid)").bind(id).bind(delivery),
            Next::Delayed(wait) => sqlx::query("SELECT zirbana.fail($1::uuid, $2::uuid, $3 * interval '1 microsecond', NULL)").bind(id).bind(delivery).bind(micros(wait)?),
            Next::Dead(cause) => sqlx::query("SELECT zirbana.fail($1::uuid, $2::uuid, NULL, $3)").bind(id).bind(delivery).bind(cause.to_string()),
        };
        held(statement.execute(&self.pool).await)?;
        Ok(())
    }

    /// Starts at `now` the shutdown `asked` states, whose running work has its grace to finish, after which no poll hands out work, unless
    /// one started before.
    pub fn shutdown(&mut self, asked: Shutdown, now: Timestamp) { self.leases.shutdown(asked, now); }

    /// How long from `now` until a poll answers otherwise than it does at `now` with no lease taken, the server holding when a job grows
    /// visible.
    pub(crate) fn due(&self, now: Timestamp) -> Option<Duration> { self.leases.due(now) }
}

/// The one pool of at most four sessions this process holds for the database `url` names, made at its first call on the runtime the caller
/// entered, its sessions connecting at their first use, over TLS where the URL's `sslmode` asks for it (decisions 306 and 639).
pub(crate) fn pool(url: &str) -> Result<PgPool, PostgresError> {
    /// The pool of each database URL this process reached, shared by every worker on it.
    #[cfg_attr(dylint_lib = "rasm_lints", expect(interior_mutable_static, reason = "Decision 639: one pool per URL is a fact of the process"))]
    #[expect(clippy::disallowed_types, reason = "Decision 504: the `nonpoison` lock is a nightly feature, and no insert panics while it holds the lock")]
    static POOLS: std::sync::Mutex<BTreeMap<String, PgPool>> = std::sync::Mutex::new(BTreeMap::new());
    let mut pools = POOLS.lock().unwrap_or_else(PoisonError::into_inner);
    match pools.entry(url.to_owned()) {
        btree_map::Entry::Occupied(held) => Ok(held.get().clone()),
        btree_map::Entry::Vacant(first) => Ok(first.insert(PgPoolOptions::new().max_connections(4).connect_lazy_with(url.parse()?)).clone()),
    }
}

/// One send waiting for the statement that carries it, and where its id goes.
type Gathered = ((String, Message), oneshot::Sender<Result<String, PostgresError>>);

/// The sends of one process into the queues and streams of one database, gathered into one statement each (decision 572).
///
/// Each send made while another's statement runs joins the next statement, and a statement the server refuses is sent again one message at
/// a time, so a refused message fails its own send alone.
#[derive(Debug)]
pub struct Sender {
    pool: PgPool,
    gathered: Mutex<Vec<Gathered>>,
    /// Held by the one send whose statement runs.
    turn: Mutex<()>,
}

/// One message of a gathered statement, as `json_to_recordset` reads it.
#[derive(Serialize)]
struct Row<'sent> {
    name: &'sent str,
    message: &'sent RawValue,
    key: Option<&'sent str>,
    /// Microseconds of its delay.
    delay: Option<i64>,
    headers: &'sent BTreeMap<String, String>,
}

impl Sender {
    #[must_use]
    pub fn new(pool: PgPool) -> Self { Self { pool, gathered: Mutex::new(Vec::new()), turn: Mutex::new(()) } }

    /// Sends `message` into the queue or stream `name` of this database by `zirbana.send` and returns its id, or the id of the waiting job
    /// that holds its key; a send dropped once gathered may still be sent by the statement carrying it.
    pub async fn send(&self, name: &str, message: Message) -> Result<String, PostgresError> {
        let (reply, answer) = oneshot::channel();
        self.gathered.lock().await.push(((name.to_owned(), message), reply));
        let turn = self.turn.lock().await;
        let (sends, replies) = core::mem::take(&mut *self.gathered.lock().await).into_iter().unzip::<_, _, Vec<_>, Vec<_>>();
        let answers = |sent: Result<Vec<String>, PostgresError>| sent.map_or_else(|refused| vec![Err(refused)], |ids| ids.into_iter().map(Ok).collect::<Vec<_>>());
        let whole = if sends.is_empty() { Ok(Vec::new()) } else { self.sent(&sends).await };
        let ids = match whole {
            // The statement aborts whole, so each message of a refused one is sent again alone and a refusal reaches its own sender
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

    /// The ids of `sends`, in their order, made by one statement.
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
