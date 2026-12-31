use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::bufread::{ZlibDecoder, ZlibEncoder};
use jiff::Timestamp;
use prost::bytes::Bytes;
use sqlx::types::{Json, Text};
use sqlx::{Row, Transaction};
use sqlx_sqlite::{Sqlite, SqliteExecutor, SqliteRow};
use tokio::{sync::watch, task::spawn_blocking};
use uuid::Uuid;

use self::records::index_batch;
use self::retention::expire_and_commit;
use crate::protocol::encoding::read;
use crate::{Batch, Protocol, Signal};

// --- [MODULES] -------------------------------------------------------------------------

mod database;
#[cfg(feature = "export")]
mod delivery;
mod journal;
mod queries;
mod records;
mod retention;
mod subscriptions;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TelemetryStore {
    database: Database,
    arrivals: watch::Sender<i64>,
}

#[derive(Clone, Copy)]
pub(crate) struct Receipt<'source> {
    pub(crate) identity: Option<Uuid> = None,
    pub(crate) received: Timestamp,
    pub(crate) origin: Timestamp,
    pub(crate) refresh: bool = false,
    pub(crate) checkpoint: Option<(&'source str, &'source str)> = None,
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
    #[error("query the shared observation store")]
    Receiver(#[source] Box<dyn core::error::Error + Send + Sync>),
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
            Self::Displaced { .. } => ErrorKind::Interrupted,
            Self::Open { .. } | Self::Receiver(_) | Self::Database { .. } => ErrorKind::Other,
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
        let receipt = Receipt { identity, received, origin: received, refresh: true, .. };
        self.record_encoded(batch, batch.encode(Protocol::HttpProtobuf).map_err(encoding)?.into(), received, receipt, destinations).await
    }

    pub(crate) async fn record_encoded(&self, batch: &Batch, message: Bytes, now: Timestamp, receipt: Receipt<'_>, destinations: &[&str]) -> Result<Option<i64>, StoreError> {
        let Receipt { identity, received, origin, refresh, checkpoint } = receipt;
        if batch.is_empty() && checkpoint.is_none() {
            return Ok(None);
        }
        let compressed = spawn_blocking(move || read(ZlibEncoder::new(&*message, Compression::new(3))));
        let rows = batch.rows(received);
        let payload = compressed.await.unwrap_or_else(|stopped| Err(stopped.into())).map_err(sqlx::Error::Io)?;
        let (signal, mut transaction) = (Text(batch.signal()), self.begin().await?);
        if let Some((source, position)) = checkpoint {
            let saved = sqlx::query("INSERT INTO telemetry_checkpoint (source, position) VALUES (?, ?) ON CONFLICT DO UPDATE SET position = excluded.position");
            saved.bind(source).bind(position).execute(&mut *transaction).await?;
        }
        if rows.is_empty() {
            expire_and_commit(transaction, now).await?;
            return Ok(None);
        }
        let limit = sqlx::query_scalar::<_, Option<u64>>("SELECT bytes FROM retention WHERE subject = ?").bind(signal).fetch_one(&mut *transaction).await?;
        let bytes = payload.len() as u64;
        limit.filter(|limit| bytes > *limit).map_or(Ok(()), |limit| Err(StoreError::Oversized { signal: batch.signal(), limit }))?;
        let stored = sqlx::query_as::<_, (i64, bool)>(
            "
            DELETE FROM telemetry_delivery WHERE outcome IS NULL AND destination IN (SELECT value FROM json_each(?9)) AND batch IN (
                SELECT sequence FROM telemetry_batch WHERE (signal, identity) = (?1, ?2) AND payload <> ?3 AND (?5 OR coalesce(origin, received) <= ?8)
            );
            DELETE FROM telemetry_batch WHERE (signal, identity) = (?1, ?2) AND payload <> ?3 AND (?5 OR coalesce(origin, received) <= ?8);
            INSERT INTO telemetry_batch (signal, identity, payload, received, first, last, origin) VALUES (?1, ?2, ?3, ?4, ?6, ?7, ?8)
            ON CONFLICT (signal, identity) DO UPDATE SET refreshed = iif(?5, max(retention_start, excluded.received), refreshed),
                origin = max(coalesce(origin, received), excluded.origin)
            WHERE payload = excluded.payload
            RETURNING sequence, NOT EXISTS (SELECT 1 FROM telemetry_source WHERE batch = sequence);
            ",
        );
        let stored = stored.bind(signal).bind(Text(identity.unwrap_or_else(Uuid::now_v7))).bind(payload).bind(UnixNanos::from(received));
        let stored = stored.bind(refresh).bind(rows.iter().map(|row| row.first).min()).bind(rows.iter().map(|row| row.last).max());
        let Some((sequence, is_new)) = stored.bind(UnixNanos::from(origin)).bind(Json(destinations)).fetch_optional(&mut *transaction).await? else { return Ok(None) };
        if is_new {
            index_batch(&mut transaction, sequence, &rows).await?;
        }
        let owed = sqlx::query(
            "
            INSERT OR IGNORE INTO telemetry_destination (name, signal) SELECT value, ?2 FROM json_each(?4);
            DELETE FROM telemetry_delivery
            WHERE batch = ?1 AND destination IN (SELECT value FROM json_each(?4)) AND (outcome = 'copied' OR (outcome = 'relayed' AND NOT ?5));
            INSERT OR IGNORE INTO telemetry_delivery (batch, signal, destination, bytes) SELECT ?1, ?2, value, ?3 FROM json_each(?4);
            ",
        );
        owed.bind(sequence).bind(signal).bind(bytes.cast_signed()).bind(Json(destinations)).bind(refresh).execute(&mut *transaction).await?;
        expire_and_commit(transaction, now).await?;
        self.arrivals.send_modify(|latest| *latest = sequence.max(*latest));
        Ok(is_new.then_some(sequence))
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

fn encoding(source: serde_json::Error) -> sqlx::Error { sqlx::Error::Encode(source.into()) }

fn decode_stored_batch(row: &SqliteRow) -> sqlx::Result<Batch> {
    let Text(signal) = row.try_get("signal")?;
    let message = read(ZlibDecoder::new(row.try_get::<&[u8], _>("payload")?))?;
    Batch::decode(signal, Protocol::HttpProtobuf, &message).map_err(sqlx::Error::Decode)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::database::{Database, UnixNanos};
#[cfg(feature = "export")]
pub use self::delivery::{Export, RefusedBatch};
pub use self::journal::JournalEntry;
pub use self::queries::{
    BatchFilter, CopyFilter, CopyUsage, ErrorFilter, ErrorGroup, Exception, Filter, FilterVisitor, Latency, Omitted, Page, Query, QueryKind, QueryReport, QueueFilter, QueueStatus, ReleaseFilter,
    ReleaseStatistics, RequestPeriod, RequestSource, RouteFilter, RouteStatistics, Sample, SeriesFilter, ServiceFilter, StoredBatch, StoredSeries, Trace, TraceEvent, TraceFilter, TraceSpan,
};
pub use self::retention::Retention;
pub use self::subscriptions::Subscription;
