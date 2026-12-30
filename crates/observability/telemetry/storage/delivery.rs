use core::time::Duration;
use std::error::Report;

use futures::future::join_all;
use jiff::Timestamp;
use serde::{Serialize, Serializer};
use sqlx::Row;
use sqlx::types::Text;
use tokio::task::spawn_blocking;
use tokio::time::{Instant, timeout};
use uuid::Uuid;

use super::{StoreError, TelemetryStore, UnixNanos, content};
use crate::export::{DeliveryError, Destinations, Disposition};
use crate::{Acceptance, Batch, Identity, OtlpExporter, Payload, Protocol, Provenance, Signal};

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Default, Serialize)]
pub struct Export {
    pub accepted: u64,
    pub pending: u64,
    pub warnings: Vec<String>,
    pub refused: Vec<RefusedBatch>,
    pub failures: Vec<ExportFailure>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize)]
pub struct RefusedBatch {
    pub sequence: i64,
    pub signal: Signal,
    pub records: u64,
    pub reason: String,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize)]
pub struct ExportFailure {
    pub signal: Signal,
    #[serde(serialize_with = "error_text")]
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub error: DeliveryError,
}

impl Export {
    #[must_use]
    pub const fn is_complete(&self) -> bool { self.pending == 0 && self.refused.is_empty() && self.failures.is_empty() }

    fn and(mut self, other: Self) -> Self {
        self.accepted += other.accepted;
        self.warnings.extend(other.warnings);
        self.refused.extend(other.refused);
        self.failures.extend(other.failures);
        self
    }
}

struct Queue<'delivery> {
    store: &'delivery TelemetryStore,
    exporter: &'delivery OtlpExporter,
    destination: &'delivery str,
    signal: Signal,
}

#[derive(Clone, Copy)]
struct Claim {
    owner: Uuid,
    batch: i64,
    source: Source,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Arrival,
    Copy,
    History,
}

#[derive(Clone, Copy, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
enum Outcome {
    Accepted,
    Relayed,
    Copied,
    Refused,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn deliver(&self, exporter: &OtlpExporter, destination: &str, now: Timestamp) -> Result<Export, StoreError> { self.deliver_while(exporter, destination, now, &|| true).await }

    pub(crate) async fn deliver_while(&self, exporter: &OtlpExporter, destination: &str, now: Timestamp, running: &(dyn Fn() -> bool + Sync)) -> Result<Export, StoreError> {
        let owed = async || {
            let owed = sqlx::query_as::<_, (Text<Signal>, u64)>("SELECT signal, count(*) FROM telemetry_owed WHERE destination = ? GROUP BY signal");
            owed.bind(destination).fetch_all(&self.database.reader().await?).await.map_err(StoreError::from)
        };
        let active = owed().await?;
        if active.is_empty() {
            return Ok(Export::default());
        }
        self.expire(now).await?;
        let queues = active.into_iter().map(async |(Text(signal), count)| Queue { store: self, exporter, destination, signal }.deliver(count, now, running).await);
        let sent = join_all(queues).await.into_iter().fold(Export::default(), Export::and);
        Ok(Export { pending: owed().await?.iter().map(|(_, count)| count).sum(), ..sent })
    }
}

impl Queue<'_> {
    async fn deliver(self, count: u64, now: Timestamp, running: &(dyn Fn() -> bool + Sync)) -> Export {
        let (mut export, started) = (Export::default(), Instant::now());
        let clock = || now.saturating_add(started.elapsed()).unwrap_or(Timestamp::MAX);
        let within = match self.exporter.timeout(self.signal) {
            Duration::MAX => Destinations::default().timeout,
            timeout => timeout,
        };
        let sending = async {
            for _ in (0..count.min(128)).take_while(|_| running()) {
                let Some(claim) = self.claim(clock(), within).await? else { break };
                let answer = timeout(within, self.transmit(claim)).await.unwrap_or_else(|elapsed| Err(elapsed.into()));
                let settled = self.settle(claim, &answer, clock()).await;
                match answer? {
                    Some(Acceptance { rejected: 0, message, .. }) => {
                        export.accepted += 1;
                        export.warnings.extend(message);
                    }
                    Some(Acceptance { rejected: records, message, .. }) =>
                        export.refused.push(RefusedBatch { sequence: claim.batch, signal: self.signal, records, reason: message.unwrap_or_default() }),
                    None => {}
                }
                settled?.ok_or(StoreError::Displaced { sequence: claim.batch })?;
            }
            Ok::<_, DeliveryError>(())
        };
        let sent = sending.await;
        export.failures.extend(sent.err().map(|error| ExportFailure { signal: self.signal, error }));
        export
    }

    async fn claim(&self, now: Timestamp, within: Duration) -> Result<Option<Claim>, StoreError> {
        let (owner, lease) = (Uuid::now_v7(), now.saturating_add(within.saturating_add(Duration::from_secs(5))).unwrap_or(Timestamp::MAX));
        let claim = sqlx::query_as::<_, (Option<i64>, Option<bool>, Option<i64>)>(
            "
            UPDATE telemetry_destination SET owner = ?1, attempted = ?2, available = ?3
            WHERE (name, signal) = (?4, ?5) AND ifnull(available <= ?2, TRUE) AND (
                EXISTS (SELECT 1 FROM telemetry_sendable WHERE (destination, signal) = (?4, ?5))
                OR EXISTS (SELECT 1 FROM telemetry_owed WHERE (destination, signal) = (?4, ?5) AND is_history)
            )
            RETURNING (SELECT batch FROM telemetry_sendable WHERE (destination, signal) = (?4, ?5) ORDER BY sequence LIMIT 1),
                (SELECT is_copy FROM telemetry_sendable WHERE (destination, signal) = (?4, ?5) ORDER BY sequence LIMIT 1), (
                SELECT sequence FROM telemetry_batch NOT INDEXED WHERE signal = ?5 AND sequence < history
                    AND EXISTS (SELECT 1 FROM telemetry_owed WHERE (destination, signal, batch) = (?4, ?5, telemetry_batch.sequence) AND is_history)
                ORDER BY sequence DESC LIMIT 1
            )
            ",
        );
        let claim = claim.bind(Text(owner)).bind(UnixNanos::from(now)).bind(UnixNanos::from(lease)).bind(self.destination).bind(Text(self.signal));
        let candidates = claim.fetch_optional(self.store.database.writer().await?).await?;
        Ok(candidates.and_then(|candidate| match candidate {
            (Some(batch), Some(true), _) => Some(Claim { owner, batch, source: Source::Copy }),
            (Some(batch), Some(false) | None, _) => Some(Claim { owner, batch, source: Source::Arrival }),
            (None, _, history) => Some(Claim { owner, batch: history?, source: Source::History }),
        }))
    }

    async fn payload(&self, Claim { batch, source, .. }: Claim) -> Result<Option<Payload>, StoreError> {
        let stored = sqlx::query("SELECT identity, payload, received, coalesce(origin, received) AS origin FROM telemetry_batch WHERE sequence = ?").bind(batch);
        let Some(row) = stored.fetch_optional(&self.store.database.reader().await?).await? else { return Ok(None) };
        let [received, recorded] = [row.try_get::<UnixNanos, _>("received")?, row.try_get("origin")?].map(Timestamp::from);
        let identity = row.try_get::<Option<Text<Uuid>>, _>("identity")?.map(|Text(id)| Identity { id, recorded });
        let protobuf = spawn_blocking(move || content(&row)).await.map_err(|stopped| sqlx::Error::Io(stopped.into()))??.into();
        Ok(Some(Payload { signal: self.signal, protobuf, provenance: Provenance { identity, history: (source != Source::Arrival).then_some(received) } }))
    }

    async fn transmit(&self, claim: Claim) -> Result<Option<Acceptance>, DeliveryError> {
        let Some(payload) = self.payload(claim).await? else { return Ok(None) };
        self.exporter.send(&payload).await.map(Some).or_else(|error| match error.disposition() {
            Disposition::Refused => {
                let rejected = Batch::decode(self.signal, Protocol::HttpProtobuf, &payload.protobuf).map_or(1, |batch| batch.record_count() as u64);
                Ok(Some(Acceptance { store: None, rejected, message: Some(Report::new(error).to_string()) }))
            }
            Disposition::Retryable { .. } | Disposition::Waiting => Err(error),
        })
    }

    async fn settle(&self, Claim { owner, batch, source }: Claim, answer: &Result<Option<Acceptance>, DeliveryError>, now: Timestamp) -> Result<bool, StoreError> {
        let (outcome, store, failure, available) = match answer {
            Ok(Some(Acceptance { rejected: 0, store, .. })) => match store.filter(|_| self.exporter.identifies_batches()) {
                Some(store) => (Some(if source == Source::Arrival { Outcome::Relayed } else { Outcome::Copied }), Some(Text(store)), None, None),
                None => (Some(Outcome::Accepted), None, None, None),
            },
            Ok(Some(Acceptance { message, .. })) => (Some(Outcome::Refused), None, message.clone(), None),
            Ok(None) => (None, None, None, None),
            Err(error) => {
                let after = match error.disposition() {
                    Disposition::Retryable { after } => after,
                    Disposition::Refused | Disposition::Waiting => Duration::ZERO,
                };
                (None, None, Some(Report::new(error).to_string()), Some(UnixNanos::from(now.saturating_add(after).unwrap_or(Timestamp::MAX))))
            }
        };
        let mut transaction = self.store.database.writer().await?.begin_with("BEGIN IMMEDIATE").await?;
        let settle = sqlx::query_scalar::<_, bool>(
            "
            INSERT INTO telemetry_delivery (batch, destination, signal, bytes, outcome, store) SELECT sequence, ?1, signal, length(payload), ?4, ?5 FROM telemetry_batch
            WHERE sequence = ?6 AND ?4 IS NOT NULL AND EXISTS (SELECT 1 FROM telemetry_destination WHERE (name, signal, owner) = (?1, ?2, ?3))
            ON CONFLICT (batch, destination) DO UPDATE SET store = excluded.store, outcome = iif(excluded.outcome = 'copied', ifnull(outcome, 'copied'), excluded.outcome);
            UPDATE telemetry_destination SET owner = NULL, available = ?8, failure = ?9, refused = refused + (?4 IS 'refused'), history = iif(?7 AND ?4 IS NOT NULL, ?6, history)
            WHERE (name, signal, owner) = (?1, ?2, ?3) RETURNING TRUE;
            ",
        );
        let settle = settle.bind(self.destination).bind(Text(self.signal)).bind(Text(owner)).bind(outcome.map(<&str>::from)).bind(store).bind(batch).bind(source == Source::History);
        let is_settled = settle.bind(available).bind(failure).fetch_optional(&mut *transaction).await?.is_some();
        if is_settled && outcome.is_some_and(|outcome| outcome != Outcome::Refused) {
            let answering = sqlx::query(
                "
                UPDATE telemetry_destination SET store = ?2, history = iif(history IS NULL OR store IS NULL, history, 1 + (SELECT max(sequence) FROM telemetry_batch))
                WHERE name = ?1 AND store IS NOT ?2
                ",
            );
            answering.bind(self.destination).bind(store).execute(&mut *transaction).await?;
        }
        transaction.commit().await?;
        Ok(is_settled)
    }
}

fn error_text<S: Serializer>(error: &DeliveryError, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&Report::new(error)) }
