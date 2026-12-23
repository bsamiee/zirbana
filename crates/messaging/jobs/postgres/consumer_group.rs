use core::num::NonZero;
use core::time::Duration;
use std::collections::VecDeque;

use sqlx::postgres::PgArguments;
use sqlx::query::QueryScalar;
use sqlx::{FromRow, PgPool, Postgres};
use tokio::sync::Mutex;
use tokio::time::Instant;

use super::TimeLimits;
use super::queue::Leased;
use super::schema::Schema;
use crate::dead_letters::DeadLetterCause;
use crate::errors::{ErrorCode, JobsError};
use crate::job::{Envelope, Lease};
use crate::stream::{CommitPolicy, InitialPosition};
use crate::worker::WorkerConfig;
use crate::worker::state_machine::{Disposition, LeaseStatus, Settlement};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, FromRow)]
struct RecordRow {
    position: i64,
    #[sqlx(flatten)]
    leased: Leased,
}

#[derive(Debug)]
struct PendingCommit {
    position: i64,
    id: String,
    delivery: String,
}

#[derive(Debug)]
struct GroupLease {
    token: uuid::Uuid,
    until: Instant,
    delivered: Option<(String, i64)>,
    pending_commit: Option<PendingCommit>,
    window: VecDeque<Envelope>,
}

#[derive(Debug)]
pub(super) struct ConsumerGroupMember {
    schema: Schema,
    stream: String,
    group: String,
    from: InitialPosition,
    commit: CommitPolicy,
    limits: TimeLimits,
    lease: Mutex<Option<GroupLease>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ConsumerGroupMember {
    pub(super) fn new(schema: Schema, stream: String, group: String, from: InitialPosition, config: &WorkerConfig) -> Self {
        Self { schema, stream, group, from, commit: config.stream_commit, limits: TimeLimits::from_config(config), lease: Mutex::default() }
    }

    pub(super) fn stream(&self) -> &str { &self.stream }

    pub(super) async fn lease(&self, pool: &PgPool, count: NonZero<u16>, attempts: u32, duration: Duration) -> Result<(Vec<Envelope>, Instant), JobsError> {
        let mut state = self.lease.lock().await;
        let deadline = Instant::now() + duration;
        match state.as_ref() {
            Some(claim) if claim.until > Instant::now() => {}
            Some(_) | None => {
                let (start, from) = position(self.from)?;
                let acquiring = sqlx::query_scalar::<_, Option<uuid::Uuid>>(self.schema.sql("select jobs.acquire_group($1, $2, $3, $4, $5)"))
                    .bind(&self.stream)
                    .bind(&self.group)
                    .bind(start)
                    .bind(duration)
                    .bind(from);
                *state = self.limits.run(pool, async |connection| acquiring.fetch_one(connection).await).await?.map(|token| GroupLease {
                    token,
                    until: deadline,
                    delivered: None,
                    pending_commit: None,
                    window: VecDeque::new(),
                });
            }
        }

        let Some(claim) = state.as_mut() else { return Ok((Vec::new(), deadline)) };
        claim.delivered.take().is_some().then(|| claim.window.clear());
        if claim.window.is_empty() {
            let fetching = sqlx::query_as::<_, RecordRow>(
                self.schema.sql("select position, id, delivery, attempt, sent_at as enqueued_at, headers, payload as message from jobs.fetch_records($1, $2, $3, $4, $5::uuid, $6, $7)"),
            )
            .bind(&self.stream)
            .bind(&self.group)
            .bind(claim.token)
            .bind(claim.pending_commit.as_ref().map(|pending_commit| pending_commit.position))
            .bind(claim.pending_commit.as_ref().map(|pending_commit| pending_commit.delivery.as_str()))
            .bind(duration)
            .bind(NonZero::<i32>::from(count));
            let until = Instant::now() + duration;
            match self.limits.run(pool, async |connection| fetching.fetch_all(connection).await).await {
                Ok(entries) => {
                    claim.until = until;
                    claim.pending_commit = None;
                    claim.window =
                        entries.into_iter().map(|RecordRow { position, leased }| Ok(Envelope { position: Some(position), ..Envelope::try_from(leased)? })).collect::<Result<_, sqlx::Error>>()?;
                }
                Err(error) if error.code() == Some(ErrorCode::LeaseExpired) => {
                    *state = None;
                    return Ok((Vec::new(), deadline));
                }
                Err(error) => return Err(error),
            }
        }

        let until = claim.until;
        while let Some(envelope) = claim.window.front() {
            let position = envelope.position.ok_or(JobsError::UnexpectedReply)?;
            let lease = &envelope.lease;
            if lease.attempt.get() > attempts {
                let burying = self.finishing(claim, position, &lease.delivery, Disposition::Dead(DeadLetterCause::Attempts));
                match self.limits.run(pool, async |connection| burying.fetch_one(connection).await).await? {
                    LeaseStatus::Lost => {
                        *state = None;
                        return Ok((Vec::new(), until));
                    }
                    LeaseStatus::Busy => return Ok((Vec::new(), until)),
                    LeaseStatus::Applied => {
                        claim.pending_commit = None;
                        drop(claim.window.pop_front());
                    }
                }
            } else {
                claim.delivered = Some((lease.delivery.clone(), position));
                return Ok((claim.window.pop_front().into_iter().collect(), until));
            }
        }
        Ok((Vec::new(), until))
    }

    pub(super) async fn renew(&self, pool: &PgPool, leases: Vec<Lease>, duration: Duration) -> Result<Vec<(Lease, LeaseStatus)>, JobsError> {
        let mut state = self.lease.lock().await;
        let status = match state.as_mut() {
            Some(claim) => {
                let renewing = self.renewing(claim, duration);
                let until = Instant::now() + duration;
                let status = self.limits.run(pool, async |connection| renewing.fetch_one(connection).await).await?;
                (status == LeaseStatus::Applied).then(|| {
                    claim.until = until;
                    claim.pending_commit = None;
                });
                status
            }
            None => LeaseStatus::Lost,
        };
        (status == LeaseStatus::Lost).then(|| *state = None);
        Ok(leases.into_iter().map(|lease| (lease, status)).collect())
    }

    pub(super) async fn settle(&self, pool: &PgPool, settlements: Vec<Settlement>) -> Result<Vec<(Settlement, LeaseStatus)>, JobsError> {
        let mut state = self.lease.lock().await;
        let mut answered = Vec::with_capacity(settlements.len());
        for settlement in settlements {
            let delivery = &settlement.lease.delivery;
            let handed = state.as_mut().and_then(|claim| {
                let position = claim.delivered.as_ref().filter(|(id, _)| id == delivery).map(|(_, position)| *position)?;
                Some((claim, position))
            });
            let answer = match handed {
                None => LeaseStatus::Lost,
                Some((claim, position))
                    if self.commit == CommitPolicy::Windowed && settlement.disposition == Disposition::Done && !claim.window.is_empty() && claim.until > Instant::now() && position < i64::MAX =>
                {
                    claim.pending_commit = Some(PendingCommit { position: position + 1, id: settlement.lease.id.clone(), delivery: delivery.clone() });
                    claim.delivered = None;
                    LeaseStatus::Applied
                }
                Some((claim, position)) => {
                    let finishing = self.finishing(claim, position, delivery, settlement.disposition);
                    let status = self.limits.run(pool, async |connection| finishing.fetch_one(connection).await).await?;
                    match status {
                        LeaseStatus::Lost => *state = None,
                        LeaseStatus::Applied => {
                            claim.delivered = None;
                            claim.pending_commit = None;
                            matches!(settlement.disposition, Disposition::Retry(_)).then(|| claim.window.clear());
                        }
                        LeaseStatus::Busy => {}
                    }
                    status
                }
            };
            answered.push((settlement, answer));
        }
        Ok(answered)
    }

    pub(super) async fn release(&self, pool: &PgPool) -> Result<(), JobsError> {
        let mut state = self.lease.lock().await;
        let Some(claim) = state.as_ref() else { return Ok(()) };
        let releasing = self.renewing(claim, Duration::ZERO);
        match self.limits.run(pool, async |connection| releasing.fetch_one(connection).await).await? {
            LeaseStatus::Applied => {
                *state = None;
                Ok(())
            }
            LeaseStatus::Lost =>
                state.take().and_then(|held| held.pending_commit).map_or(Ok(()), |pending_commit| Err(JobsError::LeaseLost { id: pending_commit.id, delivery: pending_commit.delivery })),
            LeaseStatus::Busy => Err(JobsError::UnexpectedReply),
        }
    }

    fn finishing<'query>(&'query self, claim: &'query GroupLease, position: i64, delivery: &'query str, disposition: Disposition) -> QueryScalar<'query, Postgres, LeaseStatus, PgArguments> {
        let (name, delay) = disposition.parameters();
        sqlx::query_scalar(self.schema.sql("select jobs.settle_record($1, $2, $3, $4, $5::uuid, $6, $7::uuid, $8, $9)::text"))
            .bind(&self.stream)
            .bind(&self.group)
            .bind(claim.token)
            .bind(claim.pending_commit.as_ref().map(|pending_commit| pending_commit.position))
            .bind(claim.pending_commit.as_ref().map(|pending_commit| pending_commit.delivery.as_str()))
            .bind(position)
            .bind(delivery)
            .bind(name)
            .bind(delay)
    }

    fn renewing<'query>(&'query self, claim: &'query GroupLease, lease: Duration) -> QueryScalar<'query, Postgres, LeaseStatus, PgArguments> {
        sqlx::query_scalar(self.schema.sql("select jobs.renew_group($1, $2, $3, $4, $5, $6::uuid)::text"))
            .bind(&self.stream)
            .bind(&self.group)
            .bind(claim.token)
            .bind(lease)
            .bind(claim.pending_commit.as_ref().map(|pending_commit| pending_commit.position))
            .bind(claim.pending_commit.as_ref().map(|pending_commit| pending_commit.delivery.as_str()))
    }
}

fn position(from: InitialPosition) -> Result<(bool, Option<i64>), JobsError> {
    match from {
        InitialPosition::Start => Ok((true, None)),
        InitialPosition::End => Ok((false, None)),
        InitialPosition::At(position) => Ok((false, Some(i64::try_from(position).map_err(|_| JobsError::Position { position })?))),
    }
}

impl super::Postgres {
    pub async fn seek(&self, stream: &str, group: &str, target: InitialPosition) -> Result<bool, JobsError> {
        let (start, from) = position(target)?;
        let seek = sqlx::query_scalar(self.schema().sql("SELECT jobs.seek($1, $2, $3, $4)")).bind(stream).bind(group).bind(start).bind(from);
        let moved: bool = TimeLimits::default().run(self.pool(), async |connection| seek.fetch_one(connection).await).await?;
        moved.then(|| self.0.subscriptions.notify(stream));
        Ok(moved)
    }

    pub async fn delete_group(&self, stream: &str, group: &str) -> Result<bool, JobsError> {
        let deleted =
            sqlx::query(self.schema().sql("DELETE FROM jobs.consumer_group WHERE stream = $1 AND name = $2 AND (leased_until IS NULL OR leased_until <= clock_timestamp())")).bind(stream).bind(group);
        Ok(TimeLimits::default().run(self.pool(), async |connection| deleted.execute(connection).await).await?.rows_affected() != 0)
    }
}
