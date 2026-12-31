use core::time::Duration;
use std::collections::BTreeMap;
use std::{error::Report, io};

use flate2::bufread::ZlibDecoder;
use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use prost::bytes::Bytes;
use serde::{Deserialize, Serialize};
use sqlx::types::Text;
use tokio::task::spawn_blocking;
use tokio::time::{Instant, timeout};
use uuid::Uuid;

use super::{StoreError, TelemetryStore, UnixNanos};
use crate::export::{DeliveryError, Destinations, Disposition};
use crate::protocol::encoding::read;
use crate::{Acceptance, Batch, Identity, OtlpExporter, Payload, Protocol, Provenance, Signal};

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "Export"))]
#[derive(Debug, Serialize, Deserialize)]
pub struct Export<E = DeliveryError> {
    pub accepted: u64,
    pub pending: u64,
    pub warnings: Vec<String>,
    pub refused: Vec<RefusedBatch>,
    #[cfg_attr(feature = "schema", schemars(with = "BTreeMap<String, E>"))]
    pub failures: BTreeMap<Signal, E>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize)]
pub struct RefusedBatch {
    pub sequence: i64,
    pub signal: Signal,
    pub records: u64,
    pub reason: String,
}

impl<E> Export<E> {
    pub const fn is_complete(&self) -> bool { self.pending == 0 && self.refused.is_empty() && self.failures.is_empty() }

    pub fn map<F>(self, convert: impl Fn(E) -> F) -> Export<F> {
        let failures = self.failures.into_iter().map(|(signal, error)| (signal, convert(error))).collect();
        Export { failures, ..self }
    }
}

struct Queue<'delivery> {
    store: &'delivery TelemetryStore,
    exporter: &'delivery OtlpExporter,
    destination: &'delivery str,
    signal: Signal,
}

struct Claim {
    owner: Uuid,
    batch: i64,
    is_history: bool,
    provenance: Provenance,
    payload: Bytes,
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
            return Ok(Export { accepted: 0, pending: 0, warnings: Vec::new(), refused: Vec::new(), failures: BTreeMap::new() });
        }
        self.expire(now).await?;
        let queues = active.into_iter().map(async |(Text(signal), count)| Queue { store: self, exporter, destination, signal }.deliver(count, now, running).await);
        let (answers, failures): (Vec<_>, Vec<_>) = join_all(queues).await.into_iter().unzip();
        let (accepted, refused): (Vec<_>, Vec<_>) = answers.into_iter().flatten().partition_result();
        let pending = owed().await?.iter().map(|(_, count)| count).sum();
        Ok(Export { accepted: accepted.len() as u64, pending, warnings: accepted.into_iter().flatten().collect(), refused, failures: failures.into_iter().flatten().collect() })
    }
}

impl Queue<'_> {
    async fn deliver(self, count: u64, now: Timestamp, running: &(dyn Fn() -> bool + Sync)) -> (Vec<Result<Option<String>, RefusedBatch>>, Option<(Signal, DeliveryError)>) {
        let (mut answers, started) = (Vec::new(), Instant::now());
        let clock = || now.saturating_add(started.elapsed()).unwrap_or(Timestamp::MAX);
        let within = match self.exporter.timeout(self.signal) {
            Duration::MAX => Destinations::default().timeout,
            timeout => timeout,
        };
        let sending = async {
            for _ in (0..count.min(128)).take_while(|_| running()) {
                let Some(claim) = self.claim(clock(), within).await? else { break };
                let answer = timeout(within, self.transmit(&claim)).await.unwrap_or_else(|elapsed| Err(elapsed.into()));
                let settled = self.settle(&claim, &answer, clock()).await;
                answers.push(match answer? {
                    Acceptance { rejected: 0, message, .. } => Ok(message),
                    Acceptance { rejected: records, message, .. } => Err(RefusedBatch { sequence: claim.batch, signal: self.signal, records, reason: message.unwrap_or_default() }),
                });
                settled?.ok_or(StoreError::Displaced { sequence: claim.batch })?;
            }
            Ok::<_, DeliveryError>(())
        };
        let sent = sending.await;
        (answers, sent.err().map(|error| (self.signal, error)))
    }

    async fn claim(&self, now: Timestamp, within: Duration) -> Result<Option<Claim>, StoreError> {
        let mut transaction = self.store.database.writer().await?.begin_with("BEGIN IMMEDIATE").await?;
        let next = sqlx::query_as::<_, (i64, Option<Text<Uuid>>, UnixNanos, Option<UnixNanos>, bool, Vec<u8>)>(include_str!("claim.sql"));
        let next = next.bind(self.destination).bind(Text(self.signal)).bind(UnixNanos::from(now)).fetch_optional(&mut *transaction).await?;
        let Some((batch, identity, recorded, history, is_history, payload)) = next else { return Ok(None) };
        let (owner, lease) = (Uuid::now_v7(), now.saturating_add(within.saturating_add(Duration::from_secs(5))).unwrap_or(Timestamp::MAX));
        let leasing = sqlx::query("UPDATE telemetry_destination SET owner = ?, attempted = ?, available = ? WHERE (name, signal) = (?, ?)");
        let leasing = leasing.bind(Text(owner)).bind(UnixNanos::from(now)).bind(UnixNanos::from(lease)).bind(self.destination).bind(Text(self.signal));
        leasing.execute(&mut *transaction).await?;
        transaction.commit().await?;
        let provenance = Provenance { identity: identity.map(|Text(id)| Identity { id, recorded: recorded.into() }), history: history.map(Timestamp::from) };
        Ok(Some(Claim { owner, batch, is_history, provenance, payload: payload.into() }))
    }

    async fn transmit(&self, claim: &Claim) -> Result<Acceptance, DeliveryError> {
        let (payload, provenance) = (claim.payload.clone(), claim.provenance);
        let sending = async {
            let protobuf = spawn_blocking(move || read(ZlibDecoder::new(&*payload))).await.map_err(io::Error::from)??.into();
            self.exporter.send(&Payload { signal: self.signal, protobuf, provenance }).await
        };
        match sending.await {
            Ok(accepted) => Ok(Acceptance { store: accepted.store.filter(|_| self.exporter.identifies_batches()), ..accepted }),
            Err(error) if error.disposition() == Disposition::Refused => {
                let batch = read(ZlibDecoder::new(&*claim.payload)).ok().and_then(|protobuf| Batch::decode(self.signal, Protocol::HttpProtobuf, &protobuf).ok());
                Ok(Acceptance { store: None, rejected: batch.map_or(1, |batch| batch.record_count() as u64), message: Some(Report::new(error).to_string()) })
            }
            Err(error) => Err(error),
        }
    }

    async fn settle(&self, claim: &Claim, answer: &Result<Acceptance, DeliveryError>, now: Timestamp) -> Result<bool, StoreError> {
        let (rejected, failure, available) = match answer {
            Ok(Acceptance { rejected: 0, .. }) => (Some(0), None, None),
            Ok(Acceptance { rejected, message, .. }) => (Some(rejected.cast_signed()), message.clone(), None),
            Err(error) => {
                let after = if let Disposition::Retryable { after } = error.disposition() { after } else { Duration::ZERO };
                (None, Some(Report::new(error).to_string()), Some(UnixNanos::from(now.saturating_add(after).unwrap_or(Timestamp::MAX))))
            }
        };
        let store = answer.as_ref().ok().filter(|answer| answer.rejected == 0).and_then(|answer| answer.store).map(Text);
        let mut transaction = self.store.database.writer().await?.begin_with("BEGIN IMMEDIATE").await?;
        let settle = sqlx::query_scalar::<_, bool>(include_str!("settlement.sql")).bind(self.destination).bind(Text(self.signal)).bind(Text(claim.owner)).bind(rejected).bind(store);
        let settle = settle.bind(claim.batch).bind(claim.provenance.history.is_some()).bind(claim.is_history).bind(available).bind(failure);
        let is_settled = settle.fetch_optional(&mut *transaction).await?.is_some();
        if is_settled && rejected == Some(0) {
            let answering = sqlx::query(
                "
                UPDATE telemetry_destination SET store = ?2, history = iif(history IS NULL, NULL, 1 + (SELECT max(sequence) FROM telemetry_batch))
                WHERE name = ?1 AND store IS NOT ?2
                ",
            );
            answering.bind(self.destination).bind(store).execute(&mut *transaction).await?;
        }
        transaction.commit().await?;
        Ok(is_settled)
    }
}
