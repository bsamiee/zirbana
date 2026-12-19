use core::time::Duration;
use std::collections::BTreeMap;

use serde_json::value::RawValue;
use sqlx::postgres::PgArguments;
use sqlx::query::QueryScalar;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool, Postgres};
use tokio::sync::Mutex;
use tokio::time::Instant;

use super::{bounded, counted};
use crate::decisions::{Cause, LEASE, Next, Settlement, Status};
use crate::messages::{Envelope, InitialPosition, Lease};
use crate::{Code, WorkerError};

#[derive(Debug, FromRow)]
struct Entry {
    position: i64,
    id: String,
    delivery: String,
    attempt: core::num::NonZero<i32>,
    at: jiff_sqlx::Timestamp,
    headers: Json<BTreeMap<String, String>>,
    payload: Box<RawValue>,
}

impl TryFrom<Entry> for (i64, Envelope) {
    type Error = sqlx::Error;

    fn try_from(value: Entry) -> Result<Self, Self::Error> {
        let Entry { position, id, delivery, attempt, at, headers: Json(headers), payload } = value;
        Ok((position, Envelope { lease: Lease { id, delivery, attempt: counted(attempt)? }, enqueued: at.to_jiff(), headers, payload }))
    }
}

#[derive(Debug, Default)]
struct Held {
    token: Option<String>,
    handed: Option<(String, i64)>,
    retry: Option<Instant>,
}

#[derive(Debug)]
pub(super) struct Group {
    pub(super) name: String,
    identity: String,
    from: InitialPosition,
    held: Mutex<Held>,
}

impl Group {
    pub(super) fn new(name: String, identity: String, from: InitialPosition) -> Self { Self { name, identity, from, held: Mutex::default() } }

    pub(super) async fn lease(&self, pool: &PgPool, attempts: u32) -> Result<Vec<Envelope>, WorkerError> {
        let mut state = self.held.lock().await;
        if state.retry.is_some_and(|until| until > Instant::now()) {
            return Ok(Vec::new());
        }
        state.retry = None;
        state.handed = None;
        if state.token.is_none() {
            let claiming =
                sqlx::query_scalar::<_, Option<String>>("select zirbana.claim($1, $2, $3, $4)::text").bind(&self.name).bind(&self.identity).bind(self.from == InitialPosition::Start).bind(LEASE);
            state.token = bounded(pool, async |connection| claiming.fetch_one(connection).await).await?;
        }
        let Some(token) = state.token.as_deref() else { return Ok(Vec::new()) };
        let handing = sqlx::query_as::<_, Entry>("select position, id::text, delivery::text, attempt, at, headers, payload from zirbana.hand($1, $2, $3::uuid, null, null, null, $4, 1)")
            .bind(&self.name)
            .bind(&self.identity)
            .bind(token)
            .bind(LEASE);
        let entry = match bounded(pool, async |connection| handing.fetch_optional(connection).await).await {
            Ok(Some(row)) => row,
            Ok(None) => return Ok(Vec::new()),
            Err(error) if Code::from(&error) == Code::Lapsed => {
                *state = Held::default();
                return Ok(Vec::new());
            }
            Err(error) => return Err(error.into()),
        };
        let (position, envelope): (i64, Envelope) = entry.try_into()?;
        let lease = &envelope.lease;
        if lease.attempt.get() > attempts {
            let parking = self.parking(Some(token), position, &lease.delivery, Cause::Attempts);
            if bounded(pool, async |connection| parking.fetch_one(connection).await).await? == Status::Lost {
                *state = Held::default();
            }
            return Ok(Vec::new());
        }
        state.handed = Some((lease.delivery.clone(), position));
        Ok(vec![envelope])
    }

    pub(super) async fn renew(&self, pool: &PgPool, leases: Vec<Lease>) -> Result<Vec<(Lease, Status)>, WorkerError> {
        let mut state = self.held.lock().await;
        let renewing = self.renewing(state.token.as_deref(), LEASE);
        let status = bounded(pool, async |connection| renewing.fetch_one(connection).await).await?;
        if status == Status::Lost {
            *state = Held::default();
        }
        Ok(leases.into_iter().map(|lease| (lease, status)).collect())
    }

    pub(super) async fn settle(&self, pool: &PgPool, settlements: Vec<Settlement>) -> Result<Vec<(Settlement, Status)>, WorkerError> {
        let mut state = self.held.lock().await;
        let mut answered = Vec::with_capacity(settlements.len());
        for settlement in settlements {
            let delivery = &settlement.lease.delivery;
            let prior = state.handed.as_ref().filter(|(id, _)| id == delivery).map(|(_, position)| *position);
            let answer = match prior {
                None => Status::Lost,
                Some(position) => {
                    let token = state.token.as_deref();
                    let finishing = match settlement.next {
                        Next::Done => self.entry("select zirbana.finish_entry($1, $2, $3::uuid, $4, $5::uuid)::text", token, position, delivery),
                        Next::Retry(delay) => self.entry("select zirbana.retry_entry($1, $2, $3::uuid, $4, $5::uuid, $6)::text", token, position, delivery).bind(delay),
                        Next::Dead(cause) => self.parking(token, position, delivery, cause),
                    };
                    let status = bounded(pool, async |connection| finishing.fetch_one(connection).await).await?;
                    match (status, settlement.next) {
                        (Status::Lost, _) => *state = Held::default(),
                        (Status::Applied, Next::Retry(delay)) => {
                            state.handed = None;
                            state.retry = Instant::now().checked_add(delay);
                        }
                        (Status::Applied, Next::Done | Next::Dead(_)) => {
                            state.handed = None;
                        }
                        (Status::Busy, _) => {}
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
        if let Some(token) = state.token.as_deref() {
            let releasing = self.renewing(Some(token), Duration::ZERO);
            bounded(pool, async |connection| releasing.fetch_one(connection).await).await?;
            *state = Held::default();
        }
        Ok(())
    }

    fn entry<'query>(&'query self, statement: &'static str, token: Option<&'query str>, position: i64, delivery: &'query str) -> QueryScalar<'query, Postgres, Status, PgArguments> {
        sqlx::query_scalar(statement).bind(&self.name).bind(&self.identity).bind(token).bind(position).bind(delivery)
    }

    fn parking<'query>(&'query self, token: Option<&'query str>, position: i64, delivery: &'query str, cause: Cause) -> QueryScalar<'query, Postgres, Status, PgArguments> {
        self.entry("select zirbana.park($1, $2, $3::uuid, null, null, $4, $5::uuid, $6::zirbana.cause)::text", token, position, delivery).bind(cause.to_string())
    }

    fn renewing<'query>(&'query self, token: Option<&'query str>, lease: Duration) -> QueryScalar<'query, Postgres, Status, PgArguments> {
        sqlx::query_scalar("select zirbana.renew($1, $2, $3::uuid, $4, null, null)::text").bind(&self.name).bind(&self.identity).bind(token).bind(lease)
    }
}
