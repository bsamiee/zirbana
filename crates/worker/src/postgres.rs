use core::num::NonZero;
use core::{iter, mem, slice};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, LazyLock, OnceLock, PoisonError, Weak};

use futures::future::{BoxFuture, join_all};
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::value::RawValue;
use sqlx::migrate::Migrator;
use sqlx::postgres::{PgArguments, PgPoolOptions};
use sqlx::query::QueryScalar;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection, PgExecutor, PgPool};
use tokio::runtime::{Handle, Id};
use tokio::sync::{Mutex, OnceCell, OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio::time::Instant;

use crate::decisions::{Cause, End, LEASE, Next, Status};
use crate::error::{Code, WorkerError};
use crate::messages::{self, Attempts, Call, Envelope, Lease, Origin, Reply, Time, Waited};
use crate::task::{Spawned, runtime};

// --- [TYPES] ---------------------------------------------------------------------------

type Gathered = (String, messages::Send, oneshot::Sender<Result<String, WorkerError>>, OwnedSemaphorePermit);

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

pub const MINIMUM: i64 = 5;

const WINDOW: i32 = 500;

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

#[derive(Debug, FromRow)]
struct Entry {
    position: i64,
    id: String,
    delivery: String,
    attempt: i32,
    at: jiff_sqlx::Timestamp,
    headers: Json<BTreeMap<String, String>>,
    payload: Box<RawValue>,
}

impl TryFrom<Leased> for Envelope {
    type Error = sqlx::Error;

    fn try_from(value: Leased) -> Result<Self, Self::Error> {
        let Leased { id, delivery, attempt, enqueued_at, headers: Json(headers), message } = value;
        Ok(Self { lease: Lease { id, delivery, attempt: counted(attempt)? }, enqueued: enqueued_at.to_jiff(), headers, payload: message })
    }
}

impl Entry {
    fn enveloped(self) -> Result<(i64, Envelope), sqlx::Error> {
        let Self { position, id, delivery, attempt, at, headers: Json(headers), payload } = self;
        Ok((position, Envelope { lease: Lease { id, delivery, attempt: counted(attempt)? }, enqueued: at.to_jiff(), headers, payload }))
    }
}

#[derive(Debug, Default)]
struct Group {
    token: Option<String>,
    window: VecDeque<(i64, Envelope)>,
    handed: BTreeMap<String, i64>,
    want: Option<(i64, String)>,
    from: Option<i64>,
    retry: Option<Instant>,
}

#[derive(Debug)]
enum Target {
    Queue { name: Arc<str> },
    Stream { name: Arc<str>, group: Arc<str>, from: Origin, held: Arc<Mutex<Group>> },
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
struct Gathering {
    asks: mpsc::UnboundedSender<Gathered>,
    admission: Arc<Semaphore>,
    budget: u32,
    task: Spawned,
}

#[derive(Debug)]
struct Database {
    runtime: Handle,
    pool: PgPool,
    budget: OnceCell<u32>,
    current: Mutex<Arc<OnceCell<()>>>,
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
        let database = Arc::new(Self { runtime, pool, budget: OnceCell::new(), current: Mutex::new(Arc::new(OnceCell::new())), gathering: OnceLock::new() });
        opened.insert(key, Arc::downgrade(&database));
        Ok(database)
    }

    async fn checked<T>(&self, call: impl Future<Output = Result<T, WorkerError>>) -> Result<T, WorkerError> {
        let current = Arc::clone(&*self.current.lock().await);
        let check = async || {
            let read = sqlx::query_scalar::<_, Option<i64>>("SELECT zirbana.version()").fetch_one(&self.pool).await;
            let installed = match read {
                Ok(installed) => installed,
                Err(sqlx::Error::Database(answer)) if matches!(answer.code().as_deref(), Some("42883" | "3F000")) => None,
                Err(failure) => return Err(WorkerError::from(failure)),
            };
            installed.filter(|held| (MINIMUM..=version()).contains(held)).map(drop).ok_or(WorkerError::Version { installed })
        };
        current.get_or_try_init(check).await?;
        let answered = call.await;
        if answered.as_ref().is_err_and(|failure| failure.code() == Some(Code::Unreachable)) {
            *self.current.lock().await = Arc::new(OnceCell::new());
        }
        answered
    }

    async fn budget(&self) -> Result<u32, WorkerError> {
        let read = async || {
            let budget = sqlx::query_scalar::<_, i32>("SELECT least(pg_size_bytes(current_setting('work_mem')), 2147483647)::int").fetch_one(&self.pool).await?;
            Ok::<_, WorkerError>(budget.cast_unsigned())
        };
        self.budget.get_or_try_init(read).await.copied()
    }
}

#[derive(Debug)]
pub(crate) struct Postgres {
    database: Arc<Database>,
    target: Target,
    attempts: Attempts,
    version: Option<Arc<str>>,
}

impl Postgres {
    // --- [OPEN]

    pub(crate) fn queue(url: &str, name: String, attempts: Attempts, version: Option<String>) -> Result<Self, WorkerError> {
        Ok(Self { database: Database::opened(url)?, target: Target::Queue { name: name.into() }, attempts, version: version.map(Into::into) })
    }

    pub(crate) fn stream(url: &str, name: String, group: String, from: Origin, attempts: Attempts, version: Option<String>) -> Result<Self, WorkerError> {
        let target = Target::Stream { name: name.into(), group: group.into(), from, held: Arc::default() };
        Ok(Self { database: Database::opened(url)?, target, attempts, version: version.map(Into::into) })
    }

    // --- [CALLS]

    pub(crate) fn lease(&self, count: NonZero<usize>) -> BoxFuture<'static, Result<Vec<Envelope>, WorkerError>> {
        let (database, attempts, version) = (Arc::clone(&self.database), self.attempts.get().cast_signed(), self.version.clone());
        #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A lease past 2^31 - 1 rows leases that many"))]
        let wanted = i32::try_from(count.get()).unwrap_or(i32::MAX);
        match &self.target {
            Target::Queue { name } => guarded(Arc::clone(&database), leased(database, Arc::clone(name), attempts, wanted, version)),
            Target::Stream { name, group, from, held } => guarded(Arc::clone(&database), read(database, Arc::clone(name), Arc::clone(group), *from, Arc::clone(held), attempts)),
        }
    }

    pub(crate) fn renew(&self, leases: Vec<Lease>) -> BoxFuture<'static, Result<Vec<(Lease, Status)>, WorkerError>> {
        let database = Arc::clone(&self.database);
        match &self.target {
            Target::Queue { name: _ } => guarded(Arc::clone(&database), renewed(database, leases)),
            Target::Stream { name, group, from: _, held } => guarded(Arc::clone(&database), extended(database, Arc::clone(name), Arc::clone(group), Arc::clone(held), leases)),
        }
    }

    pub(crate) fn settle(&self, ends: Vec<End>) -> BoxFuture<'static, Result<Vec<(End, Status)>, WorkerError>> {
        let database = Arc::clone(&self.database);
        match &self.target {
            Target::Queue { name: _ } => guarded(Arc::clone(&database), ended(database, ends)),
            Target::Stream { name, group, from: _, held } => guarded(Arc::clone(&database), passed(database, Arc::clone(name), Arc::clone(group), Arc::clone(held), ends)),
        }
    }

    pub(crate) fn fire(&self, schedule: &str, slot: Timestamp) -> BoxFuture<'static, Result<(), WorkerError>> {
        let (database, schedule) = (Arc::clone(&self.database), schedule.to_owned());
        let name = match &self.target {
            Target::Queue { name } | Target::Stream { name, group: _, from: _, held: _ } => Arc::clone(name),
        };
        guarded(Arc::clone(&self.database), async move {
            let fired = sqlx::query("SELECT zirbana.schedule($1, $2, $3)").bind(&*name).bind(schedule).bind(jiff_sqlx::Timestamp::from(slot));
            fired.execute(&database.pool).await?;
            Ok(())
        })
    }

    pub(crate) fn journal(&self, call: Call) -> BoxFuture<'static, Result<Reply, WorkerError>> {
        let database = Arc::clone(&self.database);
        guarded(Arc::clone(&self.database), async move { journal(&database.pool, &call).await })
    }
}

#[derive(Debug)]
pub struct Sender(Arc<Database>);

impl Sender {
    pub fn new(url: &str) -> Result<Self, WorkerError> { Database::opened(url).map(Self) }

    pub async fn send(&self, name: &str, send: messages::Send) -> Result<String, WorkerError> {
        let Self(database) = self;
        let budget = database.checked(database.budget()).await?;
        let gathering = database.gathering.get_or_init(|| {
            let (asks, asked) = mpsc::unbounded_channel();
            let task = Spawned::new(database.runtime.spawn(gathered(database.pool.clone(), budget, asked)));
            Gathering { asks, admission: Arc::new(Semaphore::new(budget as usize)), budget, task }
        });
        let permits = u32::try_from(send.cost(name)).map_or(gathering.budget, |cost| cost.min(gathering.budget));
        let admitted = Arc::clone(&gathering.admission).acquire_many_owned(permits).await;
        let (reply, answer) = oneshot::channel();
        match admitted {
            Ok(permit) => drop(gathering.asks.send((name.to_owned(), send, reply, permit))),
            Err(_closed) => {}
        }
        match answer.await {
            Ok(answered) => answered,
            Err(_ended) => gathering.task.ended(Err(WorkerError::Ended { source: None })).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn version() -> i64 { migrator().iter().map(|migration| migration.version).max().unwrap_or(MINIMUM) }

pub async fn install(connection: &mut PgConnection, homes: impl IntoIterator<Item = Home<'_>>) -> Result<(), WorkerError> {
    migrator().run(&mut *connection).await?;
    for Home { name, category, retention, senders } in homes {
        let statement = sqlx::query("SELECT zirbana.home($1, $2, $3, $4)").bind(name).bind(category == Category::Stream).bind(retention.get()).bind(senders);
        statement.execute(&mut *connection).await?;
    }
    Ok(())
}

pub async fn send<'executor>(executor: impl PgExecutor<'executor>, name: &str, send: &messages::Send) -> Result<String, WorkerError> {
    Ok(carried(slice::from_ref(&(name.to_owned(), send))).fetch_one(executor).await?)
}

pub async fn journal<'executor>(executor: impl PgExecutor<'executor>, call: &Call) -> Result<Reply, WorkerError> {
    match call {
        Call::Step { id, delivery, name, result } => {
            let statement =
                sqlx::query_scalar::<_, Option<String>>("SELECT zirbana.step($1::uuid, $2::uuid, $3, $4::jsonb)::text").bind(id).bind(delivery).bind(name).bind(result.as_ref().map(|raw| raw.get()));
            let recorded = statement.fetch_one(executor).await?;
            let decoded = recorded.map(|text| serde_path_to_error::deserialize::<_, Box<RawValue>>(&mut serde_json::Deserializer::from_str(&text))).transpose()?;
            Ok(Reply::Step(decoded))
        }
        Call::Sleep { id, delivery, duration } => {
            let statement = sqlx::query_scalar::<_, bool>("SELECT zirbana.sleep($1::uuid, $2::uuid, $3)").bind(id).bind(delivery).bind(duration.get());
            Ok(Reply::Sleep(statement.fetch_one(executor).await?))
        }
        Call::Wait { id, delivery, name, timeout } => {
            let statement = sqlx::query_scalar::<_, Option<String>>("SELECT zirbana.wait($1::uuid, $2::uuid, $3, $4)::text").bind(id).bind(delivery).bind(name).bind(timeout.get());
            let waited = statement.fetch_one(executor).await?;
            let decoded = waited.map(|text| serde_path_to_error::deserialize::<_, Waited>(&mut serde_json::Deserializer::from_str(&text))).transpose()?;
            Ok(Reply::Wait(decoded))
        }
        Call::Emit { queue, name, payload } => {
            let statement = sqlx::query_scalar::<_, i32>("SELECT zirbana.emit($1, $2, $3::json)").bind(queue).bind(name).bind(payload.get());
            Ok(Reply::Emit(statement.fetch_one(executor).await?.cast_unsigned() as usize))
        }
        Call::Key { id, name } => Ok(Reply::Key(crate::decisions::key(id, name))),
    }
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

fn migrator() -> Migrator {
    let mut migrator = sqlx::migrate!("./migrations");
    migrator.create_schema("zirbana");
    migrator.dangerous_set_table_name("zirbana.migrations");
    migrator
}

fn guarded<T>(database: Arc<Database>, call: impl Future<Output = Result<T, WorkerError>> + Send + 'static) -> BoxFuture<'static, Result<T, WorkerError>>
where T: Send + 'static {
    Box::pin(async move { database.checked(call).await })
}

fn counted(attempt: i32) -> Result<NonZero<u32>, sqlx::Error> { NonZero::new(attempt.cast_unsigned()).ok_or_else(|| sqlx::Error::Decode(format!("the server leased attempt {attempt}").into())) }

const fn settled(next: Next) -> (&'static str, Option<core::time::Duration>) {
    match next {
        Next::Done => ("done", None),
        Next::Retry(delay) => ("retry", Some(delay)),
        Next::Dead(Cause::Failed) => ("failed", None),
        Next::Dead(Cause::Attempts) => ("attempts", None),
        Next::Dead(Cause::Diverged) => ("diverged", None),
    }
}

fn carried<'rows>(rows: &'rows [(String, &'rows messages::Send)]) -> QueryScalar<'rows, sqlx::Postgres, String, PgArguments> {
    let (names, payloads, keys, delays, headers) = rows
        .iter()
        .map(|(name, messages::Send { payload, key, delay, headers })| (name.as_str(), payload.get(), key.as_deref(), delay.map(Time::get), Json(headers)))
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

async fn leased(database: Arc<Database>, name: Arc<str>, attempts: i32, wanted: i32, version: Option<Arc<str>>) -> Result<Vec<Envelope>, WorkerError> {
    let statement = "SELECT id, delivery, attempt, enqueued_at, headers, message FROM zirbana.lease($1, $2, $3, $4, $5)";
    let rows = sqlx::query_as::<_, Leased>(statement).bind(&*name).bind(attempts).bind(wanted).bind(LEASE).bind(version.as_deref()).fetch_all(&database.pool).await?;
    Ok(rows.into_iter().map(Envelope::try_from).collect::<Result<_, _>>()?)
}

async fn read(database: Arc<Database>, name: Arc<str>, group: Arc<str>, from: Origin, held: Arc<Mutex<Group>>, attempts: i32) -> Result<Vec<Envelope>, WorkerError> {
    let mut holding = held.lock().await;
    if holding.retry.is_some_and(|until| until > Instant::now()) {
        return Ok(Vec::new());
    }
    if holding.window.is_empty() {
        let claim = sqlx::query_scalar::<_, Option<String>>("SELECT zirbana.claim($1, $2, $3, $4)::text").bind(&*name).bind(&*group).bind(from == Origin::Start).bind(LEASE);
        let Some(token) = (match holding.token.clone() {
            Some(token) => Some(token),
            None => claim.fetch_one(&database.pool).await?,
        }) else {
            return Ok(Vec::new());
        };
        let (want, done) = holding.want.clone().unzip();
        let statement = "SELECT position, id::text, delivery::text, attempt, at, headers, payload FROM zirbana.hand($1, $2, $3::uuid, $4, $5::uuid, $6, $7, $8)";
        let handing = sqlx::query_as::<_, Entry>(statement).bind(&*name).bind(&*group).bind(&token).bind(want).bind(done).bind(holding.from).bind(LEASE).bind(WINDOW);
        let window = match handing.fetch_all(&database.pool).await.map_err(WorkerError::from) {
            Err(WorkerError::Store { code: Code::Lapsed, source: _ }) => {
                *holding = Group::default();
                return Ok(Vec::new());
            }
            other => other?,
        };
        let window = window.into_iter().map(Entry::enveloped).collect::<Result<VecDeque<_>, _>>()?;
        let reach = window.back().map(|(position, _)| position + 1);
        *holding = Group { token: Some(token), window, want: None, from: reach.or(holding.from), retry: None, ..mem::take(&mut *holding) };
    }
    while let Some((position, envelope)) = holding.window.pop_front() {
        if envelope.lease.attempt.get() <= attempts.cast_unsigned() {
            holding.handed.insert(envelope.lease.delivery.clone(), position);
            return Ok(vec![envelope]);
        }
        let token = holding.token.clone();
        let parked = sqlx::query("SELECT zirbana.park($1, $2, $3::uuid, $4, $5::uuid, 'attempts')").bind(&*name).bind(&*group).bind(token).bind(position).bind(&envelope.lease.delivery);
        parked.execute(&database.pool).await?;
    }
    Ok(Vec::new())
}

async fn renewed(database: Arc<Database>, leases: Vec<Lease>) -> Result<Vec<(Lease, Status)>, WorkerError> {
    let (ids, deliveries) = leases.iter().map(|lease| (lease.id.as_str(), lease.delivery.as_str())).collect::<(Vec<_>, Vec<_>)>();
    let statement = sqlx::query_scalar::<_, Status>("SELECT zirbana.renew($1::uuid[], $2::uuid[], $3)::text").bind(ids).bind(deliveries).bind(LEASE);
    let statuses = statement.fetch_all(&database.pool).await?;
    Ok(iter::zip(leases, statuses).collect())
}

async fn extended(database: Arc<Database>, name: Arc<str>, group: Arc<str>, held: Arc<Mutex<Group>>, leases: Vec<Lease>) -> Result<Vec<(Lease, Status)>, WorkerError> {
    let mut holding = held.lock().await;
    let (want, done) = holding.want.clone().unzip();
    let statement =
        sqlx::query_scalar::<_, Status>("SELECT zirbana.renew($1, $2, $3::uuid, $4, $5, $6::uuid)::text").bind(&*name).bind(&*group).bind(holding.token.as_deref()).bind(LEASE).bind(want).bind(done);
    let status = statement.fetch_one(&database.pool).await?;
    match status {
        Status::Applied | Status::Busy => holding.want = None,
        Status::Lost => *holding = Group::default(),
    }
    Ok(leases.into_iter().map(|lease| (lease, status)).collect())
}

async fn ended(database: Arc<Database>, ends: Vec<End>) -> Result<Vec<(End, Status)>, WorkerError> {
    let (ids, deliveries, nexts, delays) =
        ends.iter().map(|end| (end.lease.id.as_str(), end.lease.delivery.as_str(), settled(end.next).0, settled(end.next).1)).collect::<(Vec<_>, Vec<_>, Vec<_>, Vec<_>)>();
    let statement = sqlx::query_scalar::<_, Status>("SELECT zirbana.settle($1::uuid[], $2::uuid[], $3::text[], $4::interval[])::text").bind(ids).bind(deliveries).bind(nexts).bind(delays);
    let statuses = statement.fetch_all(&database.pool).await?;
    Ok(iter::zip(ends, statuses).collect())
}

async fn passed(database: Arc<Database>, name: Arc<str>, group: Arc<str>, held: Arc<Mutex<Group>>, ends: Vec<End>) -> Result<Vec<(End, Status)>, WorkerError> {
    let mut holding = held.lock().await;
    let mut answered = Vec::new();
    for end in ends {
        let Some(position) = holding.handed.get(&end.lease.delivery).copied() else {
            answered.push((end, Status::Lost));
            continue;
        };
        let status = match end.next {
            Next::Done => {
                holding.want = Some((position + 1, end.lease.delivery.clone()));
                Status::Applied
            }
            Next::Retry(delay) => {
                holding.window.clear();
                (holding.from, holding.retry) = (Some(position), Instant::now().checked_add(delay));
                Status::Applied
            }
            Next::Dead(cause) => parked(&database, &name, &group, &mut holding, position, &end.lease.delivery, cause).await?,
        };
        holding.handed.remove(&end.lease.delivery);
        answered.push((end, status));
    }
    Ok(answered)
}

async fn parked(database: &Database, name: &str, group: &str, holding: &mut Group, position: i64, delivery: &str, cause: Cause) -> Result<Status, WorkerError> {
    let (want, done) = holding.want.take().unzip();
    let token = holding.token.as_deref();
    let flushed = sqlx::query_scalar::<_, Status>("SELECT zirbana.renew($1, $2, $3::uuid, $4, $5, $6::uuid)::text").bind(name).bind(group).bind(token).bind(LEASE).bind(want).bind(done);
    let parking = sqlx::query("SELECT zirbana.park($1, $2, $3::uuid, $4, $5::uuid, $6::zirbana.cause)").bind(name).bind(group).bind(token).bind(position).bind(delivery).bind(cause.to_string());
    let parked = match flushed.fetch_one(&database.pool).await? {
        Status::Applied | Status::Busy => parking.execute(&database.pool).await.map_err(WorkerError::from),
        Status::Lost => return Ok(Status::Lost),
    };
    match parked {
        Ok(_) => Ok(Status::Applied),
        Err(WorkerError::Store { code: Code::Lapsed, source: _ }) => Ok(Status::Lost),
        Err(failure) => Err(failure),
    }
}

async fn gathered(pool: PgPool, budget: u32, mut asked: mpsc::UnboundedReceiver<Gathered>) {
    async fn sent(pool: &PgPool, batch: Vec<Gathered>) {
        let (rows, replies) = batch.into_iter().map(|(name, send, reply, permit)| ((name, send), (reply, permit))).unzip::<_, _, Vec<_>, Vec<_>>();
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
    let mut taken = Vec::new();
    while asked.recv_many(&mut taken, usize::MAX).await > 0 {
        while !taken.is_empty() {
            let totals = taken.iter().scan(0_usize, |spent, (name, send, _, _): &Gathered| {
                *spent = spent.saturating_add(send.cost(name));
                Some(*spent)
            });
            let fits = totals.take_while(|spent| *spent <= budget as usize).count().max(1);
            let rest = taken.split_off(fits);
            sent(&pool, mem::replace(&mut taken, rest)).await;
        }
    }
}
