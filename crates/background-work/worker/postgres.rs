use core::num::NonZero;
use core::time::Duration;
use core::{iter, mem, slice};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Mutex as Held, OnceLock, PoisonError, Weak};

use futures::future::{BoxFuture, OptionFuture, join_all};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sqlx::migrate::Migrator;
use sqlx::postgres::{PgArguments, PgDatabaseError, PgPoolOptions};
use sqlx::query::QueryScalar;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection, PgExecutor, PgPool};
use tokio::runtime::{Handle, Id};
use tokio::sync::mpsc::error::SendError;
use tokio::sync::oneshot::error::RecvError;
use tokio::sync::{AcquireError, Mutex, OnceCell, OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio::time::Instant;

use crate::decisions::{Cause, Channel, LEASE, Next, Settlement, Status};
use crate::messages::{self, Attempts, Call, Envelope, InitialPosition, Lease, PositiveDuration, Reply, Waited};
use crate::task::{Spawned, runtime};
use crate::{Code, WorkerError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Disposition {
    Job,
    Merged,
    Event,
    Duplicate,
    Conflict,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const MINIMUM: i64 = 5;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Home<'name> {
    pub name: &'name str,
    pub channel: Channel,
    pub retention: PositiveDuration,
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
    attempt: NonZero<i32>,
    enqueued_at: jiff_sqlx::Timestamp,
    headers: Json<BTreeMap<String, String>>,
    message: Box<RawValue>,
}

#[derive(Debug, FromRow)]
struct Entry {
    position: i64,
    id: String,
    delivery: String,
    attempt: NonZero<i32>,
    at: jiff_sqlx::Timestamp,
    headers: Json<BTreeMap<String, String>>,
    payload: Box<RawValue>,
}

#[derive(Debug)]
struct Gathered {
    name: String,
    send: messages::Send,
    reply: oneshot::Sender<Result<String, WorkerError>>,
    permit: OwnedSemaphorePermit,
}

#[derive(Debug, Serialize, Deserialize)]
struct Admitted {
    id: String,
    accepted: i64,
    disposition: Disposition,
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
    took: Option<Duration>,
    busy: Option<Duration>,
    since: Option<Instant>,
}

#[derive(Debug)]
enum Target {
    Queue { name: Arc<str>, version: Option<Arc<str>> },
    Stream { name: Arc<str>, group: Arc<str>, from: InitialPosition, held: Arc<Mutex<Group>> },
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
    refused: Arc<Held<Option<WorkerError>>>,
    budget: OnceCell<u32>,
    gathering: OnceLock<Gathering>,
}

impl Database {
    fn opened(url: &str) -> Result<Arc<Self>, WorkerError> {
        #[cfg_attr(dylint_lib = "rasm_lints", expect(interior_mutable_static, reason = "One pool per runtime and URL is a fact of the process"))]
        static OPENED: LazyLock<Held<HashMap<(Id, String), Weak<Database>>>> = LazyLock::new(|| Held::new(HashMap::new()));
        let runtime = runtime()?;
        let mut opened = OPENED.lock().unwrap_or_else(PoisonError::into_inner);
        opened.retain(|_, held| held.strong_count() > 0);
        let key = (runtime.id(), url.to_owned());
        if let Some(held) = opened.get(&key).and_then(Weak::upgrade) {
            return Ok(held);
        }
        let refused = Arc::new(Held::new(None));
        let checking = Arc::clone(&refused);
        let options = PgPoolOptions::new().max_connections(4).after_connect(move |connection, _| {
            let slot = Arc::clone(&checking);
            Box::pin(async move {
                let read = sqlx::query_scalar::<_, Option<i64>>("SELECT zirbana.version()").fetch_one(connection).await;
                let installed = match read {
                    Ok(installed) => installed,
                    Err(sqlx::Error::Database(answer)) if answer.try_downcast_ref::<PgDatabaseError>().is_some_and(|answered| matches!(answered.code(), "42883" | "3F000")) => None,
                    Err(failure) => return Err(failure),
                };
                let refusal = installed.filter(|held| (MINIMUM..=version()).contains(held)).map_or(Some(WorkerError::Version { installed }), |_| None);
                slot.lock().unwrap_or_else(PoisonError::into_inner).clone_from(&refusal);
                refusal.map_or(Ok(()), |version| Err(sqlx::Error::Configuration(Box::new(version))))
            })
        });
        let entered = runtime.enter();
        let pool = options.connect_lazy_with(url.parse()?);
        drop(entered);
        let database = Arc::new(Self { runtime, pool, refused, budget: OnceCell::new(), gathering: OnceLock::new() });
        opened.insert(key, Arc::downgrade(&database));
        Ok(database)
    }

    fn refusal(&self, failure: WorkerError) -> WorkerError {
        match failure {
            WorkerError::Store { code: _, source } if matches!(*source, sqlx::Error::PoolTimedOut) =>
                self.refused.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or(WorkerError::Store { code: Code::Unreachable, source }),
            other => other,
        }
    }

    async fn budget(&self) -> Result<u32, WorkerError> {
        let read = async || {
            let budget = sqlx::query_scalar::<_, i32>("SELECT least(pg_size_bytes(current_setting('work_mem')), 2147483647)::int").fetch_one(&self.pool).await?;
            u32::try_from(budget).map_err(|source| WorkerError::from(sqlx::Error::Decode(Box::new(source))))
        };
        self.budget.get_or_try_init(read).await.copied().map_err(|failure| self.refusal(failure))
    }
}

#[derive(Debug)]
pub(crate) struct Postgres {
    database: Arc<Database>,
    target: Target,
    attempts: Attempts,
}

impl Postgres {
    // --- [OPEN]

    pub(crate) fn queue(url: &str, name: String, attempts: Attempts, version: Option<String>) -> Result<Self, WorkerError> {
        Ok(Self { database: Database::opened(url)?, target: Target::Queue { name: name.into(), version: version.map(Into::into) }, attempts })
    }

    pub(crate) fn stream(url: &str, name: String, group: String, from: InitialPosition, attempts: Attempts) -> Result<Self, WorkerError> {
        let target = Target::Stream { name: name.into(), group: group.into(), from, held: Arc::default() };
        Ok(Self { database: Database::opened(url)?, target, attempts })
    }

    // --- [CALLS]

    pub(crate) fn lease(&self, count: NonZero<u16>) -> BoxFuture<'static, Result<Vec<Envelope>, WorkerError>> {
        let (database, attempts, wanted) = (Arc::clone(&self.database), self.attempts.get().cast_signed(), NonZero::<i32>::from(count));
        match &self.target {
            Target::Queue { name, version } => {
                let (name, version) = (Arc::clone(name), version.clone());
                guarded(Arc::clone(&database), async move {
                    let statement = "SELECT id, delivery, attempt, enqueued_at, headers, message FROM zirbana.lease($1, $2, $3, $4, $5)";
                    let leasing = sqlx::query_as::<_, Leased>(statement).bind(&*name).bind(attempts).bind(wanted).bind(LEASE).bind(version.as_deref());
                    let leased = bounded(&database.pool, async |connection| leasing.fetch_all(connection).await).await?;
                    Ok(leased.into_iter().map(Envelope::try_from).collect::<Result<_, _>>()?)
                })
            }
            Target::Stream { name, group, from, held } => guarded(Arc::clone(&database), read(database, Arc::clone(name), Arc::clone(group), *from, Arc::clone(held), attempts)),
        }
    }

    pub(crate) fn renew(&self, leases: Vec<Lease>) -> BoxFuture<'static, Result<Vec<(Lease, Status)>, WorkerError>> {
        let database = Arc::clone(&self.database);
        match &self.target {
            Target::Queue { name: _, version: _ } => guarded(Arc::clone(&database), async move {
                let (ids, deliveries) = leases.iter().map(|lease| (lease.id.as_str(), lease.delivery.as_str())).collect::<(Vec<_>, Vec<_>)>();
                let renewing = sqlx::query_scalar::<_, Status>("SELECT zirbana.renew($1::uuid[], $2::uuid[], $3)::text").bind(ids).bind(deliveries).bind(LEASE);
                let statuses = bounded(&database.pool, async |connection| renewing.fetch_all(connection).await).await?;
                Ok(iter::zip(leases, statuses).collect())
            }),
            Target::Stream { name, group, from: _, held } => {
                let (name, group, held) = (Arc::clone(name), Arc::clone(group), Arc::clone(held));
                guarded(Arc::clone(&database), async move {
                    let mut holding = held.lock().await;
                    let (want, done) = holding.want.clone().unzip();
                    let renewing = sqlx::query_scalar::<_, Status>("SELECT zirbana.renew($1, $2, $3::uuid, $4, $5, $6::uuid)::text").bind(&*name).bind(&*group).bind(holding.token.as_deref());
                    let status = bounded(&database.pool, async |connection| renewing.bind(LEASE).bind(want).bind(done).fetch_one(connection).await).await?;
                    *holding = match status {
                        Status::Applied | Status::Busy => Group { want: None, ..mem::take(&mut *holding) },
                        Status::Lost => Group::default(),
                    };
                    Ok(leases.into_iter().map(|lease| (lease, status)).collect())
                })
            }
        }
    }

    pub(crate) fn settle(&self, settlements: Vec<Settlement>) -> BoxFuture<'static, Result<Vec<(Settlement, Status)>, WorkerError>> {
        let database = Arc::clone(&self.database);
        match &self.target {
            Target::Queue { name: _, version: _ } => guarded(Arc::clone(&database), async move {
                let (ids, deliveries, nexts, delays) = settlements
                    .iter()
                    .map(|settlement| {
                        let (next, delay) = match settlement.next {
                            Next::Done => ("done", None),
                            Next::Retry(delay) => ("retry", Some(delay)),
                            Next::Dead(Cause::Failed) => ("failed", None),
                            Next::Dead(Cause::Attempts) => ("attempts", None),
                            Next::Dead(Cause::Diverged) => ("diverged", None),
                        };
                        (settlement.lease.id.as_str(), settlement.lease.delivery.as_str(), next, delay)
                    })
                    .collect::<(Vec<_>, Vec<_>, Vec<_>, Vec<_>)>();
                let settling = sqlx::query_scalar::<_, Status>("SELECT zirbana.settle($1::uuid[], $2::uuid[], $3::text[], $4::interval[])::text").bind(ids).bind(deliveries).bind(nexts).bind(delays);
                let statuses = bounded(&database.pool, async |connection| settling.fetch_all(connection).await).await?;
                Ok(iter::zip(settlements, statuses).collect())
            }),
            Target::Stream { name, group, from: _, held } => guarded(Arc::clone(&database), passed(database, Arc::clone(name), Arc::clone(group), Arc::clone(held), settlements)),
        }
    }

    pub(crate) fn release(&self) -> BoxFuture<'static, Result<(), WorkerError>> {
        let database = Arc::clone(&self.database);
        match &self.target {
            Target::Queue { name: _, version: _ } => Box::pin(core::future::ready(Ok(()))),
            Target::Stream { name, group, from: _, held } => {
                let (name, group, held) = (Arc::clone(name), Arc::clone(group), Arc::clone(held));
                guarded(Arc::clone(&database), async move {
                    let mut holding = held.lock().await;
                    let (want, done) = holding.want.clone().unzip();
                    let statement = "SELECT zirbana.renew($1, $2, $3::uuid, $4, $5, $6::uuid)::text";
                    let release = sqlx::query_scalar::<_, Status>(statement).bind(&*name).bind(&*group).bind(holding.token.clone()).bind(Duration::ZERO).bind(want).bind(done);
                    let releasing = holding.token.is_some().then(|| bounded(&database.pool, async |connection| release.fetch_one(connection).await));
                    OptionFuture::from(releasing).await.transpose()?;
                    *holding = Group::default();
                    Ok(())
                })
            }
        }
    }

    pub(crate) fn fire(&self, slot: Timestamp) -> BoxFuture<'static, Result<(), WorkerError>> {
        let database = Arc::clone(&self.database);
        let name = match &self.target {
            Target::Queue { name, version: _ } | Target::Stream { name, group: _, from: _, held: _ } => Arc::clone(name),
        };
        guarded(Arc::clone(&self.database), async move {
            let fired = sqlx::query("SELECT zirbana.schedule($1, $2)").bind(&*name).bind(jiff_sqlx::Timestamp::from(slot));
            bounded(&database.pool, async |connection| fired.execute(connection).await).await?;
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
        let budget = database.budget().await?;
        let gathering = database.gathering.get_or_init(|| {
            let (asks, asked) = mpsc::unbounded_channel();
            let task = Spawned::new(database.runtime.spawn(gathered(database.pool.clone(), budget, asked)));
            Gathering { asks, admission: Arc::new(Semaphore::new(usize::try_from(budget).unwrap_or(usize::MAX))), budget, task }
        });
        let permits = u32::try_from(send.cost(name)).map_or(gathering.budget, |cost| cost.min(gathering.budget));
        let asked = async {
            let permit = Arc::clone(&gathering.admission).acquire_many_owned(permits).await.map_err(|AcquireError { .. }| WorkerError::Ended { source: None })?;
            let (reply, answer) = oneshot::channel();
            gathering.asks.send(Gathered { name: name.to_owned(), send, reply, permit }).map_err(|SendError(_unasked)| WorkerError::Ended { source: None })?;
            answer.await.map_err(|RecvError { .. }| WorkerError::Ended { source: None })
        };
        match asked.await {
            Ok(answered) => answered.map_err(|failure| database.refusal(failure)),
            Err(unanswered) => gathering.task.ended(Err(unanswered)).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn version() -> i64 { migrator().iter().map(|migration| migration.version).max().unwrap_or(MINIMUM) }

pub async fn install(connection: &mut PgConnection, homes: impl IntoIterator<Item = Home<'_>>) -> Result<(), WorkerError> {
    migrator().run(&mut *connection).await?;
    for Home { name, channel, retention, senders } in homes {
        let statement = sqlx::query("SELECT zirbana.home($1, $2, $3, $4)").bind(name).bind(channel == Channel::Stream).bind(retention.get()).bind(senders);
        statement.execute(&mut *connection).await?;
    }
    Ok(())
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

pub async fn complete<'executor>(executor: impl PgExecutor<'executor>, id: &str, delivery: &str) -> Result<(), WorkerError> {
    sqlx::query("SELECT zirbana.complete($1::uuid, $2::uuid)").bind(id).bind(delivery).execute(executor).await?;
    Ok(())
}

pub async fn journal<'executor>(executor: impl PgExecutor<'executor>, call: &Call) -> Result<Reply, WorkerError> {
    match call {
        Call::Step { id, delivery, name, result } => {
            let statement =
                sqlx::query_scalar::<_, Option<Json<Box<RawValue>>>>("SELECT zirbana.step($1::uuid, $2::uuid, $3, $4)").bind(id).bind(delivery).bind(name).bind(result.as_deref().map(Json));
            Ok(Reply::Step { result: statement.fetch_one(executor).await?.map(|Json(recorded)| recorded) })
        }
        Call::Sleep { id, delivery, duration } => {
            let statement = sqlx::query_scalar::<_, bool>("SELECT zirbana.sleep($1::uuid, $2::uuid, $3)").bind(id).bind(delivery).bind(duration.get());
            Ok(Reply::Sleep(statement.fetch_one(executor).await?))
        }
        Call::Wait { id, delivery, name, timeout } => {
            let statement = sqlx::query_scalar::<_, Option<Json<Waited>>>("SELECT zirbana.wait($1::uuid, $2::uuid, $3, $4)").bind(id).bind(delivery).bind(name).bind(timeout.get());
            Ok(Reply::Wait(statement.fetch_one(executor).await?.map(|Json(waited)| waited)))
        }
        Call::Emit { queue, name, payload } => {
            let statement = sqlx::query_scalar::<_, i32>("SELECT zirbana.emit($1, $2, $3::json)").bind(queue).bind(name).bind(payload.get());
            let woken = statement.fetch_one(executor).await?;
            Ok(Reply::Emit(usize::try_from(woken).map_err(|source| sqlx::Error::Decode(Box::new(source)))?))
        }
        Call::Key { id, name } => Ok(Reply::Key(crate::decisions::key(id, name))),
    }
}

pub async fn transfer(source: &PgPool, home: &PgPool) -> Result<Vec<Disposition>, WorkerError> {
    let Json(homed) = sqlx::query_scalar::<_, Json<Box<RawValue>>>("SELECT zirbana.homed()").fetch_one(home).await?;
    let Json(taken) = sqlx::query_scalar::<_, Json<Box<RawValue>>>("SELECT zirbana.take($1::json)").bind(homed.get()).fetch_one(source).await?;
    let Json(admitted) = sqlx::query_scalar::<_, Json<Vec<Admitted>>>("SELECT zirbana.admit($1::json)").bind(taken.get()).fetch_one(home).await?;
    sqlx::query("SELECT zirbana.ack($1::jsonb::json)").bind(Json(&admitted)).execute(source).await?;
    Ok(admitted.into_iter().map(|Admitted { id: _, accepted: _, disposition }| disposition).collect())
}

pub async fn retire(source: &PgPool, home: &PgPool) -> Result<i64, WorkerError> {
    let origin = sqlx::query_scalar::<_, String>("SELECT origin::text FROM zirbana.self").fetch_one(source).await?;
    let Json(marks) = sqlx::query_scalar::<_, Json<Box<RawValue>>>("SELECT zirbana.marks()").fetch_one(source).await?;
    let mut retired = 0;
    loop {
        let pass = sqlx::query_scalar::<_, i32>("SELECT zirbana.retire($1::uuid, $2::json)").bind(&origin).bind(marks.get()).fetch_one(home).await?;
        match pass {
            0 => return Ok(retired),
            gone => retired += i64::from(gone),
        }
    }
}

pub async fn reopen(source: &PgPool, home: &PgPool) -> Result<i32, WorkerError> {
    let Json(homed) = sqlx::query_scalar::<_, Json<Box<RawValue>>>("SELECT zirbana.homed()").fetch_one(home).await?;
    Ok(sqlx::query_scalar::<_, i32>("SELECT zirbana.reopen($1::json)").bind(homed.get()).fetch_one(source).await?)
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

async fn bounded<T>(pool: &PgPool, call: impl AsyncFnOnce(&mut PgConnection) -> Result<T, sqlx::Error>) -> Result<T, sqlx::Error> {
    let mut transaction = pool.begin_with("BEGIN; SET LOCAL lock_timeout = '1s'; SET LOCAL statement_timeout = '5s'").await?;
    let answered = call(&mut transaction).await?;
    transaction.commit().await?;
    Ok(answered)
}

fn guarded<T>(database: Arc<Database>, call: impl Future<Output = Result<T, WorkerError>> + Send + 'static) -> BoxFuture<'static, Result<T, WorkerError>>
where T: Send + 'static {
    Box::pin(async move { call.await.map_err(|failure| database.refusal(failure)) })
}

fn counted(attempt: NonZero<i32>) -> Result<NonZero<u32>, sqlx::Error> { NonZero::<u32>::try_from(attempt).map_err(|source| sqlx::Error::Decode(Box::new(source))) }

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

async fn read(database: Arc<Database>, name: Arc<str>, group: Arc<str>, from: InitialPosition, held: Arc<Mutex<Group>>, attempts: i32) -> Result<Vec<Envelope>, WorkerError> {
    let mut holding = held.lock().await;
    if holding.retry.is_some_and(|until| until > Instant::now()) {
        return Ok(Vec::new());
    }
    if holding.window.is_empty() {
        let claim = sqlx::query_scalar::<_, Option<String>>("SELECT zirbana.claim($1, $2, $3, $4)::text").bind(&*name).bind(&*group).bind(from == InitialPosition::Start).bind(LEASE);
        let Some(token) = (match holding.token.clone() {
            Some(token) => Some(token),
            None => bounded(&database.pool, async |connection| claim.fetch_one(connection).await).await?,
        }) else {
            return Ok(Vec::new());
        };
        let (want, done) = holding.want.clone().unzip();
        let size = holding.took.zip(holding.busy).map_or(1, |(took, busy)| i32::try_from(took.as_micros().div_ceil(busy.as_micros().max(1))).unwrap_or(500).clamp(1, 500));
        let statement = "SELECT position, id::text, delivery::text, attempt, at, headers, payload FROM zirbana.hand($1, $2, $3::uuid, $4, $5::uuid, $6, $7, $8)";
        let handing = sqlx::query_as::<_, Entry>(statement).bind(&*name).bind(&*group).bind(&token).bind(want).bind(done).bind(holding.from).bind(LEASE).bind(size);
        let asked = Instant::now();
        let window = match bounded(&database.pool, async |connection| handing.fetch_all(connection).await).await.map_err(WorkerError::from) {
            Err(WorkerError::Store { code: Code::Lapsed, source: _ }) => {
                *holding = Group::default();
                return Ok(Vec::new());
            }
            other => other?,
        };
        let took = asked.elapsed();
        let window = window.into_iter().map(Entry::enveloped).collect::<Result<VecDeque<_>, _>>()?;
        let reach = window.back().map(|(position, _)| position + 1);
        *holding = Group { token: Some(token), window, want: None, from: reach.or(holding.from), retry: None, took: Some(took), ..mem::take(&mut *holding) };
    }
    while let Some((position, envelope)) = holding.window.pop_front() {
        if envelope.lease.attempt.get() <= attempts.cast_unsigned() {
            holding.handed.insert(envelope.lease.delivery.clone(), position);
            return Ok(vec![envelope]);
        }
        let parking = sqlx::query_scalar::<_, Status>("SELECT zirbana.park($1, $2, $3::uuid, NULL, NULL, $4, $5::uuid, 'attempts')::text").bind(&*name).bind(&*group).bind(holding.token.clone());
        let parked = parking.bind(position).bind(&envelope.lease.delivery);
        if bounded(&database.pool, async |connection| parked.fetch_one(connection).await).await? == Status::Lost {
            *holding = Group::default();
            return Ok(Vec::new());
        }
    }
    Ok(Vec::new())
}

async fn passed(database: Arc<Database>, name: Arc<str>, group: Arc<str>, held: Arc<Mutex<Group>>, settlements: Vec<Settlement>) -> Result<Vec<(Settlement, Status)>, WorkerError> {
    const PARK: &str = "SELECT zirbana.park($1, $2, $3::uuid, $4, $5::uuid, $6, $7::uuid, $8::zirbana.cause)::text";
    let mut holding = held.lock().await;
    let mut answered = Vec::new();
    for settlement in settlements {
        let Some(position) = holding.handed.remove(&settlement.lease.delivery) else {
            answered.push((settlement, Status::Lost));
            continue;
        };
        let (want, done) = holding.want.clone().unzip();
        let parking = sqlx::query_scalar::<_, Status>(PARK).bind(&*name).bind(&*group).bind(holding.token.clone()).bind(want).bind(done).bind(position).bind(&settlement.lease.delivery);
        let status = match settlement.next {
            Next::Done | Next::Retry(_) => Status::Applied,
            Next::Dead(cause) => {
                let parked = parking.bind(cause.to_string());
                bounded(&database.pool, async |connection| parked.fetch_one(connection).await).await?
            }
        };
        holding.want = match settlement.next {
            Next::Done => Some((position + 1, settlement.lease.delivery.clone())),
            Next::Retry(_) => holding.want.take(),
            Next::Dead(_) => None,
        };
        if let Next::Retry(delay) = settlement.next {
            holding.window.clear();
            (holding.from, holding.retry) = (Some(position), Instant::now().checked_add(delay));
        }
        if status == Status::Lost {
            *holding = Group::default();
        }
        let settled = Instant::now();
        holding.busy = holding.since.replace(settled).map(|since| settled.duration_since(since)).or(holding.busy);
        answered.push((settlement, status));
    }
    Ok(answered)
}

async fn gathered(pool: PgPool, budget: u32, mut asked: mpsc::UnboundedReceiver<Gathered>) {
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
    let mut taken = Vec::new();
    while asked.recv_many(&mut taken, usize::MAX).await > 0 {
        while !taken.is_empty() {
            let totals = taken.iter().scan(0_usize, |spent, Gathered { name, send, reply: _, permit: _ }| {
                *spent = spent.saturating_add(send.cost(name));
                Some(*spent)
            });
            let fits = totals.take_while(|spent| *spent <= budget as usize).count().max(1);
            let rest = taken.split_off(fits);
            sent(&pool, mem::replace(&mut taken, rest)).await;
        }
    }
}
