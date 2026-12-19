use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, HashMap};
use std::sync::{self, Arc, LazyLock, PoisonError, Weak};

use jiff::Timestamp;
use serde_json::value::RawValue;
use sqlx::postgres::PgPoolOptions;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection, PgExecutor, PgPool};
use tokio::runtime::Id;

use self::reader::Group;
use crate::WorkerError;
use crate::decisions::{Cause, LEASE, Next, Settlement, Status};
use crate::messages::{Attempts, Call, Envelope, InitialPosition, Lease, Reply, Waited};
use crate::task::runtime;

pub(super) mod maintenance;
mod reader;
pub(super) mod schema;
pub(super) mod sender;

pub const POSTGRES_POOL_CONNECTIONS: u32 = 4;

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
            Target::Stream(group) => group.lease(pool, self.attempts.get()).await,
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
            Target::Stream(group) => group.renew(pool, leases).await,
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
            Target::Stream(group) => group.settle(pool, settlements).await,
        }
    }

    pub(crate) async fn release(&self) -> Result<(), WorkerError> {
        match &*self.target {
            Target::Queue { name: _, version: _ } => Ok(()),
            Target::Stream(group) => group.release(&self.database.pool).await,
        }
    }

    pub(crate) async fn fire(&self, slot: Timestamp) -> Result<(), WorkerError> {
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

async fn bounded<T, E>(pool: &PgPool, call: impl AsyncFnOnce(&mut PgConnection) -> Result<T, E>) -> Result<T, E>
where E: From<sqlx::Error> {
    let mut transaction = pool.begin_with("BEGIN; SET LOCAL lock_timeout = '1s'; SET LOCAL statement_timeout = '5s'").await?;
    let answered = call(&mut transaction).await?;
    transaction.commit().await?;
    Ok(answered)
}

fn counted(attempt: NonZero<i32>) -> Result<NonZero<u32>, sqlx::Error> { NonZero::<u32>::try_from(attempt).map_err(|source| sqlx::Error::Decode(Box::new(source))) }
