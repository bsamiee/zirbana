use futures::future::{OptionFuture, join_all, try_join};
use futures::stream::{self, TryStreamExt};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::types::Json;
use sqlx::{Connection, FromRow, PgConnection, PgPool};
use tokio::time::{Instant, sleep, timeout};

use super::timed_out;
use crate::error::WorkerError;
use crate::leases::{LEASE, REST};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Disposition {
    Job,
    Merged,
    Event,
    Duplicate,
    Conflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, FromRow)]
pub struct Swept {
    pub jobs: i32,
    pub events: i32,
    pub outbox: i32,
    pub log: i32,
}

#[derive(Debug, Serialize, Deserialize)]
struct Admitted {
    id: String,
    accepted: i64,
    disposition: Disposition,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Mover {
    options: PgConnectOptions,
}

impl Mover {
    #[must_use]
    pub fn new(options: PgConnectOptions) -> Self { Self { options: options.options([("lock_timeout", REST.as_millis()), ("statement_timeout", LEASE.as_millis())]) } }

    pub async fn run(&self, homes: &[Self]) -> Result<(), WorkerError> {
        let pool = self.pool();
        let homes = homes.iter().map(Self::pool).collect::<Vec<_>>();
        let database = self.options.get_database();
        loop {
            match self.serve(&pool, &homes).await {
                Err(error) if error.transient() => tracing::warn!(database, %error, "PostgreSQL background work interrupted, retrying"),
                Err(error) => return Err(error),
                Ok(()) => {}
            }
            sleep(REST).await;
        }
    }

    fn pool(&self) -> PgPool { PgPoolOptions::new().max_connections(1).acquire_timeout(LEASE).connect_lazy_with(self.options.clone()) }

    async fn serve(&self, pool: &PgPool, homes: &[PgPool]) -> Result<(), WorkerError> {
        let (mut leader, claimed) = timeout(LEASE, async {
            let mut leader = PgConnection::connect_with(&self.options).await?;
            let claimed = sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock(hashtextextended('zirbana.mover', 0))").fetch_one(&mut leader).await?;
            Ok::<_, sqlx::Error>((leader, claimed))
        }).await.map_err(timed_out)??;
        if !claimed {
            return Ok(());
        }
        let links = async { Ok(join_all(homes.iter().map(|target| Self::deliver(pool, target))).await) };
        let mut local = async || -> Result<(), WorkerError> {
            let mut upkeep = Instant::now();
            loop {
                let due = Instant::now() >= upkeep;
                let active = timeout(LEASE, Self::advance(pool, &mut leader, due)).await.map_err(timed_out)??;
                if due {
                    upkeep = Instant::now() + LEASE;
                }
                if !active {
                    sleep(REST).await;
                }
            }
        };
        try_join(local(), links).await.map(drop)
    }

    async fn deliver(pool: &PgPool, home: &PgPool) {
        let source = pool.connect_options();
        let receiver = home.connect_options();
        let database = source.get_database();
        let target = receiver.get_database();
        let mut upkeep = Instant::now();
        let mut failed = false;
        loop {
            let due = Instant::now() >= upkeep;
            let delivery = async {
                if due {
                    reopen(pool, home).await?;
                    retire(pool, home).await?;
                }
                transfer(pool, home).await
            };
            match timeout(LEASE, delivery).await.map_err(|elapsed| WorkerError::from(timed_out(elapsed))).and_then(core::convert::identity) {
                Err(error) => {
                    if !failed {
                        tracing::error!(database, target, %error, "Outbox transfer interrupted");
                    }
                    failed = true;
                    sleep(REST).await;
                }
                Ok(entries) => {
                    if failed {
                        tracing::info!(database, target, "Outbox transfers resumed");
                    }
                    failed = false;
                    if due {
                        upkeep = Instant::now() + LEASE;
                    }
                    let conflicts = entries.iter().filter(|entry| **entry == Disposition::Conflict).count();
                    if conflicts > 0 {
                        tracing::error!(database, target, conflicts, "Outbox entries parked after conflicting receipts");
                    }
                    OptionFuture::from(entries.is_empty().then(|| sleep(REST))).await;
                }
            }
        }
    }

    async fn advance(pool: &PgPool, leader: &mut PgConnection, due: bool) -> Result<bool, WorkerError> {
        const PENDING: &str = "SELECT zirbana.lift(),
            ARRAY(SELECT h.stream FROM zirbana.head h WHERE EXISTS (SELECT FROM zirbana.intake i WHERE i.stream = h.stream) ORDER BY h.stream)";
        let (_, streams) = sqlx::query_as::<_, (bool, Vec<String>)>(PENDING).fetch_one(leader).await?;
        let appended = join_all(streams.iter().map(|name| append(pool, name))).await;
        let upkeep = OptionFuture::from(due.then(async || {
            let swept = sweep(pool).await;
            let trimmed = trim(pool).await;
            swept.and(trimmed).map(drop)
        })).await.transpose();
        appended.into_iter().collect::<Result<Vec<_>, _>>().and_then(|counts| upkeep.map(|_| counts.into_iter().any(|count| count > 0)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
