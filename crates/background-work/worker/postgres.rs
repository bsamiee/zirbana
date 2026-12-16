use core::num::NonZero;
use core::time::Duration;
use core::{iter, mem, slice};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{self, Arc, LazyLock, OnceLock, PoisonError, Weak};

use futures::future::{OptionFuture, join_all};
use futures::stream::{self, StreamExt as _, TryStreamExt as _};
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

impl TryFrom<Entry> for (i64, Envelope) {
    type Error = sqlx::Error;

    fn try_from(value: Entry) -> Result<Self, Self::Error> {
        let Entry { position, id, delivery, attempt, at, headers: Json(headers), payload } = value;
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
    Queue { name: String, version: Option<String> },
    Stream { name: String, group: String, from: InitialPosition, held: Box<Mutex<Group>> },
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
    refused: Arc<sync::Mutex<Option<WorkerError>>>,
    budget: OnceCell<u32>,
    gathering: OnceLock<Gathering>,
}

impl Database {
    fn opened(url: &str) -> Result<Arc<Self>, WorkerError> {
        #[cfg_attr(dylint_lib = "taraz", expect(interior_mutable_static, reason = "One pool per runtime and URL is a fact of the process"))]
        static OPENED: LazyLock<sync::Mutex<HashMap<(Id, String), Weak<Database>>>> = LazyLock::new(|| sync::Mutex::new(HashMap::new()));
        let runtime = runtime()?;
        let mut opened = OPENED.lock().unwrap_or_else(PoisonError::into_inner);
        opened.retain(|_, held| held.strong_count() > 0);
        let key = (runtime.id(), url.to_owned());
        let existing = opened.get(&key).and_then(Weak::upgrade);
        let validate = async |connection: &mut PgConnection, slot: Arc<sync::Mutex<Option<WorkerError>>>| {
            let read = sqlx::query_scalar::<_, Option<i64>>("SELECT zirbana.version()").fetch_one(connection).await;
            let installed = match read {
                Err(sqlx::Error::Database(answer)) if answer.try_downcast_ref::<PgDatabaseError>().is_some_and(|answered| matches!(answered.code(), "42883" | "3F000")) => None,
                other => other?,
            };
            let refusal = installed.filter(|held| (MINIMUM..=version()).contains(held)).map_or(Some(WorkerError::Version { installed }), |_| None);
            slot.lock().unwrap_or_else(PoisonError::into_inner).clone_from(&refusal);
            refusal.map_or(Ok(()), |version| Err(sqlx::Error::Configuration(Box::new(version))))
        };
        match existing {
            Some(held) => Ok(held),
            None => {
                let refused = Arc::new(sync::Mutex::new(None));
                let checking = refused.clone();
                let options = PgPoolOptions::new().max_connections(4).after_connect(move |connection, _| Box::pin(validate(connection, checking.clone())));
                let entered = runtime.enter();
                let pool = options.connect_lazy_with(url.parse()?);
                drop(entered);
                let database = Arc::new(Self { runtime, pool, refused, budget: OnceCell::new(), gathering: OnceLock::new() });
                opened.insert(key, Arc::downgrade(&database));
                Ok(database)
            }
        }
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

#[derive(Debug, Clone)]
pub(crate) struct Postgres {
    database: Arc<Database>,
    target: Arc<Target>,
    attempts: Attempts,
}

impl Postgres {
    // --- [OPEN]

    pub(crate) fn queue(url: &str, name: String, attempts: Attempts, version: Option<String>) -> Result<Self, WorkerError> {
        Ok(Self { database: Database::opened(url)?, target: Arc::new(Target::Queue { name, version }), attempts })
    }

    pub(crate) fn stream(url: &str, name: String, group: String, from: InitialPosition, attempts: Attempts) -> Result<Self, WorkerError> {
        let target = Target::Stream { name, group, from, held: Box::default() };
        Ok(Self { database: Database::opened(url)?, target: Arc::new(target), attempts })
    }

    // --- [CALLS]

    pub(crate) async fn guarded<T>(&self, call: impl Future<Output = Result<T, WorkerError>>) -> Result<T, WorkerError> { call.await.map_err(|failure| self.database.refusal(failure)) }

    pub(crate) async fn lease(&self, count: NonZero<u16>) -> Result<Vec<Envelope>, WorkerError> {
        let pool = &self.database.pool;
        let attempts = self.attempts.get().cast_signed();
        match &*self.target {
            Target::Queue { name, version } => {
                let statement = "SELECT id, delivery, attempt, enqueued_at, headers, message FROM zirbana.lease($1, $2, $3, $4, $5)";
                let leasing = sqlx::query_as::<_, Leased>(statement).bind(name).bind(attempts).bind(NonZero::<i32>::from(count)).bind(LEASE).bind(version.as_deref());
                let leased = bounded(pool, async |connection| leasing.fetch_all(connection).await).await?;
                Ok(leased.into_iter().map(Envelope::try_from).collect::<Result<_, _>>()?)
            }
            Target::Stream { name, group, from, held } => {
                let mut holding = held.lock().await;
                let waiting = holding.retry.is_some_and(|until| until > Instant::now());
                let claim = sqlx::query_scalar::<_, Option<String>>("SELECT zirbana.claim($1, $2, $3, $4)::text").bind(name).bind(group).bind(*from == InitialPosition::Start).bind(LEASE);
                let claimed = match (&holding.token, holding.window.is_empty(), waiting) {
                    (Some(token), true, false) => Some(token.clone()),
                    (None, true, false) => bounded(pool, async |connection| claim.fetch_one(connection).await).await?,
                    (_, false, _) | (_, true, true) => None,
                };
                let fill = async |token: String| {
                    let (want, done) = holding.want.clone().unzip();
                    let size = holding.took.zip(holding.busy).map_or(1, |(took, busy)| i32::try_from(took.as_micros().div_ceil(busy.as_micros().max(1))).unwrap_or(500).clamp(1, 500));
                    let statement = "SELECT position, id::text, delivery::text, attempt, at, headers, payload FROM zirbana.hand($1, $2, $3::uuid, $4, $5::uuid, $6, $7, $8)";
                    let handing = sqlx::query_as::<_, Entry>(statement).bind(name).bind(group).bind(&token).bind(want).bind(done).bind(holding.from).bind(LEASE).bind(size);
                    let asked = Instant::now();
                    let rows = bounded(pool, async |connection| handing.fetch_all(connection).await).await?;
                    let took = asked.elapsed();
                    let window = rows.into_iter().map(TryInto::try_into).collect::<Result<VecDeque<(i64, Envelope)>, _>>()?;
                    let reach = window.back().map(|(position, _)| position + 1);
                    Ok::<_, sqlx::Error>((token, window, reach, took))
                };
                let filled = OptionFuture::from(claimed.map(fill)).await.transpose();
                match filled {
                    Ok(Some((token, window, reach, took))) =>
                        *holding = Group { token: Some(token), window, want: None, from: reach.or(holding.from), retry: None, took: Some(took), ..mem::take(&mut *holding) },
                    Err(failure) if Code::from(&failure) == Code::Lapsed => *holding = Group::default(),
                    other => drop(other?),
                }
                let holding = &mut *holding;
                let token = holding.token.as_deref();
                let exhausted = iter::from_fn(|| match holding.window.front() {
                    Some((_, envelope)) if !waiting && envelope.lease.attempt.get() > attempts.cast_unsigned() => holding.window.pop_front(),
                    Some(_) | None => None,
                });
                let parked = stream::iter(exhausted).then(async |(position, envelope)| {
                    let parking = sqlx::query_scalar::<_, Status>("SELECT zirbana.park($1, $2, $3::uuid, NULL, NULL, $4, $5::uuid, 'attempts')::text");
                    let parked = parking.bind(name).bind(group).bind(token).bind(position).bind(envelope.lease.delivery);
                    bounded(pool, async |connection| parked.fetch_one(connection).await).await
                });
                let lost = parked.try_any(|status| core::future::ready(status == Status::Lost)).await?;
                let next = match (lost, waiting) {
                    (true, _) => {
                        *holding = Group::default();
                        None
                    }
                    (false, true) => None,
                    (false, false) => holding.window.pop_front(),
                };
                Ok(next
                    .into_iter()
                    .map(|(position, envelope)| {
                        holding.handed.insert(envelope.lease.delivery.clone(), position);
                        envelope
                    })
                    .collect())
            }
        }
    }

    pub(crate) async fn renew(&self, leases: Vec<Lease>) -> Result<Vec<(Lease, Status)>, WorkerError> {
        let pool = &self.database.pool;
        match &*self.target {
            Target::Queue { name: _, version: _ } => {
                let (ids, deliveries) = leases.iter().map(|lease| (lease.id.as_str(), lease.delivery.as_str())).collect::<(Vec<_>, Vec<_>)>();
                let renewing = sqlx::query_scalar::<_, Status>("SELECT zirbana.renew($1::uuid[], $2::uuid[], $3)::text").bind(ids).bind(deliveries).bind(LEASE);
                let statuses = bounded(pool, async |connection| renewing.fetch_all(connection).await).await?;
                Ok(iter::zip(leases, statuses).collect())
            }
            Target::Stream { name, group, from: _, held } => {
                let mut holding = held.lock().await;
                let (want, done) = holding.want.clone().unzip();
                let renewing = sqlx::query_scalar::<_, Status>("SELECT zirbana.renew($1, $2, $3::uuid, $4, $5, $6::uuid)::text").bind(name).bind(group).bind(holding.token.as_deref());
                let status = bounded(pool, async |connection| renewing.bind(LEASE).bind(want).bind(done).fetch_one(connection).await).await?;
                *holding = match status {
                    Status::Applied | Status::Busy => Group { want: None, ..mem::take(&mut *holding) },
                    Status::Lost => Group::default(),
                };
                Ok(leases.into_iter().map(|lease| (lease, status)).collect())
            }
        }
    }

    pub(crate) async fn settle(&self, settlements: Vec<Settlement>) -> Result<Vec<(Settlement, Status)>, WorkerError> {
        let pool = &self.database.pool;
        match &*self.target {
            Target::Queue { name: _, version: _ } => {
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
                let statuses = bounded(pool, async |connection| settling.fetch_all(connection).await).await?;
                Ok(iter::zip(settlements, statuses).collect())
            }
            Target::Stream { name, group, from: _, held } => {
                let mut holding = held.lock().await;
                let park = async |token: Option<String>, want: Option<(i64, String)>, position: i64, delivery: String, cause: Cause| {
                    let statement = "SELECT zirbana.park($1, $2, $3::uuid, $4, $5::uuid, $6, $7::uuid, $8::zirbana.cause)::text";
                    let (want, done) = want.unzip();
                    let parking = sqlx::query_scalar::<_, Status>(statement).bind(name).bind(group).bind(token).bind(want).bind(done).bind(position).bind(delivery);
                    bounded(pool, async |connection| parking.bind(cause.to_string()).fetch_one(connection).await).await
                };
                let pass = async |(state, settlement): (&mut Group, Settlement)| {
                    let delivery = &settlement.lease.delivery;
                    let position = state.handed.remove(delivery);
                    let status = match (position, settlement.next) {
                        (None, Next::Done | Next::Retry(_) | Next::Dead(_)) => Status::Lost,
                        (Some(at), Next::Dead(cause)) => {
                            let status = park(state.token.clone(), state.want.clone(), at, delivery.clone(), cause).await?;
                            state.want = None;
                            status
                        }
                        (Some(at), Next::Done) => {
                            state.want = Some((at + 1, delivery.clone()));
                            Status::Applied
                        }
                        (Some(at), Next::Retry(delay)) => {
                            state.window.clear();
                            (state.from, state.retry) = (Some(at), Instant::now().checked_add(delay));
                            Status::Applied
                        }
                    };
                    _ = (position.is_some() && status == Status::Lost).then(|| *state = Group::default());
                    let settled = position.map(|_| Instant::now());
                    let previous = settled.and_then(|at| state.since.replace(at));
                    state.busy = settled.zip(previous).map(|(at, since)| at.duration_since(since)).or(state.busy);
                    Ok::<_, WorkerError>((settlement, status))
                };
                stream::try_unfold((&mut *holding, settlements.into_iter()), async |(state, mut pending)| {
                    let result = OptionFuture::from(pending.next().map(|item| pass((&mut *state, item)))).await.transpose()?;
                    Ok::<_, WorkerError>(result.map(|answer| (answer, (state, pending))))
                })
                .try_collect()
                .await
            }
        }
    }

    pub(crate) async fn release(&self) -> Result<(), WorkerError> {
        match &*self.target {
            Target::Queue { name: _, version: _ } => Ok(()),
            Target::Stream { name, group, from: _, held } => {
                let mut holding = held.lock().await;
                let (want, done) = holding.want.clone().unzip();
                let statement = "SELECT zirbana.renew($1, $2, $3::uuid, $4, $5, $6::uuid)::text";
                let release = sqlx::query_scalar::<_, Status>(statement).bind(name).bind(group).bind(holding.token.clone()).bind(Duration::ZERO).bind(want).bind(done);
                let releasing = holding.token.is_some().then(|| bounded(&self.database.pool, async |connection| release.fetch_one(connection).await));
                OptionFuture::from(releasing).await.transpose()?;
                *holding = Group::default();
                Ok(())
            }
        }
    }

    pub(crate) async fn fire(&self, slot: Timestamp) -> Result<(), WorkerError> {
        let name = match &*self.target {
            Target::Queue { name, version: _ } | Target::Stream { name, group: _, from: _, held: _ } => name,
        };
        let fired = sqlx::query("SELECT zirbana.schedule($1, $2)").bind(name).bind(jiff_sqlx::Timestamp::from(slot));
        bounded(&self.database.pool, async |connection| fired.execute(connection).await).await?;
        Ok(())
    }

    pub(crate) async fn journal(&self, call: Call) -> Result<Reply, WorkerError> { self.guarded(journal(&self.database.pool, &call)).await }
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
            let permit = gathering.admission.clone().acquire_many_owned(permits).await.map_err(|AcquireError { .. }| WorkerError::Ended { source: None })?;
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
    stream::iter(homes.into_iter().map(Ok))
        .try_fold(connection, async |session, Home { name, channel, retention, senders }| {
            let statement = sqlx::query("SELECT zirbana.home($1, $2, $3, $4)").bind(name).bind(channel == Channel::Stream).bind(retention.get()).bind(senders);
            statement.execute(&mut *session).await?;
            Ok::<_, WorkerError>(session)
        })
        .await
        .map(|_| ())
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
    stream::try_unfold((), async |()| {
        let gone = sqlx::query_scalar::<_, i32>("SELECT zirbana.retire($1::uuid, $2::json)").bind(&origin).bind(marks.get()).fetch_one(home).await?;
        Ok::<_, WorkerError>((gone != 0).then_some((i64::from(gone), ())))
    })
    .try_fold(0, async |total, gone| Ok(total + gone))
    .await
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
    stream::iter(doomed.into_iter().map(Ok))
        .try_fold(0, async |unread, (stream, low, detach)| {
            let detaching = detach.map(async |statement| sqlx::raw_sql(sqlx::AssertSqlSafe(statement)).execute(pool).await);
            OptionFuture::from(detaching).await.transpose()?;
            let dropped = sqlx::query_scalar::<_, i64>("SELECT zirbana.dropped($1, $2)").bind(stream).bind(low).fetch_one(pool).await?;
            Ok(unread + dropped)
        })
        .await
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
