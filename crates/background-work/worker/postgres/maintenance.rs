use futures::future::{OptionFuture, join_all};
use futures::stream::{self, TryStreamExt};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::types::Json;
use sqlx::{Connection, FromRow, PgConnection, PgPool};
use tokio::sync::Notify;
use tokio::time::{Instant, sleep, timeout};

use crate::WorkerError;
use crate::decisions::{LEASE, REST};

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
    pool: PgPool,
}

impl Mover {
    #[must_use]
    pub fn new(options: PgConnectOptions) -> Self {
        let options = options.options([("lock_timeout", REST.as_millis()), ("statement_timeout", LEASE.as_millis())]);
        Self { pool: PgPoolOptions::new().max_connections(1).acquire_timeout(LEASE).connect_lazy_with(options) }
    }

    pub async fn run(&self, homes: &[Self]) -> Result<(), WorkerError> {
        let options = self.pool.connect_options();
        let database = options.get_database();
        loop {
            match self.serve(&options, homes).await {
                Err(error) if error.transient() => tracing::warn!(database, %error, "PostgreSQL background work interrupted, retrying"),
                Err(error) => return Err(error),
                Ok(()) => {}
            }
            sleep(REST).await;
        }
    }

    async fn serve(&self, options: &PgConnectOptions, homes: &[Self]) -> Result<(), WorkerError> {
        let mut leader = timeout(LEASE, PgConnection::connect_with(options)).await.map_err(|_| sqlx::Error::PoolTimedOut)??;
        let claimed = sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock(hashtextextended('zirbana.mover', 0))").fetch_one(&mut leader).await?;
        if !claimed {
            return Ok(());
        }
        let pending = Notify::new();
        let links = join_all(homes.iter().map(|target| self.deliver(target, &pending)));
        let local = async {
            let mut upkeep = Instant::now();
            loop {
                let due = Instant::now() >= upkeep;
                let pass = self.advance(&mut leader, &pending, due);
                let active = timeout(LEASE, pass).await.map_err(|_| sqlx::Error::PoolTimedOut)??;
                if due {
                    upkeep = Instant::now() + LEASE;
                }
                if !active {
                    sleep(REST).await;
                }
            }
        };
        tokio::select! {
            result = local => result,
            _ = links, if !homes.is_empty() => Ok(()),
        }
    }

    async fn deliver(&self, home: &Self, pending: &Notify) {
        let source = self.pool.connect_options();
        let receiver = home.pool.connect_options();
        let database = source.get_database();
        let target = receiver.get_database();
        let mut upkeep = Instant::now();
        let mut failed = false;
        loop {
            let due = Instant::now() >= upkeep;
            let delivery = async {
                if due {
                    reopen(&self.pool, &home.pool).await?;
                    retire(&self.pool, &home.pool).await?;
                }
                transfer(&self.pool, &home.pool).await
            };
            match timeout(LEASE, delivery).await.unwrap_or_else(|_| Err(sqlx::Error::PoolTimedOut.into())) {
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
                    if entries.is_empty() {
                        tokio::select! {
                            () = pending.notified() => {},
                            () = tokio::time::sleep_until(upkeep) => {},
                        }
                    }
                }
            }
        }
    }

    async fn advance(&self, leader: &mut PgConnection, pending: &Notify, due: bool) -> Result<bool, WorkerError> {
        const PENDING: &str = "SELECT zirbana.lift(),
            ARRAY(SELECT h.stream FROM zirbana.head h WHERE EXISTS (SELECT FROM zirbana.intake i WHERE i.stream = h.stream)),
            EXISTS (SELECT FROM zirbana.outbox WHERE acked_at IS NULL AND parked_at IS NULL)";
        let (_, streams, sending) = sqlx::query_as::<_, (bool, Vec<String>, bool)>(PENDING).fetch_one(leader).await?;
        let mut active = false;
        for name in streams {
            active |= append(&self.pool, &name).await? > 0;
        }
        if sending {
            pending.notify_waiters();
        }
        if due {
            sweep(&self.pool).await?;
            trim(&self.pool).await?;
        }
        Ok(active)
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
