use core::num::NonZero;
use core::time::Duration;
use core::{iter, mem, slice};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, OnceLock, PoisonError, Weak};

use futures::future::join_all;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::value::RawValue;
use sqlx::postgres::{PgArguments, PgPoolOptions};
use sqlx::query::{Query, QueryScalar};
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};
use tokio::runtime::{Handle, Id};
use tokio::sync::mpsc::error::SendError;
use tokio::sync::oneshot::error::RecvError;
use tokio::sync::{OnceCell, mpsc, oneshot};

use crate::decisions::{Cause, LEASE, Next};
use crate::error::{WorkerError, transient};
use crate::messages::{Attempts, Envelope, Message, Time};
use crate::task::{Spawned, runtime};

// --- [TYPES] ---------------------------------------------------------------------------

type Gathered = ((String, Message), oneshot::Sender<Result<String, WorkerError>>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Disposition {
    Job,
    Merged,
    Event,
    Duplicate,
    Conflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Queue,
    Stream,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const VERSION: i32 = include!("postgres.version");

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Home<'name> {
    pub name: &'name str,
    pub category: Category,
    pub retention: Time,
    pub senders: &'name [&'name str],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, FromRow)]
pub struct Swept {
    pub jobs: i32,
    pub events: i32,
    pub outbox: i32,
    pub log: i32,
}

#[derive(Debug, FromRow)]
struct Leased {
    id: String,
    delivery: String,
    attempt: i32,
    enqueued_at: jiff_sqlx::Timestamp,
    headers: Json<BTreeMap<String, String>>,
    message: Box<RawValue>,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
struct Gathering {
    asks: mpsc::UnboundedSender<Gathered>,
    task: Spawned,
}

#[derive(Debug)]
struct Database {
    runtime: Handle,
    pool: PgPool,
    budget: OnceCell<u64>,
    gathering: OnceLock<Gathering>,
}

impl Database {
    fn opened(url: &str) -> Result<Arc<Self>, WorkerError> {
        #[cfg_attr(dylint_lib = "rasm_lints", expect(interior_mutable_static, reason = "One pool per runtime and URL is a fact of the process"))]
        #[expect(clippy::disallowed_types, reason = "The `nonpoison` lock is a nightly feature, and no insert panics while it holds the lock")]
        static OPENED: LazyLock<std::sync::Mutex<HashMap<(Id, String), Weak<Database>>>> = LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
        let runtime = runtime()?;
        let mut opened = OPENED.lock().unwrap_or_else(PoisonError::into_inner);
        opened.retain(|_, held| held.strong_count() > 0);
        let key = (runtime.id(), url.to_owned());
        if let Some(held) = opened.get(&key).and_then(Weak::upgrade) {
            return Ok(held);
        }
        let entered = runtime.enter();
        let pool = PgPoolOptions::new().max_connections(4).connect_lazy_with(url.parse()?);
        drop(entered);
        let database = Arc::new(Self { runtime, pool, budget: OnceCell::new(), gathering: OnceLock::new() });
        opened.insert(key, Arc::downgrade(&database));
        Ok(database)
    }

    async fn checked(&self) -> Result<u64, WorkerError> {
        let read = async || {
            let held = sqlx::query_as::<_, (i32, i64)>("SELECT version, pg_size_bytes(current_setting('work_mem')) FROM zirbana.self");
            let (installed, budget) = held.fetch_one(&self.pool).await?;
            (installed == VERSION).ok_or(WorkerError::Version { installed })?;
            Ok::<_, WorkerError>(budget.cast_unsigned())
        };
        self.budget.get_or_try_init(read).await.copied()
    }
}

#[derive(Debug)]
pub(crate) struct Postgres {
    database: Arc<Database>,
    name: Arc<str>,
    attempts: Attempts,
}

impl Postgres {
    // --- [OPEN]

    pub(crate) fn new(url: &str, name: String, attempts: Attempts) -> Result<Self, WorkerError> {
        let database = Database::opened(url)?;
        Ok(Self { database, name: name.into(), attempts })
    }

    // --- [CALLS]

    pub(crate) fn lease(&self, wanted: NonZero<usize>) -> impl Future<Output = Result<Vec<Envelope>, WorkerError>> + Send + 'static {
        fn enveloped(leased: Leased) -> Result<Envelope, WorkerError> {
            let Leased { id, delivery, attempt, enqueued_at, headers: Json(headers), message } = leased;
            let counted = u32::try_from(attempt).and_then(NonZero::<u32>::try_from).map_err(|source| WorkerError::Attempt { attempt, source })?;
            Ok(Envelope { id, delivery, attempt: counted, enqueued: enqueued_at.to_jiff(), headers, payload: message })
        }
        let (database, name, attempts) = (Arc::clone(&self.database), Arc::clone(&self.name), self.attempts);
        #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "Polls past 2^31 - 1 lease that many rows"))]
        let owed = i32::try_from(wanted.get()).unwrap_or(i32::MAX);
        async move {
            database.checked().await?;
            let statement = "SELECT id, delivery, attempt, enqueued_at, headers, message FROM zirbana.lease($1, $2, $3, $4, $5)";
            let leased =
                sqlx::query_as::<_, Leased>(statement).bind(&*name).bind(attempts.get().cast_signed()).bind(LEASE).bind(Cause::Attempts.to_string()).bind(owed).fetch_all(&database.pool).await?;
            leased.into_iter().map(enveloped).collect()
        }
    }

    pub(crate) fn renew(&self, leases: Vec<(String, String)>) -> impl Future<Output = Vec<Result<bool, WorkerError>>> + Send + 'static {
        let database = Arc::clone(&self.database);
        async move {
            let pool = &database.pool;
            let statements = leases.iter().map(|(id, delivery)| sqlx::query("SELECT zirbana.renew($1::uuid, $2::uuid, $3)").bind(id).bind(delivery).bind(LEASE));
            join_all(statements.map(|statement| held(pool, statement))).await
        }
    }

    pub(crate) fn end(&self, id: String, delivery: String, next: Next) -> impl Future<Output = Result<bool, WorkerError>> + Send + 'static {
        let database = Arc::clone(&self.database);
        async move {
            let failed = sqlx::query("SELECT zirbana.fail($1::uuid, $2::uuid, $3, $4)").bind(&id).bind(&delivery);
            let statement = match next {
                Next::Removed => sqlx::query("SELECT zirbana.complete($1::uuid, $2::uuid)").bind(&id).bind(&delivery),
                Next::Delayed(wait) => failed.bind(Some(wait)).bind(None::<String>),
                Next::Dead(cause) => failed.bind(None::<Duration>).bind(Some(cause.to_string())),
            };
            held(&database.pool, statement).await
        }
    }

    pub(crate) fn schedule(&self, due: Timestamp) -> impl Future<Output = Result<Option<String>, WorkerError>> + Send + 'static {
        let (database, name) = (Arc::clone(&self.database), Arc::clone(&self.name));
        async move {
            database.checked().await?;
            let slot = jiff_sqlx::Timestamp::from(due);
            let sent = sqlx::query_scalar::<_, Option<String>>("SELECT zirbana.schedule($1, $2)::text").bind(&*name).bind(slot);
            Ok(sent.fetch_one(&database.pool).await?)
        }
    }
}

#[derive(Debug)]
pub struct Sender(Arc<Database>);

impl Sender {
    pub fn new(url: &str) -> Result<Self, WorkerError> { Database::opened(url).map(Self) }

    pub async fn send(&self, name: &str, message: Message) -> Result<String, WorkerError> {
        let Self(database) = self;
        let budget = database.checked().await?;
        let gathering = database.gathering.get_or_init(|| {
            let (asks, asked) = mpsc::unbounded_channel();
            Gathering { asks, task: Spawned::new(database.runtime.spawn(gathered(database.pool.clone(), budget, asked))) }
        });
        let (reply, answer) = oneshot::channel();
        if let Err(SendError(unsent)) = gathering.asks.send(((name.to_owned(), message), reply)) {
            drop(unsent);
        }
        match answer.await {
            Ok(answered) => answered,
            Err(ended @ RecvError { .. }) => gathering.task.ended(Err(WorkerError::Unanswered(ended))).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn install(pool: &PgPool, homes: impl IntoIterator<Item = Home<'_>>) -> Result<(), WorkerError> {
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
    for Home { name, category, retention, senders } in homes {
        let stream = matches!(category, Category::Stream);
        let statement = sqlx::query("SELECT zirbana.home($1, $2, $3, $4)").bind(name).bind(stream).bind(retention.get()).bind(senders);
        statement.execute(&mut *transaction).await?;
    }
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
    let admitted: Vec<Admitted> = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&answers))?;
    Ok(admitted.into_iter().map(|Admitted { disposition }| disposition).collect())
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

pub async fn sweep(pool: &PgPool) -> Result<Swept, WorkerError> {
    let swept = sqlx::query_as::<_, Swept>("SELECT jobs, events, outbox, log FROM zirbana.sweep()");
    Ok(swept.fetch_one(pool).await?)
}

pub async fn lift(pool: &PgPool) -> Result<bool, WorkerError> { Ok(sqlx::query_scalar::<_, bool>("SELECT zirbana.lift()").fetch_one(pool).await?) }

pub async fn append(pool: &PgPool, stream: &str) -> Result<i32, WorkerError> {
    let appended = sqlx::query_scalar::<_, i32>("SELECT zirbana.append($1)").bind(stream);
    Ok(appended.fetch_one(pool).await?)
}

pub async fn trim(pool: &PgPool) -> Result<i64, WorkerError> {
    let doomed = sqlx::query_as::<_, (String, i64, Option<String>)>("SELECT stream, low, detach FROM zirbana.doomed()").fetch_all(pool).await?;
    let mut unread = 0;
    for (stream, low, detach) in doomed {
        if let Some(statement) = detach {
            sqlx::raw_sql(sqlx::AssertSqlSafe(statement)).execute(pool).await?;
        }
        unread += sqlx::query_scalar::<_, i64>("SELECT zirbana.dropped($1, $2)").bind(stream).bind(low).fetch_one(pool).await?;
    }
    Ok(unread)
}

async fn gathered(pool: PgPool, budget: u64, mut asked: mpsc::UnboundedReceiver<Gathered>) {
    fn carried(rows: &[(String, Message)]) -> QueryScalar<'_, sqlx::Postgres, String, PgArguments> {
        let (names, payloads, keys, delays, headers) = rows
            .iter()
            .map(|(name, Message { payload, key, delay, headers })| (name.as_str(), payload.get(), key.as_deref(), delay.map(Time::get), Json(headers)))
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
    async fn sent(pool: &PgPool, batch: Vec<Gathered>) {
        let (rows, replies) = batch.into_iter().unzip::<_, _, Vec<_>, Vec<_>>();
        let answers: Vec<Result<String, WorkerError>> = match carried(&rows).fetch_all(pool).await {
            Ok(ids) => ids.into_iter().map(Ok).collect(),
            Err(failure) if rows.len() == 1 => vec![Err(failure.into())],
            Err(failure) if transient(&failure) => iter::repeat_n(Arc::new(failure), rows.len()).map(|source| Err(WorkerError::Gathered { sends: rows.len(), source })).collect(),
            Err(_refused) => join_all(rows.iter().map(|row| carried(slice::from_ref(row)).fetch_one(pool))).await.into_iter().map(|sent| sent.map_err(WorkerError::from)).collect(),
        };
        iter::zip(replies, answers).for_each(|(reply, answer)| drop(reply.send(answer)));
    }
    let mut taken = Vec::new();
    while asked.recv_many(&mut taken, usize::MAX).await > 0 {
        while !taken.is_empty() {
            let totals = taken.iter().scan(0_u64, |spent, ((_, message), _): &Gathered| {
                *spent = spent.saturating_add(message.payload.get().len() as u64);
                Some(*spent)
            });
            let fits = totals.take_while(|spent| *spent <= budget).count().max(1);
            let rest = taken.split_off(fits);
            sent(&pool, mem::replace(&mut taken, rest)).await;
        }
    }
}

async fn held(pool: &PgPool, statement: Query<'_, sqlx::Postgres, PgArguments>) -> Result<bool, WorkerError> {
    match statement.execute(pool).await {
        Ok(_) => Ok(true),
        Err(sqlx::Error::Database(answer)) if answer.code().as_deref() == Some("ZW001") => Ok(false),
        Err(failure) => Err(failure.into()),
    }
}
