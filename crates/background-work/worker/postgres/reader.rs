use core::time::Duration;

use sqlx::postgres::PgArguments;
use sqlx::query::QueryScalar;
use sqlx::{FromRow, PgPool, Postgres};
use tokio::sync::Mutex;

use super::{Leased, bounded};
use crate::leases::{Cause, LEASE, Next, Settlement, Status};
use crate::protocol::{Envelope, InitialPosition, Lease};
use crate::error::{Code, WorkerError};

#[derive(Debug, FromRow)]
struct Entry {
    position: i64,
    #[sqlx(flatten)]
    leased: Leased,
}

#[derive(Debug)]
struct Claim {
    token: String,
    handed: Option<(String, i64)>,
}

#[derive(Debug)]
pub(super) struct Group {
    pub(super) name: String,
    identity: String,
    from: InitialPosition,
    held: Mutex<Option<Claim>>,
}

impl Group {
    pub(super) fn new(name: String, identity: String, from: InitialPosition) -> Self { Self { name, identity, from, held: Mutex::default() } }

    pub(super) async fn lease(&self, pool: &PgPool, attempts: u32) -> Result<Vec<Envelope>, WorkerError> {
        let mut state = self.held.lock().await;
        match state.as_mut() {
            Some(_) => {}
            None => {
                let claiming = sqlx::query_scalar::<_, Option<String>>("select zirbana.claim($1, $2, $3, $4)::text")
                    .bind(&self.name).bind(&self.identity).bind(self.from == InitialPosition::Start).bind(LEASE);
                *state = bounded(pool, async |connection| claiming.fetch_one(connection).await).await?.map(|token| Claim { token, handed: None });
            }
        }
        let Some(claim) = state.as_mut() else { return Ok(Vec::new()) };
        claim.handed = None;
        let handing = sqlx::query_as::<_, Entry>("select position, id::text, delivery::text, attempt, at as enqueued_at, headers, payload as message from zirbana.hand($1, $2, $3::uuid, null, null, null, $4, 1)")
            .bind(&self.name).bind(&self.identity).bind(&claim.token).bind(LEASE);
        match bounded(pool, async |connection| handing.fetch_optional(connection).await).await {
            Ok(Some(Entry { position, leased })) => {
                let envelope = Envelope::try_from(leased)?;
                let lease = &envelope.lease;
                match lease.attempt.get() > attempts {
                    true => {
                        let parking = self.finishing(&claim.token, position, &lease.delivery, Next::Dead(Cause::Attempts));
                        let status = bounded(pool, async |connection| parking.fetch_one(connection).await).await?;
                        (status == Status::Lost).then(|| *state = None);
                        Ok(Vec::new())
                    }
                    false => {
                        claim.handed = Some((lease.delivery.clone(), position));
                        Ok(vec![envelope])
                    }
                }
            }
            Ok(None) => Ok(Vec::new()),
            Err(error) if Code::from(&error) == Code::Lapsed => {
                *state = None;
                Ok(Vec::new())
            }
            Err(error) => Err(error.into()),
        }
    }

    pub(super) async fn renew(&self, pool: &PgPool, leases: Vec<Lease>) -> Result<Vec<(Lease, Status)>, WorkerError> {
        let mut state = self.held.lock().await;
        let status = match state.as_ref() {
            Some(claim) => {
                let renewing = self.renewing(&claim.token, LEASE);
                bounded(pool, async |connection| renewing.fetch_one(connection).await).await?
            }
            None => Status::Lost,
        };
        (status == Status::Lost).then(|| *state = None);
        Ok(leases.into_iter().map(|lease| (lease, status)).collect())
    }

    pub(super) async fn settle(&self, pool: &PgPool, settlements: Vec<Settlement>) -> Result<Vec<(Settlement, Status)>, WorkerError> {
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
                Some((claim, position)) => {
                    let finishing = self.finishing(&claim.token, position, delivery, settlement.next);
                    let status = bounded(pool, async |connection| finishing.fetch_one(connection).await).await?;
                    match status {
                        Status::Lost => *state = None,
                        Status::Applied => claim.handed = None,
                        Status::Busy => {}
                    }
                    status
                }
            };
            answered.push((settlement, answer));
        }
        Ok(answered)
    }

    pub(super) async fn release(&self, pool: &PgPool) -> Result<(), WorkerError> {
        let mut state = self.held.lock().await;
        match state.as_ref() {
            Some(claim) => {
                let releasing = self.renewing(&claim.token, Duration::ZERO);
                bounded(pool, async |connection| releasing.fetch_one(connection).await).await?;
                *state = None;
            }
            None => {}
        }
        Ok(())
    }

    fn finishing<'query>(&'query self, token: &'query str, position: i64, delivery: &'query str, next: Next) -> QueryScalar<'query, Postgres, Status, PgArguments> {
        let (disposition, delay) = next.parameters();
        sqlx::query_scalar("select zirbana.settle_entry($1, $2, $3::uuid, null, null, $4, $5::uuid, $6, $7)::text")
            .bind(&self.name).bind(&self.identity).bind(token).bind(position).bind(delivery).bind(disposition).bind(delay)
    }

    fn renewing<'query>(&'query self, token: &'query str, lease: Duration) -> QueryScalar<'query, Postgres, Status, PgArguments> {
        sqlx::query_scalar("select zirbana.renew($1, $2, $3::uuid, $4, null, null)::text").bind(&self.name).bind(&self.identity).bind(token).bind(lease)
    }
}
