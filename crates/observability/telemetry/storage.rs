use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::bufread::{ZlibDecoder, ZlibEncoder};
use jiff::Timestamp;
use sqlx::types::{Json, Text};
use sqlx::{Row, Transaction};
use sqlx_sqlite::{Sqlite, SqliteExecutor, SqliteRow};
use tokio::{sync::watch, task::spawn_blocking};
use uuid::Uuid;

use self::records::index_batch;
use self::retention::expire_and_commit;
use crate::payload::read;
use crate::{Batch, Payload, Protocol, Provenance, Signal};

// --- [MODULES] -------------------------------------------------------------------------

mod database;
#[cfg(feature = "export")]
mod delivery;
mod journal;
mod queries;
mod records;
mod retention;
mod stack_traces;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TelemetryStore {
    database: Database,
    arrivals: watch::Sender<i64>,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    #[error("open observation store `{}`: {error}", path.display())]
    Open {
        path: PathBuf,
        #[source]
        error: sqlx::Error,
    },
    #[error("observation query: {0}")]
    Query(String),
    #[error("no shared observation store {}", if .0.is_empty() { "is named".to_owned() } else { format!("answers {}", .0.join(", ")) })]
    Unanswered(Vec<String>),
    #[error("the compressed {signal} batch exceeds its retention limit of {limit} bytes")]
    Oversized { signal: Signal, limit: u64 },
    #[error("telemetry delivery {sequence} was claimed by another sender before settlement")]
    Displaced { sequence: i64 },
    #[error("query the observation store: {error}")]
    Database {
        #[source]
        error: sqlx::Error,
    },
}

impl StoreError {
    pub const fn kind(&self) -> ErrorKind {
        match self {
            Self::Query(_) | Self::Oversized { .. } => ErrorKind::InvalidInput,
            Self::Unanswered(stores) if stores.is_empty() => ErrorKind::InvalidInput,
            Self::Displaced { .. } => ErrorKind::Interrupted,
            Self::Open { .. } | Self::Unanswered(_) | Self::Database { .. } => ErrorKind::Other,
        }
    }
}

impl From<sqlx::Error> for StoreError {
    fn from(error: sqlx::Error) -> Self { Self::Database { error } }
}

impl TelemetryStore {
    pub fn new(path: &Path) -> Self {
        let database = Database::new(path, include_str!("storage.sql")).with_derived_schema(include_str!("storage/index.sql"));
        Self { database, arrivals: watch::Sender::new(0) }
    }

    pub async fn identity(&self) -> Result<Uuid, StoreError> {
        let Text(identity) = sqlx::query_scalar("SELECT identity FROM telemetry_store").fetch_one(self.database.writer().await?).await?;
        Ok(identity)
    }

    pub async fn record(&self, batch: &Batch, received: Timestamp, identity: Option<Uuid>, destinations: &[&str]) -> Result<Option<i64>, StoreError> {
        let provenance = identity.map(|id| Provenance { id, recorded: received, received: Some(received) });
        self.write(batch, Payload { provenance, ..Payload::from(batch) }, received, None, destinations).await
    }

    pub(crate) async fn write(&self, batch: &Batch, payload: Payload, now: Timestamp, checkpoint: Option<(&str, &str)>, destinations: &[&str]) -> Result<Option<i64>, StoreError> {
        let Payload { signal, protobuf, provenance } = payload;
        let packing = spawn_blocking(move || Ok::<_, io::Error>((Uuid::new_v5(&Uuid::nil(), &protobuf), read(ZlibEncoder::new(&*protobuf, Compression::new(3)))?)));
        let is_relayed = provenance.is_some_and(|stated| stated.received.is_none());
        let received = provenance.and_then(|stated| stated.received).map_or(now, |received| received.min(now));
        let rows = batch.rows(received);
        let last = rows.iter().map(|row| row.last).max();
        let (digest, content) = packing.await.unwrap_or_else(|stopped| Err(stopped.into())).map_err(sqlx::Error::Io)?;
        let own = || Provenance { id: Uuid::new_v5(&digest, &last.map_or(received, Timestamp::from).as_nanosecond().to_be_bytes()), recorded: now, received: None };
        let Provenance { id, recorded, .. } = provenance.unwrap_or_else(own);
        let bytes = content.len() as u64;
        let mut transaction = self.begin().await?;
        let saving = "INSERT INTO telemetry_checkpoint (source, position) SELECT value ->> 0, value ->> 1 FROM json_each(?) WHERE TRUE ON CONFLICT DO UPDATE SET position = excluded.position";
        sqlx::query(saving).bind(Json(checkpoint.as_slice())).execute(&mut *transaction).await?;
        if rows.is_empty() {
            expire_and_commit(transaction, now).await?;
            return Ok(None);
        }
        let exceeded = sqlx::query_scalar::<_, u64>("SELECT bytes FROM retention WHERE subject = ? AND bytes < ?").bind(Text(signal)).bind(bytes.cast_signed());
        exceeded.fetch_optional(&mut *transaction).await?.map_or(Ok(()), |limit| Err(StoreError::Oversized { signal, limit }))?;
        let storing = sqlx::query_as::<_, (i64, bool)>(
            "
            DELETE FROM telemetry_delivery WHERE outcome IS NULL AND destination IN (SELECT value FROM json_each(?5)) AND batch IN (
                SELECT sequence FROM telemetry_batch WHERE (signal, identity) = (?1, ?2) AND payload <> ?3 AND recorded <= ?4
            );
            DELETE FROM telemetry_batch WHERE (signal, identity) = (?1, ?2) AND payload <> ?3 AND recorded <= ?4;
            INSERT INTO telemetry_batch (signal, identity, payload, recorded, received, first, last) VALUES (?1, ?2, ?3, ?4, ?6, ?7, ?8)
            ON CONFLICT (signal, identity) DO UPDATE SET refreshed = max(retention_start, excluded.received), recorded = max(recorded, excluded.recorded) WHERE payload = excluded.payload
            RETURNING sequence, NOT EXISTS (SELECT 1 FROM telemetry_source WHERE batch = sequence);
            ",
        );
        let storing = storing.bind(Text(signal)).bind(Text(id)).bind(content).bind(UnixNanos::from(recorded)).bind(Json(destinations)).bind(UnixNanos::from(received));
        let storing = storing.bind(rows.iter().map(|row| row.first).min()).bind(last);
        let Some((sequence, is_new)) = storing.fetch_optional(&mut *transaction).await? else { return Ok(None) };
        if is_new {
            index_batch(&mut transaction, sequence, &rows).await?;
        }
        let owed = sqlx::query(
            "
            DELETE FROM telemetry_delivery WHERE batch = ?1 AND destination IN (SELECT value FROM json_each(?2)) AND (outcome = 'copied' OR (outcome = 'relayed' AND ?5));
            INSERT OR IGNORE INTO telemetry_destination (name, signal) SELECT value, ?3 FROM json_each(?2);
            INSERT OR IGNORE INTO telemetry_delivery (batch, signal, destination, bytes) SELECT ?1, ?3, value, ?4 FROM json_each(?2);
            ",
        );
        owed.bind(sequence).bind(Json(destinations)).bind(Text(signal)).bind(bytes.cast_signed()).bind(is_relayed).execute(&mut *transaction).await?;
        expire_and_commit(transaction, now).await?;
        self.arrivals.send_modify(|latest| *latest = sequence.max(*latest));
        Ok(is_new.then_some(sequence))
    }

    pub async fn abandon(&self, destination: &str, now: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.begin().await?;
        sqlx::query("DELETE FROM telemetry_destination WHERE name = ?").bind(destination).execute(&mut *transaction).await?;
        Ok(expire_and_commit(transaction, now).await?)
    }

    async fn begin(&self) -> Result<Transaction<'static, Sqlite>, StoreError> {
        loop {
            let mut transaction = self.database.writer().await?.begin_with("BEGIN IMMEDIATE").await?;
            let Some(row) = previous_unindexed_batch(&mut *transaction).await? else { break Ok(transaction) };
            let batch = decode_stored_batch(&row)?;
            index_batch(&mut transaction, row.try_get("sequence")?, &batch.rows(row.try_get::<UnixNanos, _>("received")?.into())).await?;
            transaction.commit().await?;
        }
    }

    async fn snapshot(&self) -> Result<Transaction<'static, Sqlite>, StoreError> {
        let mut snapshot = self.database.reader().await?.begin().await?;
        let unindexed = previous_unindexed_batch(&mut *snapshot).await?;
        if unindexed.is_none() {
            return Ok(snapshot);
        }
        drop(snapshot);
        self.begin().await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn previous_unindexed_batch(database: impl SqliteExecutor<'_>) -> sqlx::Result<Option<SqliteRow>> {
    let earlier = "SELECT sequence, signal, received, payload FROM telemetry_batch WHERE sequence < ifnull((SELECT min(batch) FROM telemetry_source), 1 << 62) ORDER BY sequence DESC LIMIT 1";
    sqlx::query(earlier).fetch_optional(database).await
}

fn decode_stored_batch(row: &SqliteRow) -> sqlx::Result<Batch> {
    let Text(signal) = row.try_get("signal")?;
    let message = read(ZlibDecoder::new(row.try_get::<&[u8], _>("payload")?))?;
    Batch::decode(signal, Protocol::HttpProtobuf, &message).map_err(sqlx::Error::Decode)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::database::{Database, UnixNanos};
#[cfg(feature = "export")]
pub use self::delivery::{Export, Forwarding, RefusedBatch, Subscription};
pub use self::journal::JournalEntry;
pub use self::queries::{
    AnyFilter, AnyRecord, BatchFilter, CopyFilter, CopyUsage, ErrorFilter, ErrorGroup, Exception, Filter, Latency, Omitted, Page, Query, QueryKind, QueueFilter, QueueStatus, ReleaseFilter,
    ReleaseStatistics, RequestPeriod, RequestSource, RouteFilter, RouteStatistics, Sample, SeriesFilter, ServiceFilter, StoredBatch, StoredSeries, Trace, TraceEvent, TraceFilter, TraceSpan,
};
pub use self::retention::Retention;
