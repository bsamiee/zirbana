use core::time::Duration;

use jiff::Timestamp;
use sqlx::postgres::PgBindIterExt;
use sqlx::{FromRow, Row, ValueRef};
use tokio::time::Instant;

use super::{Postgres, REQUEST_LIMIT, RESPONSE_LIMIT, ask, until_answered};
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
    pub(super) group: String,
    pub(super) from: Option<InitialPosition>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

macro_rules! envelopes {
    ($function:literal, $due:literal) => {
        concat!(
            "SELECT id, delivery, attempt, enqueued_at AS enqueued, headers, message AS payload, stream_position AS position, CASE WHEN id IS NULL THEN ",
            $due,
            " END AS due FROM (SELECT) asked LEFT JOIN jobs.",
            $function,
            " ON true"
        )
    };
}

impl Store for QueueConsumer {
    async fn lease(&self, LeaseRequest { deliveries, is_repeated }: &LeaseRequest, config: &WorkerConfig) -> Result<Leased, JobsError> {
        let (lease, version) = (config.lease.get(), config.version.as_deref());
        let named = |text| sqlx::query(self.postgres.schema().sql(text)).bind(&self.name).bind(deliveries).bind(lease).bind(&self.group);
        let leasing = if *is_repeated {
            named(envelopes!("recover_lease($1, $2, $3, $4)", "0::bigint"))
        } else {
            let attempts = i32::try_from(config.retry.attempts.get()).unwrap_or(i32::MAX);
            let (from_start, position) = self.from.map(InitialPosition::parameters).unzip();
            named(envelopes!("lease($1, $2, $5, $3, $6, $4, $7, $8)", "jobs.next_visible($1, $6, $4)")).bind(attempts).bind(version).bind(from_start).bind(position.flatten())
        };
        let asking = ask(self.postgres.leases(), limit(config), async |connection| Ok::<_, sqlx::Error>((Instant::now() + lease, leasing.fetch_all(connection).await?)));
        let (deadline, rows) = asking.await?;
        let (envelopes, due) = match rows.as_slice() {
            [row] if row.try_get_raw("id")?.is_null() => (Vec::new(), row.try_get::<Option<i64>, _>("due")?),
            rows => (rows.iter().map(Envelope::from_row).collect::<Result<_, _>>()?, None),
        };
        let due = due.map(|due| match due {
            ..0 => Duration::from_micros(due.unsigned_abs()).min(config.poll_interval.get()),
            0.. => Duration::from_micros(due.unsigned_abs()),
        });
        let polled = (!self.postgres.hears(&self.name)).then_some(config.poll_interval.get());
        let present = version.map(|_| lease / 2);
        Ok(Leased { envelopes, deadline, again: [due, polled, present].into_iter().flatten().min().map(|wait| Instant::now() + wait) })
    }

    async fn update(&self, changes: &[(Lease, DeliveryChange)], config: &WorkerConfig) -> Result<Vec<LeaseStatus>, JobsError> {
        let delay = |change: &DeliveryChange| match change {
            DeliveryChange::Renew => Some(config.lease.get()),
            DeliveryChange::Retry { delay, .. } => Some(*delay),
            DeliveryChange::Dead { .. } | DeliveryChange::Done | DeliveryChange::Release => None,
        };
        let reason = |change: &DeliveryChange| match change {
            DeliveryChange::Retry { reason, .. } | DeliveryChange::Dead { reason, .. } => reason.as_ref().map(|reason| reason.replace('\0', "\u{FFFD}")),
            DeliveryChange::Renew | DeliveryChange::Done | DeliveryChange::Release => None,
        };
        let updating = sqlx::query_scalar::<_, LeaseStatus>(self.postgres.schema().sql("SELECT jobs.update_deliveries($1, $2, $3, $4, $5)::text"))
            .bind(changes.iter().map(|(lease, _)| lease.id).bind_iter())
            .bind(changes.iter().map(|(lease, _)| lease.delivery).bind_iter())
            .bind(changes.iter().map(|(_, change)| change.to_string()).bind_iter())
            .bind(changes.iter().map(|(_, change)| delay(change)).bind_iter())
            .bind(changes.iter().map(|(_, change)| reason(change)).bind_iter());
        ask(self.postgres.leases(), limit(config), async |connection| updating.fetch_all(connection).await).await
    }

    async fn enqueue_scheduled(&self, name: &str, due: Option<Timestamp>) -> Result<Occurrence, JobsError> {
        let enqueuing =
            sqlx::query_as::<_, (Option<jiff_sqlx::Timestamp>, jiff_sqlx::Timestamp)>(self.postgres.schema().sql("SELECT last_scheduled_at, clock FROM jobs.enqueue_scheduled($1, $2, $3)"));
        let enqueuing = enqueuing.bind(&self.name).bind(name).bind(due.map(jiff_sqlx::Timestamp::from));
        let (last, clock) = ask(self.postgres.leases(), REQUEST_LIMIT, async |connection| enqueuing.fetch_one(connection).await).await?;
        Ok(Occurrence { last: last.map(jiff_sqlx::Timestamp::to_jiff), clock: clock.to_jiff() })
    }

    async fn record_step(&self, request: StepRequest) -> Recorded {
        until_answered(async || ask(self.postgres.leases(), REQUEST_LIMIT, async |connection| self.postgres.schema().record_step(connection, &request).await).await).await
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
