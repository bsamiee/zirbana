use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io::ErrorKind;

use backon::{BackoffBuilder, ExponentialBackoff, ExponentialBuilder};
use futures::future::{BoxFuture, FutureExt, OptionFuture, join_all};
use futures::stream::{self, FuturesUnordered, StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sqlx::postgres::{PgConnectOptions, PgListener, PgPoolOptions};
use sqlx::types::Json;
use sqlx::{FromRow, PgExecutor, PgPool};
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout, timeout_at};
use tokio_util::sync::CancellationToken;

use super::schema::Schema;
use super::{Postgres, timed_out};
use crate::errors::JobsError;
use crate::worker::state_machine::{DEFAULT_LEASE, POLL_INTERVAL};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct OutboxRelay {
    options: PgConnectOptions,
    schema: Schema,
}

struct Destination {
    postgres: Postgres,
    queues: watch::Sender<BTreeSet<String>>,
}

#[derive(Serialize, Deserialize)]
struct LocalQueues {
    queues: BTreeSet<String>,
    position: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RelayOutcome {
    Job,
    Merged,
    Signal,
    Duplicate,
    Conflict,
}

#[derive(Debug, FromRow)]
pub struct ConflictingMessage {
    pub id: uuid::Uuid,
    pub queue: String,
    pub signal: Option<String>,
    pub key: Option<String>,
    pub sent_at: jiff_sqlx::Timestamp,
    pub conflicted_at: jiff_sqlx::Timestamp,
    pub payload: Box<RawValue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictResolution {
    Requeue,
    Discard,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RELAY]

impl OutboxRelay {
    #[must_use]
    pub const fn new(options: PgConnectOptions, schema: Schema) -> Self { Self { options, schema } }

    pub async fn run(&self, targets: &[Self], shutdown: CancellationToken) -> Result<(), JobsError> {
        let database = self.options.get_database();
        let source = self.connect(u32::try_from(targets.len()).unwrap_or(u32::MAX).max(1));
        let destinations = targets.iter().map(|target| Destination { postgres: target.connect(1), queues: watch::Sender::default() }).collect::<Vec<_>>();
        let partitions = self.connect(1);
        let mut delays = backoff();
        let result = loop {
            let leader = self.connect(1);
            let served = self.serve(&source, &destinations, &partitions, leader.pool(), shutdown.child_token()).await;
            drop(timeout(DEFAULT_LEASE, leader.pool().close()).await);
            match served {
                _ if shutdown.is_cancelled() => break Ok(()),
                Err(error) if error.is_transient() => {
                    tracing::warn!(database, %error, "Outbox relay interrupted, retrying");
                    shutdown.run_until_cancelled(sleep(delays.next().unwrap_or(DEFAULT_LEASE))).await;
                }
                Err(error) => break Err(error),
                Ok(()) => {
                    delays = backoff();
                    shutdown.run_until_cancelled(sleep(POLL_INTERVAL)).await;
                }
            }
        };
        join_all([&source, &partitions].into_iter().chain(destinations.iter().map(|target| &target.postgres)).map(|postgres| postgres.pool().close())).await;
        result
    }

    fn connect(&self, connections: u32) -> Postgres {
        Postgres::new(PgPoolOptions::new().max_connections(connections).acquire_timeout(DEFAULT_LEASE).connect_lazy_with(self.options.clone()), self.schema.clone())
    }

    async fn serve(&self, source: &Postgres, destinations: &[Destination], partitions: &Postgres, leader: &PgPool, shutdown: CancellationToken) -> Result<(), JobsError> {
        let elect = timeout(DEFAULT_LEASE, async {
            let mut listener = PgListener::connect_with(leader).await?;
            listener.eager_reconnect(false);
            let elect = sqlx::query_as::<_, (bool, String)>(self.schema.sql("SELECT pg_try_advisory_lock(hashtextextended('jobs.relay', 0)), jobs.channel(NULL)"));
            let (elected, channel) = elect.fetch_one(&mut listener).await?;
            listener.listen(&channel).await?;
            Ok::<_, sqlx::Error>(elected.then_some(listener))
        });
        let Some(elected) = shutdown.run_until_cancelled(elect).await else { return Ok(()) };
        let Some(mut listener) = elected.map_err(timed_out)?? else { return Ok(()) };
        let mut tasks = FuturesUnordered::<BoxFuture<'_, Result<(), JobsError>>>::new();
        tasks.push(Box::pin(self.advance(&mut listener, destinations, shutdown.clone())));
        tasks.push(Box::pin(Self::drop_partitions(partitions, shutdown.clone())));
        tasks.extend(destinations.iter().map(|target| Self::deliver(source, target, shutdown.clone()).boxed()));
        let failed = tasks
            .filter_map(|done| core::future::ready(done.err()))
            .inspect(|_| shutdown.cancel())
            .fold(None::<JobsError>, |prior, error| core::future::ready(prior.filter(|failure| !failure.is_transient() || error.is_transient()).or(Some(error))))
            .await;
        failed.map_or(Ok(()), Err)
    }

    async fn deliver(source: &Postgres, Destination { postgres: target, queues }: &Destination, shutdown: CancellationToken) -> Result<(), JobsError> {
        let (source_options, target_options) = (source.pool().connect_options(), target.pool().connect_options());
        let (database, destination) = (source_options.get_database(), target_options.get_database());
        let mut sends = queues.subscribe();
        let mut upkeep = Instant::now();
        let mut delays = backoff();
        let mut degraded = None;
        while !shutdown.is_cancelled() {
            let delivery = async {
                let local = target.local_queues().await?;
                queues.send_if_modified(|known| {
                    known.clone_from(&local.queues);
                    false
                });
                let (regressed, outcomes) = source.relay(target, &local).await?;
                if regressed {
                    source.requeue_after_restore(target).await?;
                    source.relay_batch(target).await
                } else {
                    Ok(outcomes)
                }
            };
            match timeout(DEFAULT_LEASE, delivery).await.map_err(|elapsed| JobsError::from(timed_out(elapsed))).and_then(core::convert::identity) {
                Err(error) => {
                    let transient = error.is_transient();
                    (degraded != Some(transient)).then(|| {
                        if transient {
                            tracing::warn!(database, destination, %error, "Outbox delivery interrupted");
                        } else {
                            tracing::error!(database, destination, %error, "Outbox cannot be delivered");
                        }
                    });
                    degraded = Some(transient);
                    shutdown.run_until_cancelled(sleep(delays.next().unwrap_or(DEFAULT_LEASE))).await;
                }
                Ok(outcomes) => {
                    degraded.is_some().then(|| tracing::info!(database, destination, "Outbox delivery resumed"));
                    degraded = None;
                    delays = backoff();
                    let conflicts = outcomes.iter().filter(|outcome| **outcome == RelayOutcome::Conflict).count();
                    (conflicts > 0).then(|| tracing::error!(database, destination, conflicts, "Outbox messages conflict with earlier receipts"));
                    if !shutdown.is_cancelled() && Instant::now() >= upkeep {
                        let budget = if outcomes.is_empty() { DEFAULT_LEASE } else { POLL_INTERVAL };
                        source.delete_receipts_within(target, budget, &shutdown).await.err().into_iter().for_each(|error| {
                            if error.is_transient() {
                                tracing::warn!(database, destination, %error, "Outbox receipt deletion interrupted");
                            } else {
                                tracing::error!(database, destination, %error, "Outbox receipt deletion failed");
                            }
                        });
                        upkeep = Instant::now() + DEFAULT_LEASE;
                    }
                    OptionFuture::from(outcomes.is_empty().then(|| shutdown.run_until_cancelled(timeout_at(upkeep, sends.changed())))).await;
                }
            }
        }
        Ok(())
    }

    async fn advance(&self, listener: &mut PgListener, destinations: &[Destination], shutdown: CancellationToken) -> Result<(), JobsError> {
        let mut upkeep = Instant::now();
        while !shutdown.is_cancelled() {
            let (_, waiting, streams) = timeout(
                DEFAULT_LEASE,
                sqlx::query_as::<_, (bool, bool, Vec<String>)>(self.schema.sql(
                    "SELECT jobs.advance_visibility_floor(), EXISTS (SELECT FROM jobs.job WHERE state = 'waiting'),
                            ARRAY(SELECT s.name FROM jobs.stream s WHERE EXISTS (SELECT FROM jobs.stream_buffer b WHERE b.stream = s.name) ORDER BY s.name)",
                ))
                .fetch_one(&mut *listener),
            )
            .await
            .map_err(timed_out)??;
            if !shutdown.is_cancelled() && Instant::now() >= upkeep {
                timeout(DEFAULT_LEASE, self.schema.delete_expired(&mut *listener)).await.map_err(timed_out)??;
                upkeep = Instant::now() + DEFAULT_LEASE;
            }
            let mut active = false;
            for name in streams {
                if shutdown.is_cancelled() {
                    break;
                }
                active |= timeout(DEFAULT_LEASE, self.schema.append_records(&mut *listener, &name)).await.map_err(timed_out)?? > 0;
            }
            let until = match (active, waiting) {
                (true, _) => Instant::now(),
                (false, true) => Instant::now() + POLL_INTERVAL,
                (false, false) => upkeep,
            };
            while let Some(Ok(received)) = shutdown.run_until_cancelled(timeout_at(until, listener.try_recv())).await {
                let sent = received?.ok_or_else(|| sqlx::Error::Io(ErrorKind::ConnectionAborted.into()))?;
                let queue = match sent.payload() {
                    "" => break,
                    queue => queue,
                };
                let hosted = |target: &&Destination| target.queues.borrow().contains(queue);
                let known = destinations.iter().any(|target| hosted(&target));
                destinations.iter().filter(|target| !known || hosted(target)).for_each(|target| target.queues.send_modify(|_| {}));
            }
        }
        Ok(())
    }

    async fn drop_partitions(partitions: &Postgres, shutdown: CancellationToken) -> Result<(), JobsError> {
        while !shutdown.is_cancelled() {
            match timeout(DEFAULT_LEASE, partitions.drop_expired_partitions()).await.map_err(|elapsed| JobsError::from(timed_out(elapsed))).and_then(core::convert::identity) {
                Ok(_) => {
                    shutdown.run_until_cancelled(sleep(DEFAULT_LEASE)).await;
                }
                Err(error) if error.is_transient() => {
                    tracing::warn!(%error, "Stream partition maintenance interrupted, retrying");
                    shutdown.run_until_cancelled(sleep(POLL_INTERVAL)).await;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

fn backoff() -> ExponentialBackoff { ExponentialBuilder::new().with_min_delay(POLL_INTERVAL).with_max_delay(DEFAULT_LEASE).with_jitter().without_max_times().build() }

// --- [BATCHES]

impl Postgres {
    pub async fn relay_batch(&self, target: &Self) -> Result<Vec<RelayOutcome>, JobsError> { self.relay(target, &target.local_queues().await?).await.map(|(_, outcomes)| outcomes) }

    async fn relay(&self, target: &Self, local: &LocalQueues) -> Result<(bool, Vec<RelayOutcome>), JobsError> {
        #[derive(Deserialize)]
        struct Accepted {
            outcome: RelayOutcome,
        }
        let (batch, regressed, occupied) = sqlx::query_as::<_, (Box<RawValue>, bool, bool)>(self.schema().sql(
            "WITH batch AS MATERIALIZED (SELECT jobs.read_outbox($1::json) AS message)
             SELECT message, coalesce((message->>'regressed')::boolean, false), json_array_length(message->'rows') > 0 FROM batch",
        ))
        .bind(Json(local))
        .fetch_one(self.pool())
        .await?;
        if occupied {
            let receipts = sqlx::query_scalar::<_, Box<RawValue>>(target.schema().sql("SELECT jobs.accept_messages($1::json)")).bind(batch.get()).fetch_one(target.pool()).await?;
            let accepted: Vec<Accepted> = serde_path_to_error::deserialize(receipts.as_ref())?;
            if !accepted.is_empty() {
                sqlx::query(self.schema().sql("SELECT jobs.acknowledge($1::json)")).bind(receipts.get()).execute(self.pool()).await?;
            }
            Ok((false, accepted.into_iter().map(|receipt| receipt.outcome).collect()))
        } else {
            Ok((regressed, Vec::new()))
        }
    }

    pub async fn requeue_after_restore(&self, target: &Self) -> Result<i32, JobsError> {
        let local = target.local_queues().await?;
        Ok(sqlx::query_scalar(self.schema().sql("SELECT jobs.requeue_after_restore($1::json)")).bind(Json(&local)).fetch_one(self.pool()).await?)
    }

    async fn local_queues(&self) -> Result<LocalQueues, sqlx::Error> {
        let Json(local) = sqlx::query_scalar(self.schema().sql("SELECT jobs.local_queues()")).fetch_one(self.pool()).await?;
        Ok(local)
    }

    pub async fn delete_receipts(&self, target: &Self) -> Result<i64, JobsError> {
        let relayed = self.relayed_positions().await?;
        stream::try_unfold((), async |()| {
            let deleted = target.delete_receipt_batch(&relayed).await?;
            Ok::<_, JobsError>((deleted != 0).then_some((i64::from(deleted), ())))
        })
        .try_fold(0, async |total, deleted| Ok(total + deleted))
        .await
    }

    async fn delete_receipts_within(&self, target: &Self, budget: Duration, shutdown: &CancellationToken) -> Result<(), JobsError> {
        let until = Instant::now() + budget;
        let relayed = timeout(DEFAULT_LEASE, self.relayed_positions()).await.map_err(timed_out)??;
        while !shutdown.is_cancelled() && timeout(DEFAULT_LEASE, target.delete_receipt_batch(&relayed)).await.map_err(timed_out)?? != 0 && Instant::now() < until {}
        Ok(())
    }

    async fn relayed_positions(&self) -> Result<(uuid::Uuid, Box<RawValue>), sqlx::Error> {
        sqlx::query_as(self.schema().sql("SELECT origin, jobs.relayed_positions() FROM jobs.installation")).fetch_one(self.pool()).await
    }

    async fn delete_receipt_batch(&self, (origin, relayed): &(uuid::Uuid, Box<RawValue>)) -> Result<i32, sqlx::Error> {
        sqlx::query_scalar(self.schema().sql("SELECT jobs.delete_receipts($1, $2::json)")).bind(origin).bind(relayed.get()).fetch_one(self.pool()).await
    }
}

impl Schema {
    pub async fn append_records<'executor>(&self, executor: impl PgExecutor<'executor>, stream: &str) -> Result<i32, JobsError> {
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.append_records($1)")).bind(stream).fetch_one(executor).await?)
    }
}

// --- [CONFLICTS]

impl Postgres {
    pub async fn conflicts(&self, queue: &str, limit: NonZero<u16>) -> Result<Vec<ConflictingMessage>, JobsError> {
        let conflicts = sqlx::query_as(self.schema().sql(
            "SELECT id, queue, signal, key, sent_at, conflicted_at, message AS payload FROM jobs.outbox
             WHERE queue = $1 AND conflicted_at IS NOT NULL ORDER BY conflicted_at, id LIMIT $2",
        ));
        Ok(conflicts.bind(queue).bind(NonZero::<i32>::from(limit)).fetch_all(self.pool()).await?)
    }

    pub async fn resolve_conflict(&self, queue: &str, id: uuid::Uuid, resolution: ConflictResolution) -> Result<bool, JobsError> {
        let resolve = self.schema().sql(match resolution {
            ConflictResolution::Requeue =>
                "WITH requeued AS (UPDATE jobs.outbox SET conflicted_at = NULL, accepted_position = NULL WHERE queue = $1 AND id = $2 AND conflicted_at IS NOT NULL RETURNING queue)
                 SELECT jobs.notify_relay(queue) FROM requeued",
            ConflictResolution::Discard => "DELETE FROM jobs.outbox WHERE queue = $1 AND id = $2 AND conflicted_at IS NOT NULL",
        });
        Ok(sqlx::query(resolve).bind(queue).bind(id).execute(self.pool()).await?.rows_affected() != 0)
    }
}
