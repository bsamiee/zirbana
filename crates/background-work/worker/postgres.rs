use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, HashMap};
use std::sync::{self, Arc, LazyLock, PoisonError, Weak};

use jiff::Timestamp;
use serde_json::value::RawValue;
use sqlx::postgres::PgPoolOptions;
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, FromRow, PgConnection, PgExecutor, PgPool};
use tokio::runtime::Id;
use tokio::time::{Instant, timeout, timeout_at};

use self::reader::Group;
use crate::error::{Code, WorkerError};
use crate::leases::{Answered, LEASE, RENEW_AFTER, REST, Request, Settlement, Status};
use crate::protocol::{Attempts, Call, Envelope, InitialPosition, Lease, Replay, Reply, Waited};
use crate::worker::runtime;

pub mod maintenance;
mod reader;
pub mod schema;
pub mod sender;

pub const POSTGRES_POOL_CONNECTIONS: u32 = 4;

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
                Some([b'5', b'7', ..]) => Self::Intervention,
                Some([b'5', b'8', ..]) => Self::System,
                Some(_) | None => Self::Refused,
            },
            sqlx::Error::Io(_) | sqlx::Error::Tls(_) | sqlx::Error::Protocol(_) | sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed | sqlx::Error::WorkerCrashed | sqlx::Error::BeginFailed =>
                Self::Unreachable,
            _ => Self::Refused,
        }
    }
}

impl From<sqlx::Error> for WorkerError {
    fn from(source: sqlx::Error) -> Self { Self::Store { code: Code::from(&source), source: Arc::new(source) } }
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

impl TryFrom<Leased> for Envelope {
    type Error = sqlx::Error;

    fn try_from(value: Leased) -> Result<Self, Self::Error> {
        let Leased { id, delivery, attempt, enqueued_at, headers: Json(headers), message } = value;
        Ok(Self { lease: Lease { id, delivery, attempt: counted(attempt)? }, enqueued: enqueued_at.to_jiff(), headers, payload: message })
    }
}

#[derive(Debug)]
enum Target {
    Queue { name: String, version: Option<String> },
    Stream(Group),
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
struct Database {
    pool: PgPool,
    gathering: sender::Admission,
}

impl Database {
    fn opened(url: &str) -> Result<Arc<Self>, WorkerError> {
        static OPENED: LazyLock<sync::Mutex<HashMap<(Id, String), Weak<Database>>>> = LazyLock::new(|| sync::Mutex::new(HashMap::new()));
        let runtime = runtime()?;
        let mut opened = OPENED.lock().unwrap_or_else(PoisonError::into_inner);
        opened.retain(|_, held| held.strong_count() > 0);
        let key = (runtime.id(), url.to_owned());
        let existing = opened.get(&key).and_then(Weak::upgrade);
        match existing {
            Some(held) => Ok(held),
            None => {
                let options = PgPoolOptions::new().max_connections(POSTGRES_POOL_CONNECTIONS);
                let entered = runtime.enter();
                let pool = options.connect_lazy_with(url.parse()?);
                drop(entered);
                let database = Arc::new(Self { pool, gathering: sender::Admission::new(runtime) });
                opened.insert(key, Arc::downgrade(&database));
                Ok(database)
            }
        }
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
        let target = Target::Stream(Group::new(name, group, from));
        Ok(Self { database: Database::opened(url)?, target: Arc::new(target), attempts })
    }

    // --- [CALLS]

    pub(crate) async fn run(&self, request: Request) -> Result<Answered, WorkerError> {
        let renewing = matches!(request, Request::Renew { .. });
        let deadline = match &request {
            Request::Lease { deadline, .. } | Request::Settle { deadline, .. } | Request::Fire { deadline, .. } => *deadline,
            Request::Renew { deadline, .. } => Some(*deadline),
            Request::Release => None,
        };
        let exchange = async {
            match request {
                Request::Lease { count, .. } => {
                    let envelopes = self.lease(count).await?;
                    let again = envelopes.is_empty().then(|| Instant::now() + REST);
                    Ok(Answered::Leased { envelopes, again })
                }
                Request::Renew { at, leases, .. } => Ok(Answered::Renewed { at, statuses: self.renew(leases).await? }),
                Request::Settle { settlements, .. } => self.settle(settlements).await.map(Answered::Settled),
                Request::Fire { slot, .. } => self.fire(slot).await.map(|()| Answered::Fired { slot }),
                Request::Release => self.release().await.map(|()| Answered::Released),
            }
        };
        match deadline {
            Some(until) => match timeout_at(until, exchange).await {
                Ok(result) => result,
                Err(elapsed) if renewing => Err(timed_out(elapsed).into()),
                Err(_) => Ok(Answered::RenewalDue),
            },
            None => exchange.await,
        }
    }

    async fn lease(&self, count: NonZero<u16>) -> Result<Vec<Envelope>, WorkerError> {
        let pool = &self.database.pool;
        let attempts = self.attempts.get().cast_signed();
        match &*self.target {
            Target::Queue { name, version } => {
                let statement = "SELECT id, delivery, attempt, enqueued_at, headers, message FROM zirbana.lease($1, $2, $3, $4, $5)";
                let leasing = sqlx::query_as::<_, Leased>(statement).bind(name).bind(attempts).bind(NonZero::<i32>::from(count)).bind(LEASE).bind(version.as_deref());
                let leased = bounded(pool, async |connection| leasing.fetch_all(connection).await).await?;
                Ok(leased.into_iter().map(Envelope::try_from).collect::<Result<_, _>>()?)
            }
            Target::Stream(group) => group.lease(pool, self.attempts.get()).await,
        }
    }

    async fn renew(&self, leases: Vec<Lease>) -> Result<Vec<(Lease, Status)>, WorkerError> {
        let pool = &self.database.pool;
        match &*self.target {
            Target::Queue { name: _, version: _ } => {
                let (ids, deliveries) = leases.iter().map(|lease| (lease.id.as_str(), lease.delivery.as_str())).collect::<(Vec<_>, Vec<_>)>();
                let renewing = sqlx::query_scalar::<_, Status>("SELECT zirbana.renew($1::uuid[], $2::uuid[], $3)::text").bind(ids).bind(deliveries).bind(LEASE);
                let statuses = bounded(pool, async |connection| renewing.fetch_all(connection).await).await?;
                Ok(iter::zip(leases, statuses).collect())
            }
            Target::Stream(group) => group.renew(pool, leases).await,
        }
    }

    async fn settle(&self, settlements: Vec<Settlement>) -> Result<Vec<(Settlement, Status)>, WorkerError> {
        let pool = &self.database.pool;
        match &*self.target {
            Target::Queue { name: _, version: _ } => {
                let (ids, deliveries, nexts, delays) = settlements
                    .iter()
                    .map(|settlement| {
                        let (next, delay) = settlement.next.parameters();
                        (settlement.lease.id.as_str(), settlement.lease.delivery.as_str(), next, delay)
                    })
                    .collect::<(Vec<_>, Vec<_>, Vec<_>, Vec<_>)>();
                let settling = sqlx::query_scalar::<_, Status>("SELECT zirbana.settle($1::uuid[], $2::uuid[], $3::text[], $4::interval[])::text").bind(ids).bind(deliveries).bind(nexts).bind(delays);
                let statuses = bounded(pool, async |connection| settling.fetch_all(connection).await).await?;
                Ok(iter::zip(settlements, statuses).collect())
            }
            Target::Stream(group) => group.settle(pool, settlements).await,
        }
    }

    async fn release(&self) -> Result<(), WorkerError> {
        match &*self.target {
            Target::Queue { name: _, version: _ } => Ok(()),
            Target::Stream(group) => group.release(&self.database.pool).await,
        }
    }

    async fn fire(&self, slot: Timestamp) -> Result<(), WorkerError> {
        let name = match &*self.target {
            Target::Queue { name, version: _ } => name,
            Target::Stream(group) => &group.name,
        };
        let fired = sqlx::query("SELECT zirbana.schedule($1, $2)").bind(name).bind(jiff_sqlx::Timestamp::from(slot));
        bounded(&self.database.pool, async |connection| fired.execute(connection).await).await?;
        Ok(())
    }

    pub(crate) async fn journal(&self, call: Call) -> Result<Reply, WorkerError> { bounded(&self.database.pool, async |connection| journal(connection, &call).await).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn complete<'executor>(executor: impl PgExecutor<'executor>, id: &str, delivery: &str) -> Result<(), WorkerError> {
    sqlx::query("SELECT zirbana.complete($1::uuid, $2::uuid)").bind(id).bind(delivery).execute(executor).await?;
    Ok(())
}

pub async fn dead<'executor>(executor: impl PgExecutor<'executor>, name: &str, limit: NonZero<u16>) -> Result<Vec<Envelope>, WorkerError> {
    let reading = sqlx::query_as::<_, Leased>("SELECT id, delivery, attempt, enqueued_at, headers, message FROM zirbana.dead($1, $2)")
        .bind(name)
        .bind(NonZero::<i32>::from(limit));
    let rows = reading.fetch_all(executor).await?;
    Ok(rows.into_iter().map(Envelope::try_from).collect::<Result<_, _>>()?)
}

pub async fn replay<'executor>(executor: impl PgExecutor<'executor>, id: &str) -> Result<Replay, WorkerError> {
    Ok(sqlx::query_scalar("SELECT zirbana.replay($1::uuid)").bind(id).fetch_one(executor).await?)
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
        Call::Key { id, name } => Ok(Reply::Key(crate::leases::key(id, name))),
    }
}

async fn bounded<T, E>(pool: &PgPool, call: impl AsyncFnOnce(&mut PgConnection) -> Result<T, E>) -> Result<T, E>
where E: From<sqlx::Error> {
    static BEGIN: LazyLock<String> = LazyLock::new(|| format!("BEGIN; SET LOCAL lock_timeout = '{}ms'; SET LOCAL statement_timeout = '{}ms'", REST.as_millis(), RENEW_AFTER.as_millis()));
    timeout(RENEW_AFTER, async {
        let mut transaction = pool.begin_with(AssertSqlSafe(BEGIN.as_str())).await?;
        let answered = call(&mut transaction).await?;
        transaction.commit().await?;
        Ok(answered)
    })
    .await
    .map_err(timed_out)?
}

pub(super) fn timed_out(elapsed: tokio::time::error::Elapsed) -> sqlx::Error {
    sqlx::Error::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, elapsed))
}

fn counted(attempt: NonZero<i32>) -> Result<NonZero<u32>, sqlx::Error> { NonZero::<u32>::try_from(attempt).map_err(|source| sqlx::Error::Decode(Box::new(source))) }
