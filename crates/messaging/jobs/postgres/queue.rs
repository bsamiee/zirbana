use core::time::Duration;

use backon::{ConstantBuilder, Retryable};
use jiff::Timestamp;
use sqlx::postgres::PgBindIterExt;
use tokio::time::Instant;

use super::{Postgres, REQUEST_LIMIT, RESPONSE_LIMIT, ask};
use crate::errors::JobsError;
use crate::job::{Envelope, InitialPosition, Lease};
use crate::worker::WorkerConfig;
use crate::worker::driver::Store;
use crate::worker::state_machine::{DeliveryChange, LeaseRequest, LeaseStatus, Leased, Occurrence, Recorded};
use crate::workflow::StepRequest;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct QueueConsumer {
    pub(super) postgres: Postgres,
    pub(super) name: String,
    pub(super) group: Option<(String, InitialPosition)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

macro_rules! envelopes {
    ($function:literal) => {
        concat!("SELECT id, delivery, attempt, enqueued_at AS enqueued, headers, message AS payload, stream_position AS position FROM jobs.", $function)
    };
}

impl Store for QueueConsumer {
    async fn lease(&self, LeaseRequest { deliveries, is_repeated }: &LeaseRequest, config: &WorkerConfig) -> Result<Leased, JobsError> {
        let (schema, lease, version) = (self.postgres.schema(), config.lease.get(), config.version.as_deref());
        let (group, from) = self.group.as_ref().map(|(group, from)| (group.as_str(), from.parameters())).unzip();
        let (group, (from_start, position)) = (group.unwrap_or_default(), from.unzip());
        let named = |text| sqlx::query_as::<_, Envelope>(schema.sql(text)).bind(&self.name).bind(deliveries).bind(lease).bind(group);
        let leasing = if *is_repeated {
            named(envelopes!("recover_lease($1, $2, $3, $4)"))
        } else {
            let attempts = i32::try_from(config.retry.attempts.get()).unwrap_or(i32::MAX);
            named(envelopes!("lease($1, $2, $5, $3, $6, $4, $7, $8)")).bind(attempts).bind(version).bind(from_start).bind(position.flatten())
        };
        let next = sqlx::query_scalar::<_, Option<i64>>(schema.sql("SELECT jobs.next_visible($1, $2, $3)")).bind(&self.name).bind(version).bind(group);
        let (deadline, envelopes, due) = ask(self.postgres.leases(), limit(config), async |connection| {
            let deadline = Instant::now() + lease;
            let envelopes = leasing.fetch_all(&mut *connection).await?;
            let due = match (envelopes.as_slice(), *is_repeated) {
                ([], true) => Some(Duration::ZERO),
                ([], false) => next.fetch_optional(connection).await?.flatten().map(|due| match due {
                    ..0 => Duration::from_micros(due.unsigned_abs()).min(config.poll_interval.get()),
                    0.. => Duration::from_micros(due.unsigned_abs()),
                }),
                ([_, ..], _) => None,
            };
            Ok::<_, sqlx::Error>((deadline, envelopes, due))
        })
        .await?;
        let polled = (!self.postgres.hears(&self.name)).then_some(config.poll_interval.get());
        let present = version.map(|_| lease / 2);
        Ok(Leased { envelopes, deadline, again: [due, polled, present].into_iter().flatten().min().map(|wait| Instant::now() + wait) })
    }

    async fn update(&self, changes: &[(Lease, DeliveryChange)], config: &WorkerConfig) -> Result<Vec<LeaseStatus>, JobsError> {
        let stored = |reason: &str| reason.replace('\0', "\u{FFFD}");
        let (delays, reasons) = changes
            .iter()
            .map(|(_, change)| match change {
                DeliveryChange::Renew => (Some(config.lease.get()), None),
                DeliveryChange::Retry { delay, reason } => (Some(*delay), reason.as_deref().map(stored)),
                DeliveryChange::Dead { reason, .. } => (None, reason.as_deref().map(stored)),
                DeliveryChange::Done | DeliveryChange::Release => (None, None),
            })
            .unzip::<_, _, Vec<_>, Vec<_>>();
        let updating = sqlx::query_scalar::<_, LeaseStatus>(self.postgres.schema().sql("SELECT jobs.update_deliveries($1, $2, $3, $4, $5)::text"))
            .bind(changes.iter().map(|(lease, _)| lease.id).bind_iter())
            .bind(changes.iter().map(|(lease, _)| lease.delivery).bind_iter())
            .bind(changes.iter().map(|(_, change)| change.to_string()).bind_iter())
            .bind(delays)
            .bind(reasons);
        ask(self.postgres.leases(), limit(config), async |connection| updating.fetch_all(connection).await).await
    }

    async fn enqueue_scheduled(&self, name: &str, due: Option<Timestamp>) -> Result<Occurrence, JobsError> {
        let enqueuing = sqlx::query_as::<_, (Option<jiff_sqlx::Timestamp>, jiff_sqlx::Timestamp)>(
            self.postgres.schema().sql("SELECT last_scheduled_at, clock FROM jobs.enqueue_scheduled($1, $2, $3)"),
        );
        let enqueuing = enqueuing.bind(&self.name).bind(name).bind(due.map(jiff_sqlx::Timestamp::from));
        let (last, clock) = ask(self.postgres.leases(), REQUEST_LIMIT, async |connection| enqueuing.fetch_one(connection).await).await?;
        Ok(Occurrence { last: last.map(jiff_sqlx::Timestamp::to_jiff), clock: clock.to_jiff() })
    }

    async fn record_step(&self, request: StepRequest) -> Recorded {
        let recording = async || ask(self.postgres.leases(), REQUEST_LIMIT, async |connection| self.postgres.schema().record_step(connection, &request).await).await;
        recording.retry(ConstantBuilder::new().without_max_times()).when(JobsError::is_transient).await
    }
}

fn limit(config: &WorkerConfig) -> Duration { (config.lease.get() / 4).clamp(RESPONSE_LIMIT, REQUEST_LIMIT) }

impl InitialPosition {
    pub(super) fn parameters(self) -> (bool, Option<i64>) {
        match self {
            Self::Start => (true, None),
            Self::End => (false, None),
            Self::At(position) => (false, Some(i64::try_from(position).unwrap_or(i64::MAX))),
        }
    }
}
