use core::iter;
use core::num::NonZero;
use core::time::Duration;

use backon::{ConstantBuilder, Retryable};
use jiff::Timestamp;
use sqlx::postgres::PgBindIterExt;
use tokio::time::Instant;
use uuid::Uuid;

use super::{Postgres, ask};
use crate::errors::JobsError;
use crate::job::{Envelope, InitialPosition, Lease};
use crate::worker::WorkerConfig;
use crate::worker::driver::Store;
use crate::worker::state_machine::{DeliveryChange, LeaseStatus, Leased, Recorded};
use crate::workflow::StepRequest;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct QueueConsumer {
    pub(super) postgres: Postgres,
    pub(super) name: String,
    pub(super) group: Option<(String, InitialPosition)>,
    pub(super) poll_interval: Duration,
    pub(super) limit: Duration,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Store for QueueConsumer {
    async fn lease(&self, count: NonZero<u16>, WorkerConfig { retry, version, lease, .. }: &WorkerConfig) -> Result<Leased, JobsError> {
        let (schema, version, deadline) = (self.postgres.schema(), version.as_deref(), Instant::now() + lease.get());
        let (group, from) = self.group.as_ref().map(|(group, from)| (group.as_str(), from.parameters())).unzip();
        let (from_start, position) = from.unzip();
        let leasing = sqlx::query_as::<_, Envelope>(
            schema.sql("SELECT id::text, delivery::text, attempt, enqueued_at AS enqueued, headers, message AS payload, stream_position AS position FROM jobs.lease($1, $2, $3, $4, $5, $6, $7, $8)"),
        );
        let leasing = leasing.bind(&self.name).bind(i32::try_from(retry.attempts.get()).unwrap_or(i32::MAX)).bind(NonZero::<i32>::from(count)).bind(lease.get()).bind(version);
        let leasing = leasing.bind(group.unwrap_or_default()).bind(from_start).bind(position.flatten());
        let next = sqlx::query_scalar::<_, Option<i64>>(schema.sql("SELECT jobs.next_visible($1, $2, $3)")).bind(&self.name).bind(version).bind(group.unwrap_or_default());
        let (envelopes, next) = ask(&self.postgres.0.leases, self.limit, async |connection| {
            let envelopes = leasing.fetch_all(&mut *connection).await?;
            let next = if envelopes.is_empty() { next.fetch_optional(connection).await?.flatten() } else { None };
            Ok::<_, sqlx::Error>((envelopes, next))
        })
        .await?;
        let due = next.map(|due| u64::try_from(due).map_or(self.poll_interval, Duration::from_micros));
        let polled = (!self.postgres.hears(&self.name)).then_some(self.poll_interval);
        Ok(Leased { envelopes, deadline, again: due.into_iter().chain(polled).min().map(|wait| Instant::now() + wait) })
    }

    async fn update(&self, changes: &[(Lease, DeliveryChange)], config: &WorkerConfig) -> Result<Vec<LeaseStatus>, JobsError> {
        let (ids, deliveries) = changes.iter().map(|(lease, _)| lease.identity()).collect::<Result<(Vec<_>, Vec<_>), _>>()?;
        let delay = |change: &DeliveryChange| match change {
            DeliveryChange::Renew => Some(config.lease.get()),
            DeliveryChange::Retry(delay) => Some(*delay),
            DeliveryChange::Done | DeliveryChange::Release | DeliveryChange::Dead(_) => None,
        };
        let updating = sqlx::query_scalar::<_, LeaseStatus>(self.postgres.schema().sql("SELECT jobs.update_deliveries($1, $2, $3::text[], $4::interval[])::text"));
        let updating =
            updating.bind(ids).bind(deliveries).bind(changes.iter().map(|(_, change)| change.to_string()).collect::<Vec<_>>()).bind(changes.iter().map(|(_, change)| delay(change)).bind_iter());
        ask(&self.postgres.0.leases, self.limit, async |connection| updating.fetch_all(connection).await).await
    }

    async fn enqueue_scheduled(&self, name: String, slot: Timestamp, first: bool) -> Result<Option<Timestamp>, JobsError> {
        let enqueuing = sqlx::query_scalar::<_, Option<jiff_sqlx::Timestamp>>(self.postgres.schema().sql("SELECT jobs.enqueue_scheduled($1, $2, $3, $4)"));
        let enqueuing = enqueuing.bind(&self.name).bind(jiff_sqlx::Timestamp::from(slot)).bind(first).bind(name);
        Ok(ask(&self.postgres.0.leases, self.limit, async |connection| enqueuing.fetch_one(connection).await).await?.map(jiff_sqlx::Timestamp::to_jiff))
    }

    async fn record_step(&self, request: StepRequest) -> Recorded {
        let recording = async || ask(&self.postgres.0.leases, self.limit, async |connection| self.postgres.schema().record_step(connection, &request).await).await;
        recording.retry(ConstantBuilder::new().with_delay(self.poll_interval).without_max_times()).when(JobsError::is_transient).await
    }
}

impl InitialPosition {
    pub(super) fn parameters(self) -> (bool, Option<i64>) {
        match self {
            Self::Start => (true, None),
            Self::End => (false, None),
            Self::At(position) => (false, Some(i64::try_from(position).unwrap_or(i64::MAX))),
        }
    }
}

impl Lease {
    pub(super) fn identity(&self) -> Result<(Uuid, Uuid), JobsError> { identity(&self.id, &self.delivery) }
}

pub(super) fn identity(id: &str, delivery: &str) -> Result<(Uuid, Uuid), JobsError> {
    iter::zip(id.parse(), delivery.parse()).next().ok_or_else(|| JobsError::LeaseLost { id: id.to_owned(), delivery: delivery.to_owned() })
}
