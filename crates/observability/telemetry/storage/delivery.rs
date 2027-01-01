use core::time::Duration;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::{error::Report, io};

use flate2::bufread::ZlibDecoder;
use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use prost::bytes::Bytes;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sqlx::types::{Json, Text};
use strum::VariantArray;
use tokio::task::spawn_blocking;
use tokio::time::{Instant, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::retention::expire_and_commit;
use super::{StoreError, TelemetryStore, UnixNanos};
use crate::export::{DeliveryError, Destinations, Disposition};
use crate::payload::read;
use crate::{Acceptance, Batch, OtlpExporter, Payload, Protocol, Provenance, Signal};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DESTINATIONS]

#[derive(Debug, Clone, Default)]
pub struct Forwarding {
    pub destinations: BTreeMap<String, OtlpExporter> = BTreeMap::new(),
    pub former: BTreeMap<String, OtlpExporter> = BTreeMap::new(),
    pub interval: Duration = Self::INTERVAL,
}

impl Forwarding {
    pub const INTERVAL: Duration = Duration::from_secs(5);

    #[cfg(feature = "serve")]
    pub(crate) fn exporters(&self) -> impl Iterator<Item = (&String, &OtlpExporter)> { self.destinations.iter().chain(&self.former) }
}

// --- [REPORTS]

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

impl<E> Export<E> {
    pub const fn is_complete(&self) -> bool { self.pending == 0 && self.refused.is_empty() && self.failures.is_empty() }

    pub fn map<F>(self, convert: impl Fn(E) -> F) -> Export<F> {
        let failures = self.failures.into_iter().map(|(signal, error)| (signal, convert(error))).collect();
        Export { failures, ..self }
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize)]
pub struct RefusedBatch {
    pub sequence: i64,
    pub signal: Signal,
    pub records: u64,
    pub reason: String,
}

// --- [QUEUES]

struct Queue<'delivery> {
    store: &'delivery TelemetryStore,
    exporter: &'delivery OtlpExporter,
    destination: &'delivery str,
    signal: Signal,
}

impl Queue<'_> {
    async fn deliver(self, count: u64, now: Timestamp, stop: &CancellationToken) -> (Vec<Result<Option<String>, RefusedBatch>>, Option<(Signal, DeliveryError)>) {
        let (mut answers, started) = (Vec::new(), Instant::now());
        let clock = || now.saturating_add(started.elapsed()).unwrap_or(Timestamp::MAX);
        let within = self.exporter.route(self.signal).timeout.unwrap_or(Destinations::default().timeout);
        let sending = async {
            if !self.exporter.route(self.signal).identify_batches {
                let leaving = sqlx::query(
                    "
                    update telemetry_delivery as own set outcome = 'copied' where (destination, signal) = (?, ?) and outcome is null
                        and exists (select 1 from telemetry_delivery as other where other.batch = own.batch and other.outcome = 'relayed')
                    ",
                );
                leaving.bind(self.destination).bind(Text(self.signal)).execute(self.store.database.writer().await?).await.map_err(StoreError::from)?;
            }
            for _ in (0..count.min(128)).take_while(|_| !stop.is_cancelled()) {
                let Some(claim) = self.claim(clock(), within).await? else { break };
                let answer = timeout(within, self.transmit(&claim)).await.unwrap_or_else(|elapsed| Err(elapsed.into()));
                let settled = self.settle(&claim, &answer, clock()).await;
                answers.push(answer?.map(|accepted| accepted.message));
                settled?;
            }
            Ok::<_, DeliveryError>(())
        };
        let sent = sending.await;
        (answers, sent.err().map(|error| (self.signal, error)))
    }

    async fn claim(&self, now: Timestamp, within: Duration) -> Result<Option<Claim>, StoreError> {
        let mut transaction = self.store.database.begin().await?;
        let next = sqlx::query_as::<_, (i64, Text<Uuid>, UnixNanos, Option<UnixNanos>, bool, Vec<u8>)>(include_str!("claim.sql"));
        let [attempted, available] = [now, now.saturating_add(within.saturating_add(Duration::from_secs(5))).unwrap_or(Timestamp::MAX)].map(UnixNanos::from);
        let next = next.bind(self.destination).bind(Text(self.signal)).bind(attempted).bind(available).fetch_optional(&mut *transaction).await?;
        let Some((batch, Text(id), recorded, received, is_history, payload)) = next else { return Ok(None) };
        let claiming = sqlx::query("update telemetry_destination set claimed = ? where (name, signal) = (?, ?)").bind(batch).bind(self.destination).bind(Text(self.signal));
        claiming.execute(&mut *transaction).await?;
        transaction.commit().await?;
        let provenance = Provenance { id, recorded: recorded.into(), received: received.map(Timestamp::from) };
        Ok(Some(Claim { attempted, batch, is_history, provenance, payload: payload.into() }))
    }

    async fn transmit(&self, claim: &Claim) -> Result<Result<Acceptance, RefusedBatch>, DeliveryError> {
        let (signal, payload, provenance) = (self.signal, claim.payload.clone(), Some(claim.provenance));
        let sending = async {
            let protobuf = spawn_blocking(move || read(ZlibDecoder::new(&*payload))).await.map_err(io::Error::from)??.into();
            self.exporter.send(Payload { signal, protobuf, provenance }).await
        };
        let (records, reason) = match sending.await {
            Ok(accepted @ Acceptance { rejected: 0, .. }) => return Ok(Ok(Acceptance { store: accepted.store.filter(|_| self.exporter.route(signal).identify_batches), ..accepted })),
            Ok(Acceptance { rejected, message, .. }) => (rejected, message.unwrap_or_default()),
            Err(error) if error.disposition() == Disposition::Refused => {
                let batch = read(ZlibDecoder::new(&*claim.payload)).ok().and_then(|protobuf| Batch::decode(signal, Protocol::HttpProtobuf, &protobuf).ok());
                (batch.map_or(1, |batch| batch.record_count() as u64), Report::new(error).to_string())
            }
            Err(error) => return Err(error),
        };
        Ok(Err(RefusedBatch { sequence: claim.batch, signal, records, reason }))
    }

    async fn settle(&self, claim: &Claim, answer: &Result<Result<Acceptance, RefusedBatch>, DeliveryError>, now: Timestamp) -> Result<(), StoreError> {
        let (outcome, store, failure, available) = match answer {
            Ok(Ok(Acceptance { store: None, .. })) => (Some("accepted"), None, None, None),
            Ok(Ok(Acceptance { store, .. })) => (Some(claim.provenance.received.map_or("relayed", |_| "copied")), store.map(Text), None, None),
            Ok(Err(refused)) => (Some("refused"), None, Some(refused.reason.clone()), None),
            Err(error) => {
                let after = if let Disposition::Retryable { after } = error.disposition() { after } else { Duration::ZERO };
                (None, None, Some(Report::new(error).to_string()), Some(UnixNanos::from(now.saturating_add(after).unwrap_or(Timestamp::MAX))))
            }
        };
        let mut transaction = self.store.database.begin().await?;
        let settling = sqlx::query(include_str!("settlement.sql")).bind(self.destination).bind(Text(self.signal)).bind(claim.attempted).bind(outcome).bind(store).bind(claim.batch);
        settling.bind(claim.is_history).bind(failure).bind(available).execute(&mut *transaction).await?;
        Ok(transaction.commit().await?)
    }
}

struct Claim {
    attempted: UnixNanos,
    batch: i64,
    is_history: bool,
    provenance: Provenance,
    payload: Bytes,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn subscribe(
        &self,
        destinations: impl IntoIterator<Item = (String, Destinations)>,
        environment: impl IntoIterator<Item = (OsString, OsString)>,
        now: Timestamp,
    ) -> Result<Forwarding, DeliveryError> {
        let environment = environment.into_iter().collect::<Vec<_>>();
        let exporter = |destinations: &Destinations| OtlpExporter::new(destinations, environment.iter().cloned());
        let declared = destinations.into_iter().map(|(name, destinations)| {
            let store = destinations.base.as_ref().filter(|_| destinations.identify_batches).map(|store| store.endpoint.to_string());
            Ok::<_, DeliveryError>(((name.clone(), store), (name, exporter(&destinations)?)))
        });
        let (declared, destinations) = declared.collect::<Result<(Vec<_>, BTreeMap<_, _>), _>>()?;
        let mut transaction = self.begin().await?;
        let former = sqlx::query_as::<_, (String, Text<Url>)>(include_str!("subscriptions.sql")).bind(Json(&declared)).bind(Json(Signal::VARIANTS));
        let former = former.fetch_all(&mut *transaction).await.map_err(StoreError::from)?;
        expire_and_commit(transaction, now).await.map_err(StoreError::from)?;
        let former = former.into_iter().map(|(name, Text(endpoint))| Ok::<_, DeliveryError>((name, exporter(&Destinations::of_store(endpoint))?)));
        Ok(Forwarding { destinations, former: former.collect::<Result<_, _>>()?, .. })
    }

    pub async fn deliver(&self, exporter: &OtlpExporter, destination: &str, now: Timestamp) -> Result<Export, StoreError> {
        self.deliver_until(exporter, destination, now, &CancellationToken::new()).await
    }

    pub(crate) async fn deliver_until(&self, exporter: &OtlpExporter, destination: &str, now: Timestamp, stop: &CancellationToken) -> Result<Export, StoreError> {
        let owed = async || {
            let owed = sqlx::query_as::<_, (Text<Signal>, u64)>("select signal, count(*) from telemetry_owed where destination = ? group by signal");
            owed.bind(destination).fetch_all(&self.database.reader().await?).await.map_err(StoreError::from)
        };
        let active = owed().await?;
        if !active.is_empty() {
            self.expire(now).await?;
        }
        let queues = active.into_iter().map(async |(Text(signal), count)| Queue { store: self, exporter, destination, signal }.deliver(count, now, stop).await);
        let (answers, failures): (Vec<_>, Vec<_>) = join_all(queues).await.into_iter().unzip();
        let (accepted, refused): (Vec<_>, Vec<_>) = answers.into_iter().flatten().partition_result();
        let pending = owed().await?.iter().map(|(_, count)| count).sum();
        Ok(Export { accepted: accepted.len() as u64, pending, warnings: accepted.into_iter().flatten().collect(), refused, failures: failures.into_iter().flatten().collect() })
    }
}
