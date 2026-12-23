use core::num::NonZero;
use core::time::Duration;
use std::collections::VecDeque;

use sqlx::postgres::PgArguments;
use sqlx::query::QueryScalar;
use sqlx::{FromRow, PgPool, Postgres};
use tokio::sync::Mutex;
use tokio::time::Instant;

use super::{Bounds, Leased};
use crate::errors::{Code, Fault};
use crate::leases::{Next, Settlement, Status};
use crate::protocol::{DeadCause, Envelope, InitialPosition, Lease, StreamCommit};

#[derive(Debug, FromRow)]
struct Entry {
    position: i64,
    #[sqlx(flatten)]
    leased: Leased,
}

#[derive(Debug)]
struct Checkpoint {
    position: i64,
    id: String,
    delivery: String,
}

#[derive(Debug)]
struct Claim {
    token: uuid::Uuid,
    until: Instant,
    handed: Option<(String, i64)>,
    checkpoint: Option<Checkpoint>,
    window: VecDeque<Envelope>,
}

#[derive(Debug)]
pub(super) struct Group {
    pub(super) name: String,
    identity: String,
    from: InitialPosition,
    commit: StreamCommit,
    bounds: Bounds,
    held: Mutex<Option<Claim>>,
}

impl Group {
    pub(super) fn new(name: String, identity: String, from: InitialPosition, commit: StreamCommit, bounds: Bounds) -> Self { Self { name, identity, from, commit, bounds, held: Mutex::default() } }

    pub(super) async fn lease(&self, pool: &PgPool, count: NonZero<u16>, attempts: u32, duration: Duration) -> Result<(Vec<Envelope>, Instant), Fault> {
        let mut state = self.held.lock().await;
        let deadline = Instant::now() + duration;
        match state.as_ref() {
            Some(claim) if claim.until > Instant::now() => {}
            Some(_) | None => {
                let (start, from) = position(self.from)?;
                let claiming = sqlx::query_scalar::<_, Option<uuid::Uuid>>("select zirbana.claim($1, $2, $3, $4, $5)").bind(&self.name).bind(&self.identity).bind(start).bind(duration).bind(from);
                *state = self.bounds.run(pool, async |connection| claiming.fetch_one(connection).await).await?.map(|token| Claim {
                    token,
                    until: deadline,
                    handed: None,
                    checkpoint: None,
                    window: VecDeque::new(),
                });
            }
        }

        let Some(claim) = state.as_mut() else { return Ok((Vec::new(), deadline)) };
        claim.handed.take().is_some().then(|| claim.window.clear());
        if claim.window.is_empty() {
            let handing =
                sqlx::query_as::<_, Entry>("select position, id, delivery, attempt, at as enqueued_at, headers, payload as message from zirbana.hand($1, $2, $3, $4, $5::uuid, null, $6, $7)")
                    .bind(&self.name)
                    .bind(&self.identity)
                    .bind(claim.token)
                    .bind(claim.checkpoint.as_ref().map(|checkpoint| checkpoint.position))
                    .bind(claim.checkpoint.as_ref().map(|checkpoint| checkpoint.delivery.as_str()))
                    .bind(duration)
                    .bind(NonZero::<i32>::from(count));
            let until = Instant::now() + duration;
            match self.bounds.run(pool, async |connection| handing.fetch_all(connection).await).await {
                Ok(entries) => {
                    claim.until = until;
                    claim.checkpoint = None;
                    claim.window =
                        entries.into_iter().map(|Entry { position, leased }| Ok(Envelope { position: Some(position), ..Envelope::try_from(leased)? })).collect::<Result<_, sqlx::Error>>()?;
                }
                Err(error) if error.code() == Some(Code::Lapsed) => {
                    *state = None;
                    return Ok((Vec::new(), deadline));
                }
                Err(error) => return Err(error),
            }
        }

        let until = claim.until;
        while let Some(envelope) = claim.window.front() {
            let position = envelope.position.ok_or(Fault::UnexpectedReply)?;
            let lease = &envelope.lease;
            if lease.attempt.get() > attempts {
                let parking = self.finishing(claim, position, &lease.delivery, Next::Dead(DeadCause::Attempts));
                match self.bounds.run(pool, async |connection| parking.fetch_one(connection).await).await? {
                    Status::Lost => {
                        *state = None;
                        return Ok((Vec::new(), until));
                    }
                    Status::Busy => return Ok((Vec::new(), until)),
                    Status::Applied => {
                        claim.checkpoint = None;
                        drop(claim.window.pop_front());
                    }
                }
            } else {
                claim.handed = Some((lease.delivery.clone(), position));
                return Ok((claim.window.pop_front().into_iter().collect(), until));
            }
        }
        Ok((Vec::new(), until))
    }

    pub(super) async fn renew(&self, pool: &PgPool, leases: Vec<Lease>, duration: Duration) -> Result<Vec<(Lease, Status)>, Fault> {
        let mut state = self.held.lock().await;
        let status = match state.as_mut() {
            Some(claim) => {
                let renewing = self.renewing(claim, duration);
                let until = Instant::now() + duration;
                let status = self.bounds.run(pool, async |connection| renewing.fetch_one(connection).await).await?;
                (status == Status::Applied).then(|| {
                    claim.until = until;
                    claim.checkpoint = None;
                });
                status
            }
            None => Status::Lost,
        };
        (status == Status::Lost).then(|| *state = None);
        Ok(leases.into_iter().map(|lease| (lease, status)).collect())
    }

    pub(super) async fn settle(&self, pool: &PgPool, settlements: Vec<Settlement>) -> Result<Vec<(Settlement, Status)>, Fault> {
        let mut state = self.held.lock().await;
        let mut answered = Vec::with_capacity(settlements.len());
        for settlement in settlements {
            let delivery = &settlement.lease.delivery;
            let handed = state.as_mut().and_then(|claim| {
                let position = claim.handed.as_ref().filter(|(id, _)| id == delivery).map(|(_, position)| *position)?;
                Some((claim, position))
            });
            let answer = match handed {
                None => Status::Lost,
                Some((claim, position))
                    if self.commit == StreamCommit::Windowed && settlement.next == Next::Done && !claim.window.is_empty() && claim.until > Instant::now() && position < i64::MAX =>
                {
                    claim.checkpoint = Some(Checkpoint { position: position + 1, id: settlement.lease.id.clone(), delivery: delivery.clone() });
                    claim.handed = None;
                    Status::Applied
                }
                Some((claim, position)) => {
                    let finishing = self.finishing(claim, position, delivery, settlement.next);
                    let status = self.bounds.run(pool, async |connection| finishing.fetch_one(connection).await).await?;
                    match status {
                        Status::Lost => *state = None,
                        Status::Applied => {
                            claim.handed = None;
                            claim.checkpoint = None;
                            matches!(settlement.next, Next::Retry(_)).then(|| claim.window.clear());
                        }
                        Status::Busy => {}
                    }
                    status
                }
            };
            answered.push((settlement, answer));
        }
        Ok(answered)
    }

    pub(super) async fn release(&self, pool: &PgPool) -> Result<(), Fault> {
        let mut state = self.held.lock().await;
        let Some(claim) = state.as_ref() else { return Ok(()) };
        let releasing = self.renewing(claim, Duration::ZERO);
        match self.bounds.run(pool, async |connection| releasing.fetch_one(connection).await).await? {
            Status::Applied => {
                *state = None;
                Ok(())
            }
            Status::Lost => state.take().and_then(|held| held.checkpoint).map_or(Ok(()), |checkpoint| Err(Fault::Unheld { id: checkpoint.id, delivery: checkpoint.delivery })),
            Status::Busy => Err(Fault::UnexpectedReply),
        }
    }

    fn finishing<'query>(&'query self, claim: &'query Claim, position: i64, delivery: &'query str, next: Next) -> QueryScalar<'query, Postgres, Status, PgArguments> {
        let (disposition, delay) = next.parameters();
        sqlx::query_scalar("select zirbana.settle_entry($1, $2, $3, $4, $5::uuid, $6, $7::uuid, $8, $9)::text")
            .bind(&self.name)
            .bind(&self.identity)
            .bind(claim.token)
            .bind(claim.checkpoint.as_ref().map(|checkpoint| checkpoint.position))
            .bind(claim.checkpoint.as_ref().map(|checkpoint| checkpoint.delivery.as_str()))
            .bind(position)
            .bind(delivery)
            .bind(disposition)
            .bind(delay)
    }

    fn renewing<'query>(&'query self, claim: &'query Claim, lease: Duration) -> QueryScalar<'query, Postgres, Status, PgArguments> {
        sqlx::query_scalar("select zirbana.renew($1, $2, $3, $4, $5, $6::uuid)::text")
            .bind(&self.name)
            .bind(&self.identity)
            .bind(claim.token)
            .bind(lease)
            .bind(claim.checkpoint.as_ref().map(|checkpoint| checkpoint.position))
            .bind(claim.checkpoint.as_ref().map(|checkpoint| checkpoint.delivery.as_str()))
    }
}

fn position(from: InitialPosition) -> Result<(bool, Option<i64>), Fault> {
    match from {
        InitialPosition::Start => Ok((true, None)),
        InitialPosition::End => Ok((false, None)),
        InitialPosition::At(position) => Ok((false, Some(i64::try_from(position).map_err(|_| Fault::Position { position })?))),
    }
}

impl super::Postgres {
    pub async fn seek(&self, stream: &str, group: &str, target: InitialPosition) -> Result<bool, Fault> {
        let (start, from) = position(target)?;
        let seek = sqlx::query_scalar("SELECT zirbana.seek($1, $2, $3, $4)").bind(stream).bind(group).bind(start).bind(from);
        let moved: bool = Bounds::default().run(self.pool(), async |connection| seek.fetch_one(connection).await).await?;
        moved.then(|| self.0.changed.send_replace(()));
        Ok(moved)
    }

    pub async fn delete_group(&self, stream: &str, group: &str) -> Result<bool, Fault> {
        let deleted = sqlx::query(r#"DELETE FROM zirbana.reader WHERE stream = $1 AND "group" = $2 AND (until IS NULL OR until <= clock_timestamp())"#).bind(stream).bind(group);
        Ok(Bounds::default().run(self.pool(), async |connection| deleted.execute(connection).await).await?.rows_affected() != 0)
    }
}
