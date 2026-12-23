use std::io::ErrorKind;
use std::path::Path;

use futures::{Stream, StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use opentelemetry::trace::TraceId;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use sqlx::error::BoxDynError;
use sqlx::sqlite::{SqliteAutoVacuum, SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow};
use sqlx::types::{Json, Text};
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

use super::{Retention, Selection, StoreError, StoredBatch, WriteResult};
use crate::signals::{Batch, Encoding};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TelemetryStore {
    access: Access,
}

#[derive(Debug, Clone)]
enum Access {
    Writable { writer: SqlitePool, readers: SqlitePool, retention: Retention },
    ReadOnly(Option<SqlitePool>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn open(path: &Path, retention: Retention) -> Result<Self, StoreError> {
        let failed = |source| StoreError::Open { path: path.to_owned(), source };
        let file = std::path::absolute(path).map_err(|source| failed(source.into()))?;
        let options = SqliteConnectOptions::new().filename(file);
        let writable = options.clone().create_if_missing(true).auto_vacuum(SqliteAutoVacuum::Full).journal_mode(SqliteJournalMode::Wal);
        let writer = SqlitePoolOptions::new().max_connections(1).connect_with(writable).await.map_err(failed)?;
        sqlx::raw_sql(include_str!("sqlite.sql")).execute(&writer).await.map_err(failed)?;
        let readers = SqlitePool::connect_lazy_with(options.read_only(true));
        Ok(Self { access: Access::Writable { writer, readers, retention } })
    }

    pub async fn open_read_only(path: &Path) -> Result<Self, StoreError> {
        let failed = |source| StoreError::Open { path: path.to_owned(), source };
        let file = std::path::absolute(path).map_err(|source| failed(source.into()))?;
        let readers = match fs_err::tokio::metadata(&file).await {
            Ok(_) => Some(SqlitePoolOptions::new().connect_with(SqliteConnectOptions::new().filename(file).read_only(true)).await.map_err(failed)?),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(failed(error.into())),
        };
        Ok(Self { access: Access::ReadOnly(readers) })
    }

    const fn readers(&self) -> Option<&SqlitePool> {
        match &self.access {
            Access::Writable { readers, .. } => Some(readers),
            Access::ReadOnly(readers) => readers.as_ref(),
        }
    }

    const fn writable(&self) -> Result<(&SqlitePool, Retention), StoreError> {
        match &self.access {
            Access::Writable { writer, retention, .. } => Ok((writer, *retention)),
            Access::ReadOnly(_) => Err(StoreError::ReadOnly),
        }
    }

    pub async fn record(&self, batch: &Batch, received: Timestamp, identity: Option<Uuid>) -> Result<WriteResult, StoreError> {
        let (writer, retention) = self.writable()?;
        let Some([first, last]) = batch.time_range(received) else { return Ok(WriteResult::default()) };
        let (bytes, limit) = (batch.encoded_len(), retention.bytes.get());
        (bytes as u64 <= limit).ok_or(StoreError::TooLarge { bytes, limit })?;
        let oldest = time_key(received.checked_sub(retention.age).unwrap_or(Timestamp::MIN));
        let mut transaction = writer.begin().await?;
        let sequence = sqlx::query_scalar(
            "
            INSERT OR REPLACE INTO telemetry_batches (signal, identity, received, first_measurement, last_measurement, payload)
            SELECT ?1, ?2, ?3, ?4, ?5, ?6
            WHERE NOT EXISTS (SELECT 1 FROM telemetry_batches WHERE signal = ?1 AND identity = ?2 AND payload = ?6 AND received >= ?7)
            RETURNING sequence
            ",
        )
        .bind(Text(batch.signal()))
        .bind(identity.map(Text))
        .bind(time_key(received))
        .bind(time_key(first))
        .bind(time_key(last))
        .bind(batch.encode(Encoding::Protobuf).map_err(|source| sqlx::Error::Encode(Box::new(source)))?)
        .bind(oldest)
        .fetch_optional(&mut *transaction)
        .await?;
        let evicted = sqlx::query(
            "
            WITH RECURSIVE excess (sequence, batches, bytes) AS (
                SELECT 0, count(*) - ?2, sum(octet_length(payload)) - ?3 FROM telemetry_batches WHERE received >= ?1
                UNION ALL
                SELECT oldest.sequence, batches - 1, bytes - octet_length(payload)
                FROM excess JOIN telemetry_batches AS oldest
                    ON oldest.sequence = (SELECT min(sequence) FROM telemetry_batches WHERE sequence > excess.sequence AND received >= ?1)
                WHERE batches > 0 OR bytes > 0
            )
            DELETE FROM telemetry_batches WHERE received < ?1 OR sequence IN (SELECT sequence FROM excess)
            ",
        )
        .bind(oldest)
        .bind(retention.batches.get())
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .execute(&mut *transaction)
        .await?
        .rows_affected();
        transaction.commit().await?;
        Ok(WriteResult { sequence, evicted })
    }

    pub(super) async fn read(&self, at: Timestamp, selection: &Selection) -> Result<Vec<StoredBatch>, StoreError> {
        self.selected(at, selection).take(selection.limit.get() as usize).try_collect().await
    }

    pub(crate) fn selected(&self, at: Timestamp, selection: &Selection) -> impl Stream<Item = Result<StoredBatch, StoreError>> {
        let resource = selection
            .resource
            .values()
            .filter_map(|value| match value {
                Value::StringValue(text) if !text.is_empty() && !text.contains('\0') => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        stream::iter(self.readers().map(|readers| {
            sqlx::query(
                "
            SELECT sequence, received, signal, payload FROM telemetry_batches
            WHERE sequence < ?1 AND received <= ?2 AND ifnull(first_measurement, received) <= ?3 AND ifnull(last_measurement, received) >= ?4
              AND (json_array_length(?5) = 0 OR signal IN (SELECT value FROM json_each(?5)))
              AND ifnull(instr(payload, ?6), TRUE)
              AND NOT EXISTS (SELECT 1 FROM json_each(?7) WHERE NOT instr(payload, CAST(value AS BLOB)))
            ORDER BY sequence DESC
            ",
            )
            .bind(selection.before.unwrap_or(i64::MAX))
            .bind(time_key(at))
            .bind(time_key(*selection.range.end()))
            .bind(time_key(*selection.range.start()))
            .bind(Json(&selection.signals))
            .bind(selection.trace.map(TraceId::to_bytes))
            .bind(Json(resource))
            .try_map(|row: SqliteRow| {
                let sequence = row.try_get("sequence")?;
                stored(&row, sequence).map_err(|source| sqlx::Error::ColumnDecode { index: format!("values of batch {sequence}"), source })
            })
            .fetch(readers)
        }))
        .flatten()
        .err_into()
        .try_filter_map(async |mut record: StoredBatch| Ok(record.batch.retain_selected(selection, record.received).then_some(record)))
    }
}

// --- [ROWS]

fn time_key(at: Timestamp) -> [u8; 16] { (at.as_nanosecond() ^ i128::MIN).to_be_bytes() }

fn stored(row: &SqliteRow, sequence: i64) -> Result<StoredBatch, BoxDynError> {
    let received = Timestamp::from_nanosecond(i128::from_be_bytes(row.try_get("received")?) ^ i128::MIN)?;
    let batch = Batch::decode(row.try_get::<Text<_>, _>("signal")?.0, Encoding::Protobuf, row.try_get("payload")?)?;
    Ok(StoredBatch { sequence, received, batch })
}
