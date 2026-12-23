use core::num::NonZero;

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::future::{BoxFuture, FutureExt, OptionFuture, join_all};
use futures::stream::{self, FuturesUnordered, StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sqlx::postgres::{PgAdvisoryLock, PgAdvisoryLockKey, PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, FromRow, PgConnection, PgExecutor, PgPool};
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;

use super::timed_out;
use crate::errors::Fault;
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

#[derive(Debug, Deserialize)]
struct Admitted {
    disposition: Disposition,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Mover {
    options: PgConnectOptions,
}

impl Mover {
    #[must_use]
    pub const fn new(options: PgConnectOptions) -> Self { Self { options } }

    pub async fn run(&self, homes: &[Self], shutdown: CancellationToken) -> Result<(), Fault> {
        let database = self.options.get_database();
        let source = self.pool(u32::try_from(homes.len()).unwrap_or(u32::MAX).max(1));
        let targets = homes.iter().map(|home| home.pool(1)).collect::<Vec<_>>();
        let partitions = self.pool(1);
        let builder = ExponentialBuilder::new().with_min_delay(REST).with_max_delay(LEASE).with_jitter().without_max_times();
        let mut backoff = builder.build();
        let result = loop {
            match self.serve(&source, &targets, &partitions, shutdown.child_token()).await {
                _ if shutdown.is_cancelled() => break Ok(()),
                Err(error) if error.transient() => {
                    tracing::warn!(database, %error, "PostgreSQL background work interrupted, retrying");
                    shutdown.run_until_cancelled(sleep(backoff.next().unwrap_or(LEASE))).await;
                }
                Err(error) => break Err(error),
                Ok(()) => {
                    backoff = builder.build();
                    shutdown.run_until_cancelled(sleep(REST)).await;
                }
            }
        };
        join_all(core::iter::once(&source).chain(&targets).chain(core::iter::once(&partitions)).map(PgPool::close)).await;
        result
    }

    fn pool(&self, connections: u32) -> PgPool { PgPoolOptions::new().max_connections(connections).acquire_timeout(LEASE).connect_lazy_with(self.options.clone()) }

    async fn serve(&self, source: &PgPool, targets: &[PgPool], partitions: &PgPool, shutdown: CancellationToken) -> Result<(), Fault> {
        let elect = timeout(LEASE, async {
            let mut connection = PgConnection::connect_with(&self.options).await?;
            let key = sqlx::query_scalar("SELECT hashtextextended('zirbana.mover', 0)").fetch_one(&mut connection).await?;
            PgAdvisoryLock::with_key(PgAdvisoryLockKey::BigInt(key)).try_acquire(connection).await
        });
        let Some(elected) = shutdown.run_until_cancelled(elect).await else { return Ok(()) };
        let mut leader = match elected.map_err(timed_out)?? {
            sqlx::Either::Left(leader) => leader,
            sqlx::Either::Right(connection) => {
                drop(shutdown.run_until_cancelled(timeout(LEASE, connection.close())).await);
                return Ok(());
            }
        };
        let failed = {
            let mut lanes = FuturesUnordered::<BoxFuture<'_, Result<(), Fault>>>::new();
            lanes.push(Box::pin(Self::advance(leader.as_mut(), shutdown.clone())));
            lanes.push(Box::pin(Self::trim(partitions, shutdown.clone())));
            lanes.extend(targets.iter().map(|target| Self::deliver(source, target, shutdown.clone()).boxed()));
            lanes
                .filter_map(|done| core::future::ready(done.err()))
                .inspect(|_| shutdown.cancel())
                .fold(None::<Fault>, |prior, error| core::future::ready(prior.filter(|failure| !failure.transient() || error.transient()).or(Some(error))))
                .await
        };
        match failed {
            Some(error) => Err(error),
            None => {
                timeout(LEASE, async {
                    let connection = leader.release_now().await?;
                    drop(connection.close().await);
                    Ok::<_, sqlx::Error>(())
                })
                .await
                .map_err(timed_out)??;
                Ok(())
            }
        }
    }

    async fn deliver(pool: &PgPool, home: &PgPool, shutdown: CancellationToken) -> Result<(), Fault> {
        let source = pool.connect_options();
        let receiver = home.connect_options();
        let database = source.get_database();
        let target = receiver.get_database();
        let mut upkeep = Instant::now();
        let builder = ExponentialBuilder::new().with_min_delay(REST).with_max_delay(LEASE).with_jitter().without_max_times();
        let mut backoff = builder.build();
        let mut degraded = None;
        while !shutdown.is_cancelled() {
            let delivery = async {
                let (regressed, entries) = transfer_state(pool, home).await?;
                if regressed {
                    reopen(pool, home).await?;
                    transfer(pool, home).await
                } else {
                    Ok(entries)
                }
            };
            match timeout(LEASE, delivery).await.map_err(|elapsed| Fault::from(timed_out(elapsed))).and_then(core::convert::identity) {
                Err(error) => {
                    let transient = error.transient();
                    (degraded != Some(transient)).then(|| {
                        if transient {
                            tracing::warn!(database, target, %error, "Outbox transfer interrupted");
                        } else {
                            tracing::error!(database, target, %error, "Outbox route cannot deliver");
                        }
                    });
                    degraded = Some(transient);
                    shutdown.run_until_cancelled(sleep(backoff.next().unwrap_or(LEASE))).await;
                }
                Ok(entries) => {
                    degraded.is_some().then(|| tracing::info!(database, target, "Outbox transfers resumed"));
                    degraded = None;
                    backoff = builder.build();
                    let conflicts = entries.iter().filter(|entry| **entry == Disposition::Conflict).count();
                    (conflicts > 0).then(|| tracing::error!(database, target, conflicts, "Outbox entries parked after conflicting receipts"));
                    if !shutdown.is_cancelled() && Instant::now() >= upkeep {
                        let budget = if entries.is_empty() { LEASE } else { REST };
                        retire_within(pool, home, budget, &shutdown).await.err().into_iter().for_each(|error| {
                            if error.transient() {
                                tracing::warn!(database, target, %error, "Outbox receipt retirement interrupted");
                            } else {
                                tracing::error!(database, target, %error, "Outbox receipt retirement failed");
                            }
                        });
                        upkeep = Instant::now() + LEASE;
                    }
                    OptionFuture::from(entries.is_empty().then(|| shutdown.run_until_cancelled(sleep(REST)))).await;
                }
            }
        }
        Ok(())
    }

    async fn advance(leader: &mut PgConnection, shutdown: CancellationToken) -> Result<(), Fault> {
        let mut upkeep = Instant::now();
        while !shutdown.is_cancelled() {
            let (_, streams) = timeout(
                LEASE,
                sqlx::query_as::<_, (bool, Vec<String>)>(
                    "SELECT zirbana.lift(), ARRAY(SELECT h.stream FROM zirbana.head h WHERE EXISTS (SELECT FROM zirbana.intake i WHERE i.stream = h.stream) ORDER BY h.stream)",
                )
                .fetch_one(&mut *leader),
            )
            .await
            .map_err(timed_out)??;
            if !shutdown.is_cancelled() && Instant::now() >= upkeep {
                timeout(LEASE, sweep(&mut *leader)).await.map_err(timed_out)??;
                upkeep = Instant::now() + LEASE;
            }
            let mut active = false;
            for name in streams {
                if shutdown.is_cancelled() {
                    break;
                }
                active |= timeout(LEASE, append(&mut *leader, &name)).await.map_err(timed_out)?? > 0;
            }
            OptionFuture::from((!active).then(|| shutdown.run_until_cancelled(sleep(REST)))).await;
        }
        Ok(())
    }

    async fn trim(pool: &PgPool, shutdown: CancellationToken) -> Result<(), Fault> {
        while !shutdown.is_cancelled() {
            match timeout(LEASE, trim(pool)).await.map_err(|elapsed| Fault::from(timed_out(elapsed))).and_then(core::convert::identity) {
                Ok(_) => {
                    shutdown.run_until_cancelled(sleep(LEASE)).await;
                }
                Err(error) if error.transient() => {
                    tracing::warn!(%error, "Stream partition maintenance interrupted, retrying");
                    shutdown.run_until_cancelled(sleep(REST)).await;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn transfer(source: &PgPool, home: &PgPool) -> Result<Vec<Disposition>, Fault> { transfer_state(source, home).await.map(|(_, entries)| entries) }

async fn transfer_state(source: &PgPool, home: &PgPool) -> Result<(bool, Vec<Disposition>), Fault> {
    let homed = sqlx::query_scalar::<_, Box<RawValue>>("SELECT zirbana.homed()").fetch_one(home).await?;
    let (taken, regressed, occupied) = sqlx::query_as::<_, (Box<RawValue>, bool, bool)>(
        "WITH batch AS MATERIALIZED (SELECT zirbana.take($1::json) AS taken)
         SELECT taken, coalesce((taken->>'regressed')::boolean, false), json_array_length(taken->'rows') > 0 FROM batch",
    )
    .bind(homed.get())
    .fetch_one(source)
    .await?;
    if occupied {
        let admitted = sqlx::query_scalar::<_, Box<RawValue>>("SELECT zirbana.admit($1::json)").bind(taken.get()).fetch_one(home).await?;
        let admitted_rows: Vec<Admitted> = serde_path_to_error::deserialize(admitted.as_ref())?;
        if !admitted_rows.is_empty() {
            sqlx::query("SELECT zirbana.ack($1::json)").bind(admitted.get()).execute(source).await?;
        }
        Ok((false, admitted_rows.into_iter().map(|row| row.disposition).collect()))
    } else {
        Ok((regressed, Vec::new()))
    }
}

async fn retire_source(source: &PgPool) -> Result<(uuid::Uuid, Box<RawValue>), sqlx::Error> {
    let origin = sqlx::query_scalar::<_, uuid::Uuid>("SELECT origin FROM zirbana.self").fetch_one(source).await?;
    let marks = sqlx::query_scalar::<_, Box<RawValue>>("SELECT zirbana.marks()").fetch_one(source).await?;
    Ok((origin, marks))
}

async fn retire_batch(origin: uuid::Uuid, marks: &RawValue, home: &PgPool) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar::<_, i32>("SELECT zirbana.retire($1, $2::json)").bind(origin).bind(marks.get()).fetch_one(home).await
}

async fn retire_within(source: &PgPool, home: &PgPool, budget: core::time::Duration, shutdown: &CancellationToken) -> Result<(), Fault> {
    let until = Instant::now() + budget;
    let (origin, marks) = timeout(LEASE, retire_source(source)).await.map_err(timed_out)??;
    while !shutdown.is_cancelled() && timeout(LEASE, retire_batch(origin, &marks, home)).await.map_err(timed_out)?? != 0 && Instant::now() < until {}
    Ok(())
}

pub async fn retire(source: &PgPool, home: &PgPool) -> Result<i64, Fault> {
    let (origin, marks) = retire_source(source).await?;
    stream::try_unfold((), async |()| {
        let gone = retire_batch(origin, &marks, home).await?;
        Ok::<_, Fault>((gone != 0).then_some((i64::from(gone), ())))
    })
    .try_fold(0, async |total, gone| Ok(total + gone))
    .await
}

pub async fn reopen(source: &PgPool, home: &PgPool) -> Result<i32, Fault> {
    let homed = sqlx::query_scalar::<_, Box<RawValue>>("SELECT zirbana.homed()").fetch_one(home).await?;
    Ok(sqlx::query_scalar::<_, i32>("SELECT zirbana.reopen($1::json)").bind(homed.get()).fetch_one(source).await?)
}

pub async fn sweep<'executor>(executor: impl PgExecutor<'executor>) -> Result<Swept, Fault> {
    let swept = sqlx::query_as::<_, Swept>("SELECT jobs, events, outbox, log FROM zirbana.sweep()");
    Ok(swept.fetch_one(executor).await?)
}

pub async fn lift(pool: &PgPool) -> Result<bool, Fault> { Ok(sqlx::query_scalar::<_, bool>("SELECT zirbana.lift()").fetch_one(pool).await?) }

pub async fn append<'executor>(executor: impl PgExecutor<'executor>, stream: &str) -> Result<i32, Fault> {
    let appended = sqlx::query_scalar::<_, i32>("SELECT zirbana.append($1)").bind(stream);
    Ok(appended.fetch_one(executor).await?)
}

pub async fn trim(pool: &PgPool) -> Result<i64, Fault> {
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

#[derive(Debug, FromRow)]
pub struct ParkedOutbox {
    pub id: uuid::Uuid,
    pub queue: String,
    pub event: Option<String>,
    pub key: Option<String>,
    pub sent_at: jiff_sqlx::Timestamp,
    pub parked_at: jiff_sqlx::Timestamp,
    pub payload: Box<RawValue>,
}

pub async fn parked(pool: &PgPool, queue: &str, limit: NonZero<u16>) -> Result<Vec<ParkedOutbox>, Fault> {
    Ok(sqlx::query_as(
        "SELECT id, queue, event, key, sent_at, parked_at, message AS payload FROM zirbana.outbox
         WHERE queue = $1 AND parked_at IS NOT NULL ORDER BY parked_at, id LIMIT $2",
    )
    .bind(queue)
    .bind(NonZero::<i32>::from(limit))
    .fetch_all(pool)
    .await?)
}

pub async fn resolve_parked(pool: &PgPool, queue: &str, id: uuid::Uuid, requeue: bool) -> Result<bool, Fault> {
    let query = if requeue {
        "UPDATE zirbana.outbox SET parked_at = NULL, accepted = NULL WHERE queue = $1 AND id = $2 AND parked_at IS NOT NULL"
    } else {
        "DELETE FROM zirbana.outbox WHERE queue = $1 AND id = $2 AND parked_at IS NOT NULL"
    };
    Ok(sqlx::query(sqlx::AssertSqlSafe(query)).bind(queue).bind(id).execute(pool).await?.rows_affected() != 0)
}
