use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use jiff::Timestamp;
use serde_json::value::RawValue;
use sqlx::postgres::{PgBindIterExt, PgConnectOptions, PgListener, PgPoolOptions};
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, FromRow, PgConnection, PgExecutor, PgPool};
use tokio::sync::{OnceCell, watch};
use tokio::time::{Instant, sleep, timeout};
use tokio_util::task::AbortOnDropHandle;

use self::reader::Group;
use crate::errors::{Code, Fault, StepFailure};
use crate::leases::{Answered, LEASE, REST, Request, Settlement, Status};
use crate::protocol::{Call, Channel, DeadCause, DeadFilter, DeadLetter, Envelope, InitialPosition, JobStatus, Lease, PositiveDuration, Replay, Reply, StreamOrigin, Waited};
use crate::worker::{Config, Store, Worker};

pub mod maintenance;
mod observation;
pub use observation::observe;
mod reader;
pub mod schema;
mod sender;
pub use sender::{send, send_batch};

impl From<&sqlx::Error> for Code {
    fn from(error: &sqlx::Error) -> Self {
        match error {
            sqlx::Error::Database(source) => match source.code().as_deref().map(str::as_bytes) {
                Some(b"ZW001") => Self::Lapsed,
                Some(b"ZW002") => Self::Unknown,
                Some(b"ZW003") => Self::Unfit,
                Some(b"ZW004") => Self::Diverged,
                Some(b"ZW005") => Self::Misdirected,
                Some([b'0', b'8', ..]) => Self::Unreachable,
                Some([b'4', b'0', ..]) => Self::Rollback,
                Some([b'5', b'3', ..]) => Self::Resources,
                Some([b'5', b'5', ..]) => Self::Unavailable,
                Some(b"25P03" | b"25P04" | [b'5', b'7', ..]) => Self::Intervention,
                Some([b'5', b'8', ..]) => Self::System,
                Some(_) | None => Self::Refused,
            },
            sqlx::Error::Io(_) | sqlx::Error::Tls(_) | sqlx::Error::Protocol(_) | sqlx::Error::PoolTimedOut | sqlx::Error::WorkerCrashed | sqlx::Error::BeginFailed => Self::Unreachable,
            sqlx::Error::PoolClosed => Self::Closed,
            _ => Self::Refused,
        }
    }
}

impl From<sqlx::Error> for Fault {
    fn from(source: sqlx::Error) -> Self { Self::Store { code: Code::from(&source), source: Arc::new(source) } }
}

#[derive(Debug, FromRow)]
struct Leased {
    id: uuid::Uuid,
    delivery: uuid::Uuid,
    attempt: NonZero<i32>,
    enqueued_at: jiff_sqlx::Timestamp,
    headers: Json<BTreeMap<String, String>>,
    message: Box<RawValue>,
}

impl TryFrom<Leased> for Envelope {
    type Error = sqlx::Error;

    fn try_from(value: Leased) -> Result<Self, Self::Error> {
        let Leased { id, delivery, attempt, enqueued_at, headers: Json(headers), message } = value;
        Ok(Self { lease: Lease { id: id.to_string(), delivery: delivery.to_string(), attempt: counted(attempt)? }, enqueued: enqueued_at.to_jiff(), position: None, headers, payload: message })
    }
}

#[derive(Debug)]
enum Target {
    Queue { name: String, version: Option<String> },
    Stream(Box<Group>),
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
struct Database {
    pool: PgPool,
    gathering: OnceCell<sender::Gathering>,
    listener: OnceLock<AbortOnDropHandle<()>>,
    changed: watch::Sender<()>,
}

#[derive(Debug, Clone)]
pub struct Postgres(Arc<Database>);

impl Postgres {
    pub const DEFAULT_POOL_CONNECTIONS: u32 = 4;

    pub async fn connect_with(options: PgConnectOptions) -> Result<Self, Fault> { Ok(Self::new(PgPoolOptions::new().max_connections(Self::DEFAULT_POOL_CONNECTIONS).connect_with(options).await?)) }

    #[must_use]
    pub fn new(pool: PgPool) -> Self { Self(Arc::new(Database { pool, gathering: OnceCell::new(), listener: OnceLock::new(), changed: watch::Sender::new(()) })) }

    #[must_use]
    pub fn pool(&self) -> &PgPool { &self.0.pool }

    #[must_use]
    pub fn with_notifications(self, direct: PgConnectOptions) -> Self {
        self.0.listener.get_or_init(|| {
            let pool = self.0.pool.clone();
            let direct = PgPoolOptions::new().max_connections(1).connect_lazy_with(direct);
            let changed = self.0.changed.clone();
            AbortOnDropHandle::new(tokio::spawn(async move {
                let mut closed = pool.close_event();
                drop(
                    closed
                        .do_until(async {
                            while !pool.is_closed() {
                                let listening = async {
                                    let mut listener = PgListener::connect_with(&direct).await?;
                                    listener.eager_reconnect(false);
                                    listener.listen("zirbana_work").await?;
                                    changed.send_replace(());
                                    while listener.try_recv().await?.is_some() {
                                        changed.send_replace(());
                                    }
                                    Ok(())
                                };
                                let error: Result<(), sqlx::Error> = listening.await;
                                error.err().into_iter().for_each(|error| tracing::warn!(%error, "PostgreSQL work notifications interrupted"));
                                sleep(REST).await;
                            }
                        })
                        .await,
                );
                direct.close().await;
            }))
        });
        self
    }

    #[must_use]
    pub fn queue(&self, name: String, config: Config) -> Worker { self.worker(Target::Queue { name, version: config.version.clone() }, Channel::Queue, config) }

    #[must_use]
    pub fn stream(&self, name: String, group: String, from: InitialPosition, config: Config) -> Worker {
        self.worker(Target::Stream(Box::new(Group::new(name, group, from, config.stream_commit, Bounds::from_config(&config)))), Channel::Stream, config)
    }

    pub async fn emit(&self, queue: &str, name: &str, payload: &impl serde::Serialize) -> Result<usize, Fault> {
        let payload = serde_json::value::to_raw_value(payload)?;
        let emitted = bounded(&self.0.pool, async |connection| emit_raw(connection, queue, name, &payload).await).await?;
        self.0.changed.send_replace(());
        Ok(emitted)
    }

    pub async fn status(&self, queue: &str, id: &str) -> Result<Option<JobStatus>, Fault> {
        let row = sqlx::query_as::<_, (bool, bool, Option<jiff_sqlx::Timestamp>, Option<DeadCause>)>(
            "SELECT cancelled, coalesce(lease_until > clock_timestamp(), false), finished_at,
                    dead_cause::text FROM zirbana.job WHERE queue = $1 AND id = $2",
        )
        .bind(queue)
        .bind(parse_job(id)?)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.map(|(cancelled, leased, at, cause)| match (cancelled, at, cause) {
            (true, Some(at), _) => JobStatus::Cancelled { at: at.to_jiff() },
            (false, Some(at), Some(cause)) => JobStatus::Failed { at: at.to_jiff(), cause },
            (false, Some(at), None) => JobStatus::Completed { at: at.to_jiff() },
            (_, None, _) => JobStatus::Pending { leased },
        }))
    }

    pub async fn cancel(&self, queue: &str, id: &str) -> Result<bool, Fault> {
        let cancel = sqlx::query(
            "UPDATE zirbana.job SET state = 'done', cancelled = true, finished_at = clock_timestamp(), delivery = NULL, lease_until = NULL
             WHERE queue = $1 AND id = $2 AND state = 'waiting'",
        )
        .bind(queue)
        .bind(parse_job(id)?);
        Ok(bounded(self.pool(), async |connection| cancel.execute(connection).await).await?.rows_affected() != 0)
    }

    pub async fn discard_dead(&self, queue: &str, id: &str) -> Result<bool, Fault> {
        let discard = sqlx::query("DELETE FROM zirbana.job WHERE queue = $1 AND id = $2 AND state = 'dead'").bind(queue).bind(parse_job(id)?);
        Ok(bounded(self.pool(), async |connection| discard.execute(connection).await).await?.rows_affected() != 0)
    }

    pub async fn pause(&self, queue: &str, paused: bool) -> Result<bool, Fault> {
        let change = sqlx::query_scalar::<_, bool>(
            "WITH changed AS (UPDATE zirbana.queue SET paused = $2 WHERE name = $1 AND receiver IS NULL AND NOT stream AND paused IS DISTINCT FROM $2 RETURNING name)
             SELECT EXISTS (SELECT FROM changed)",
        )
        .bind(queue)
        .bind(paused);
        let changed = bounded(self.pool(), async |connection| change.fetch_one(connection).await).await?;
        changed.then(|| self.0.changed.send_replace(()));
        Ok(changed)
    }

    pub async fn rebind_version(&self, queue: &str, version: &str) -> Result<(), Fault> {
        let rebind = sqlx::query("SELECT zirbana.rebind_version($1, $2)").bind(queue).bind(version);
        bounded(self.pool(), async |connection| rebind.execute(connection).await).await?;
        self.0.changed.send_replace(());
        Ok(())
    }

    fn worker(&self, target: Target, channel: Channel, config: Config) -> Worker {
        let consumer = Consumer { database: self.clone(), target: Arc::new(target), poll_interval: config.poll_interval.map_or(REST, PositiveDuration::get), bounds: Bounds::from_config(&config) };
        Worker::spawn(Store::Postgres { consumer, changed: self.0.changed.subscribe() }, channel, config)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Consumer {
    database: Postgres,
    target: Arc<Target>,
    poll_interval: Duration,
    bounds: Bounds,
}

impl Consumer {
    pub(crate) fn pool(&self) -> &PgPool { self.database.pool() }

    pub(crate) async fn run(&self, request: Request) -> Result<Answered, Fault> {
        match request {
            Request::Lease { count, duration, attempts } => {
                let (envelopes, deadline) = self.lease(count, duration, attempts.get()).await?;
                let again = envelopes.is_empty().then(|| Instant::now() + self.poll_interval);
                Ok(Answered::Leased { envelopes, again, deadline: Some(deadline) })
            }
            Request::Renew { at, leases, duration } => Ok(Answered::Renewed { at, statuses: self.renew(leases, duration).await? }),
            Request::Settle { settlements } => self.settle(settlements).await.map(Answered::Settled),
            Request::Fire { slot } => self.fire(slot).await.map(|()| Answered::Fired { slot }),
            Request::Release => self.release().await.map(|()| Answered::Released),
        }
    }

    async fn lease(&self, count: NonZero<u16>, duration: Duration, attempts: u32) -> Result<(Vec<Envelope>, Instant), Fault> {
        let pool = &self.database.0.pool;
        match &*self.target {
            Target::Queue { name, version } => {
                let statement = "SELECT id, delivery, attempt, enqueued_at, headers, message FROM zirbana.lease($1, $2, $3, $4, $5)";
                let leasing = sqlx::query_as::<_, Leased>(statement).bind(name).bind(attempts.cast_signed()).bind(NonZero::<i32>::from(count)).bind(duration).bind(version.as_deref());
                let deadline = Instant::now() + duration;
                let leased = self.bounds.run(pool, async |connection| leasing.fetch_all(connection).await).await?;
                Ok((leased.into_iter().map(Envelope::try_from).collect::<Result<_, _>>()?, deadline))
            }
            Target::Stream(group) => group.lease(pool, count, attempts, duration).await,
        }
    }

    async fn renew(&self, leases: Vec<Lease>, duration: Duration) -> Result<Vec<(Lease, Status)>, Fault> {
        let pool = &self.database.0.pool;
        match &*self.target {
            Target::Queue { name: _, version: _ } => {
                let identities = leases.iter().map(lease_ids).collect::<Result<Vec<_>, _>>()?;
                let renewing = sqlx::query_scalar::<_, Status>("SELECT zirbana.renew($1::uuid[], $2::uuid[], $3)::text")
                    .bind(identities.iter().map(|&(id, _)| id).bind_iter())
                    .bind(identities.iter().map(|&(_, delivery)| delivery).bind_iter())
                    .bind(duration);
                let statuses = self.bounds.run(pool, async |connection| renewing.fetch_all(connection).await).await?;
                Ok(iter::zip(leases, statuses).collect())
            }
            Target::Stream(group) => group.renew(pool, leases, duration).await,
        }
    }

    async fn settle(&self, settlements: Vec<Settlement>) -> Result<Vec<(Settlement, Status)>, Fault> {
        let pool = &self.database.0.pool;
        match &*self.target {
            Target::Queue { name: _, version: _ } => {
                let identities = settlements.iter().map(|item| lease_ids(&item.lease)).collect::<Result<Vec<_>, _>>()?;
                let settling = sqlx::query_scalar::<_, Status>("SELECT zirbana.settle($1::uuid[], $2::uuid[], $3::text[], $4::interval[])::text")
                    .bind(identities.iter().map(|&(id, _)| id).bind_iter())
                    .bind(identities.iter().map(|&(_, delivery)| delivery).bind_iter())
                    .bind(settlements.iter().map(|item| item.next.parameters().0).bind_iter())
                    .bind(settlements.iter().map(|item| item.next.parameters().1).bind_iter());
                let statuses = self.bounds.run(pool, async |connection| settling.fetch_all(connection).await).await?;
                Ok(iter::zip(settlements, statuses).collect())
            }
            Target::Stream(group) => group.settle(pool, settlements).await,
        }
    }

    async fn release(&self) -> Result<(), Fault> {
        match &*self.target {
            Target::Queue { name: _, version: _ } => Ok(()),
            Target::Stream(group) => group.release(&self.database.0.pool).await,
        }
    }

    async fn fire(&self, slot: Timestamp) -> Result<(), Fault> {
        let name = match &*self.target {
            Target::Queue { name, version: _ } => name,
            Target::Stream(group) => &group.name,
        };
        let fired = sqlx::query("SELECT zirbana.schedule($1, $2)").bind(name).bind(jiff_sqlx::Timestamp::from(slot));
        self.bounds.run(&self.database.0.pool, async |connection| fired.execute(connection).await).await?;
        Ok(())
    }

    pub(crate) async fn journal(&self, call: &Call) -> Result<Reply, Fault> {
        match (&*self.target, call) {
            (Target::Stream(_), Call::Step { .. } | Call::Sleep { .. } | Call::Wait { .. }) => Err(Fault::StreamOperation { operation: "record queue steps, sleeps or waits" }),
            _ => {
                let parsed = parse_call(call)?;
                self.bounds.run(&self.database.0.pool, async |connection| journal_query(connection, parsed).await).await
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn complete<'executor>(executor: impl PgExecutor<'executor>, id: &str, delivery: &str) -> Result<(), Fault> {
    let (id, delivery) = parse_lease(id, delivery)?;
    sqlx::query("SELECT zirbana.complete($1, $2)").bind(id).bind(delivery).execute(executor).await?;
    Ok(())
}

pub async fn dead<'executor>(executor: impl PgExecutor<'executor>, name: &str, filter: impl Into<DeadFilter>) -> Result<Vec<DeadLetter>, Fault> {
    #[derive(FromRow)]
    struct Record {
        id: uuid::Uuid,
        attempt: NonZero<i32>,
        cause: DeadCause,
        enqueued: jiff_sqlx::Timestamp,
        finished: jiff_sqlx::Timestamp,
        headers: Json<BTreeMap<String, String>>,
        payload: Box<RawValue>,
        stream_group: Option<String>,
        stream_position: Option<i64>,
    }
    let DeadFilter { limit, cause, after } = filter.into();
    let after = after.map(|(at, id)| parse_job(&id).map(|id| (jiff_sqlx::Timestamp::from(at), id))).transpose()?;
    sqlx::query_as::<_, Record>("SELECT * FROM zirbana.dead_letters($1, $2, $3, $4, $5)")
        .bind(name)
        .bind(NonZero::<i32>::from(limit))
        .bind(cause)
        .bind(after.as_ref().map(|(at, _)| *at))
        .bind(after.map(|(_, id)| id))
        .fetch_all(executor)
        .await?
        .into_iter()
        .map(|Record { id, attempt, cause, enqueued, finished, headers: Json(headers), payload, stream_group, stream_position }| {
            Ok(DeadLetter {
                id: id.to_string(),
                attempt: counted(attempt)?,
                cause,
                enqueued: enqueued.to_jiff(),
                finished: finished.to_jiff(),
                headers,
                payload,
                stream: stream_group.zip(stream_position).map(|(group, position)| StreamOrigin { group, position }),
            })
        })
        .collect()
}

pub async fn replay<'executor>(executor: impl PgExecutor<'executor>, id: &str) -> Result<Replay, Fault> {
    Ok(sqlx::query_scalar("SELECT zirbana.replay($1)").bind(parse_job(id)?).fetch_one(executor).await?)
}

pub async fn emit<'executor>(executor: impl PgExecutor<'executor>, queue: &str, name: &str, payload: &impl serde::Serialize) -> Result<usize, Fault> {
    Ok(emit_raw(executor, queue, name, &serde_json::value::to_raw_value(payload)?).await?)
}

async fn emit_raw<'executor>(executor: impl PgExecutor<'executor>, queue: &str, name: &str, payload: &RawValue) -> Result<usize, sqlx::Error> {
    let woken = sqlx::query_scalar::<_, i32>("SELECT zirbana.emit($1, $2, $3::json)").bind(queue).bind(name).bind(payload.get()).fetch_one(executor).await?;
    usize::try_from(woken).map_err(|source| sqlx::Error::Decode(Box::new(source)))
}

#[derive(Clone, Copy)]
enum BoundCall<'call> {
    Step { id: uuid::Uuid, delivery: uuid::Uuid, name: &'call str, result: Option<&'call RawValue> },
    Sleep { id: uuid::Uuid, delivery: uuid::Uuid, duration: PositiveDuration },
    Wait { id: uuid::Uuid, delivery: uuid::Uuid, name: &'call str, timeout: PositiveDuration },
    Emit { queue: &'call str, name: &'call str, payload: &'call RawValue },
    Key { id: &'call str, name: &'call str },
}

fn parse_call(call: &Call) -> Result<BoundCall<'_>, Fault> {
    match call {
        Call::Step { id, delivery, name, result } => {
            let (id, delivery) = parse_lease(id, delivery)?;
            Ok(BoundCall::Step { id, delivery, name, result: result.as_deref() })
        }
        Call::Sleep { id, delivery, duration } => {
            let (id, delivery) = parse_lease(id, delivery)?;
            Ok(BoundCall::Sleep { id, delivery, duration: *duration })
        }
        Call::Wait { id, delivery, name, timeout } => {
            let (id, delivery) = parse_lease(id, delivery)?;
            Ok(BoundCall::Wait { id, delivery, name, timeout: *timeout })
        }
        Call::Emit { queue, name, payload } => Ok(BoundCall::Emit { queue, name, payload }),
        Call::Key { id, name } => Ok(BoundCall::Key { id, name }),
    }
}

pub async fn journal<'executor>(executor: impl PgExecutor<'executor>, call: &Call) -> Result<Reply, Fault> { Ok(journal_query(executor, parse_call(call)?).await?) }

async fn journal_query<'executor>(executor: impl PgExecutor<'executor>, call: BoundCall<'_>) -> Result<Reply, sqlx::Error> {
    match call {
        BoundCall::Step { id, delivery, name, result } => Ok(Reply::Step { result: step_raw(executor, id, delivery, name, result).await? }),
        BoundCall::Sleep { id, delivery, duration } => {
            let statement = sqlx::query_scalar::<_, bool>("SELECT zirbana.sleep($1, $2, $3)").bind(id).bind(delivery).bind(duration.get());
            Ok(Reply::Sleep(statement.fetch_one(executor).await?))
        }
        BoundCall::Wait { id, delivery, name, timeout } => {
            let statement = sqlx::query_scalar::<_, Option<Json<Waited>>>("SELECT zirbana.wait($1, $2, $3, $4)").bind(id).bind(delivery).bind(name).bind(timeout.get());
            Ok(Reply::Wait(statement.fetch_one(executor).await?.map(|Json(waited)| waited)))
        }
        BoundCall::Emit { queue, name, payload } => emit_raw(executor, queue, name, payload).await.map(Reply::Emit),
        BoundCall::Key { id, name } => Ok(Reply::Key(crate::leases::key(id, name).to_string())),
    }
}

async fn step_raw<'executor>(executor: impl PgExecutor<'executor>, id: uuid::Uuid, delivery: uuid::Uuid, name: &str, result: Option<&RawValue>) -> Result<Option<Box<RawValue>>, sqlx::Error> {
    let recorded =
        sqlx::query_scalar::<_, Option<Json<Box<RawValue>>>>("SELECT zirbana.step($1, $2, $3, $4)").bind(id).bind(delivery).bind(name).bind(result.map(Json)).fetch_one(executor).await?;
    Ok(recorded.map(|Json(value)| value))
}

pub(crate) async fn step<R: serde::Serialize + serde::de::DeserializeOwned, E>(
    connection: &mut PgConnection,
    lease: &Lease,
    name: &str,
    effect: impl AsyncFnOnce(&mut PgConnection) -> Result<R, E>,
) -> Result<R, StepFailure<E>> {
    let (id, delivery) = lease_ids(lease)?;
    match step_raw(&mut *connection, id, delivery, name, None).await.map_err(Fault::from)? {
        Some(recorded) => Ok(serde_path_to_error::deserialize(recorded.as_ref()).map_err(Fault::from)?),
        None => {
            let result = effect(connection).await.map_err(StepFailure::Effect)?;
            let recorded = serde_json::value::to_raw_value(&result).map_err(Fault::from)?;
            step_raw(connection, id, delivery, name, Some(&recorded)).await.map_err(Fault::from)?;
            Ok(result)
        }
    }
}

pub(crate) async fn fence_completion(connection: &mut PgConnection, lease: &Lease) -> Result<bool, Fault> {
    let (id, delivery) = lease_ids(lease)?;
    Ok(sqlx::query_scalar("SELECT zirbana.fence_completion($1, $2)").bind(id).bind(delivery).fetch_one(connection).await?)
}

fn parse_job(id: &str) -> Result<uuid::Uuid, Fault> { id.parse().map_err(|source| Fault::JobIdentity { id: id.to_owned(), source }) }

fn parse_lease(id: &str, delivery: &str) -> Result<(uuid::Uuid, uuid::Uuid), Fault> {
    id.parse().ok().zip(delivery.parse().ok()).ok_or_else(|| Fault::Unheld { id: id.to_owned(), delivery: delivery.to_owned() })
}

fn lease_ids(lease: &Lease) -> Result<(uuid::Uuid, uuid::Uuid), Fault> { parse_lease(&lease.id, &lease.delivery) }

#[derive(Debug, Clone)]
struct Bounds {
    begin: Arc<str>,
    deadline: Duration,
}

impl Default for Bounds {
    fn default() -> Self { Self::new(LEASE, REST) }
}

impl Bounds {
    fn from_config(config: &Config) -> Self { Self::new(config.lease.map_or(LEASE, PositiveDuration::get), config.poll_interval.map_or(REST, PositiveDuration::get)) }

    fn new(lease: Duration, poll: Duration) -> Self {
        let millis = |duration: Duration| duration.as_millis().clamp(1, i32::MAX.cast_unsigned().into());
        let lock = millis(poll.min(lease / 4));
        let statement = millis(lease / 2);
        Self { begin: format!("BEGIN; SET LOCAL lock_timeout = '{lock}ms'; SET LOCAL statement_timeout = '{statement}ms'").into(), deadline: lease }
    }

    async fn begin(&self, pool: &PgPool) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, Fault> {
        Ok(timeout(self.deadline, pool.begin_with(AssertSqlSafe(self.begin.as_ref()))).await.map_err(timed_out)??)
    }

    async fn run<T>(&self, pool: &PgPool, call: impl AsyncFnOnce(&mut PgConnection) -> Result<T, sqlx::Error>) -> Result<T, Fault> {
        let until = Instant::now() + self.deadline;
        let mut transaction = self.begin(pool).await?;
        let answered = tokio::time::timeout_at(until, call(&mut transaction)).await.map_err(timed_out)??;
        settle_transaction(transaction, until.saturating_duration_since(Instant::now())).await?;
        Ok(answered)
    }
}

async fn bounded<T>(pool: &PgPool, call: impl AsyncFnOnce(&mut PgConnection) -> Result<T, sqlx::Error>) -> Result<T, Fault> { Bounds::default().run(pool, call).await }

async fn begin(pool: &PgPool) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, Fault> { Bounds::default().begin(pool).await }

pub(crate) async fn commit(transaction: sqlx::Transaction<'_, sqlx::Postgres>) -> Result<(), Fault> { settle_transaction(transaction, LEASE).await }

async fn settle_transaction(transaction: sqlx::Transaction<'_, sqlx::Postgres>, deadline: Duration) -> Result<(), Fault> {
    let written = timeout(deadline, transaction.commit()).await.map_err(timed_out).and_then(core::convert::identity);
    match written {
        Ok(()) => Ok(()),
        Err(source)
            if matches!(Code::from(&source), Code::Unreachable | Code::Intervention | Code::System)
                || source.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref() == Some("40003") =>
            Err(Fault::CommitUnknown { source: Arc::new(source) }),
        Err(source) => Err(source.into()),
    }
}

pub(super) fn timed_out(elapsed: tokio::time::error::Elapsed) -> sqlx::Error { sqlx::Error::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, elapsed)) }

fn counted(attempt: NonZero<i32>) -> Result<NonZero<u32>, sqlx::Error> { NonZero::<u32>::try_from(attempt).map_err(|source| sqlx::Error::Decode(Box::new(source))) }
