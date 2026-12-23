use core::num::NonZero;
use core::ops::RangeInclusive;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;

use futures::{Stream, StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use opentelemetry::trace::TraceId;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::resource::v1::Resource;
use serde::Serialize;
use sqlx::error::BoxDynError;
use sqlx::sqlite::{SqliteAutoVacuum, SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow};
use sqlx::types::{Json, Text};
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

use crate::availability::{Probe, Reading};
use crate::errors::HistoryFailure;
use crate::otlp::{Batch, Signal, metrics_data};
use crate::records::timestamp;

// --- [API] ------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Retention {
    pub age: Duration,
    pub batches: NonZero<u32>,
    pub bytes: NonZero<u64>,
}

#[derive(Debug, Clone)]
pub struct History {
    access: Access,
}

#[derive(Debug, Clone)]
enum Access {
    Writable { writer: SqlitePool, readers: SqlitePool, retention: Retention },
    ReadOnly(Option<SqlitePool>),
}

#[derive(Debug, Serialize)]
pub struct Recorded {
    pub sequence: i64,
    pub received: Timestamp,
    pub batch: Batch,
}

#[derive(Debug, Clone)]
pub struct Query {
    pub range: RangeInclusive<Timestamp>,
    pub signals: Vec<Signal>,
    pub resource: BTreeMap<String, Value>,
    pub trace: Option<TraceId>,
    pub before: Option<i64>,
    pub limit: NonZero<u32>,
}

#[derive(Debug, Default, Serialize)]
pub struct Retained {
    pub sequence: Option<i64>,
    pub evicted: u64,
}

#[derive(Debug, sqlx::FromRow)]
pub struct Notification {
    pub sequence: i64,
    pub delivery: String,
    pub payload: String,
}

impl History {
    pub async fn open(path: &Path, retention: Retention) -> Result<Self, HistoryFailure> {
        let failed = |source| HistoryFailure::Open { path: path.to_owned(), source };
        let file = std::path::absolute(path).map_err(|source| failed(source.into()))?;
        let options = SqliteConnectOptions::new().filename(file);
        let writable = options.clone().create_if_missing(true).auto_vacuum(SqliteAutoVacuum::Full).journal_mode(SqliteJournalMode::Wal);
        let writer = SqlitePoolOptions::new().max_connections(1).connect_with(writable).await.map_err(failed)?;
        sqlx::raw_sql(include_str!("history.sql")).execute(&writer).await.map_err(failed)?;
        let readers = SqlitePool::connect_lazy_with(options.read_only(true));
        Ok(Self { access: Access::Writable { writer, readers, retention } })
    }

    pub async fn open_read_only(path: &Path) -> Result<Self, HistoryFailure> {
        let failed = |source| HistoryFailure::Open { path: path.to_owned(), source };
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

    const fn writable(&self) -> Result<(&SqlitePool, Retention), HistoryFailure> {
        match &self.access {
            Access::Writable { writer, retention, .. } => Ok((writer, *retention)),
            Access::ReadOnly(_) => Err(HistoryFailure::ReadOnly),
        }
    }

    pub async fn record(&self, batch: &Batch, received: Timestamp, identity: Option<Uuid>) -> Result<Retained, HistoryFailure> {
        let (writer, retention) = self.writable()?;
        let Some([first, last]) = batch.extent(received) else { return Ok(Retained::default()) };
        let (bytes, limit) = (batch.encoded_len(), retention.bytes.get());
        (bytes as u64 <= limit).ok_or(HistoryFailure::TooLarge { bytes, limit })?;
        let oldest = time_key(received.checked_sub(retention.age).unwrap_or(Timestamp::MIN));
        let mut transaction = writer.begin().await?;
        let sequence = sqlx::query_scalar(
            "
            INSERT OR REPLACE INTO observations (signal, identity, received, first_measurement, last_measurement, payload)
            SELECT ?1, ?2, ?3, ?4, ?5, ?6
            WHERE NOT EXISTS (SELECT 1 FROM observations WHERE signal = ?1 AND identity = ?2 AND payload = ?6 AND received >= ?7)
            RETURNING sequence
            ",
        )
        .bind(Text(batch.signal()))
        .bind(identity.map(Text))
        .bind(time_key(received))
        .bind(time_key(first))
        .bind(time_key(last))
        .bind(batch.encode())
        .bind(oldest)
        .fetch_optional(&mut *transaction)
        .await?;
        let evicted = sqlx::query(
            "
            WITH RECURSIVE excess (sequence, batches, bytes) AS (
                SELECT 0, count(*) - ?2, sum(octet_length(payload)) - ?3 FROM observations WHERE received >= ?1
                UNION ALL
                SELECT oldest.sequence, batches - 1, bytes - octet_length(payload)
                FROM excess JOIN observations AS oldest
                    ON oldest.sequence = (SELECT min(sequence) FROM observations WHERE sequence > excess.sequence AND received >= ?1)
                WHERE batches > 0 OR bytes > 0
            )
            DELETE FROM observations WHERE received < ?1 OR sequence IN (SELECT sequence FROM excess)
            ",
        )
        .bind(oldest)
        .bind(retention.batches.get())
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .execute(&mut *transaction)
        .await?
        .rows_affected();
        transaction.commit().await?;
        Ok(Retained { sequence, evicted })
    }

    pub async fn read(&self, at: Timestamp, query: &Query) -> Result<Vec<Recorded>, HistoryFailure> { self.selected(at, query).take(query.limit.get() as usize).try_collect().await }

    pub async fn probes(&self, at: Timestamp, range: RangeInclusive<Timestamp>, probe: Probe<'_>) -> Result<Vec<Reading>, HistoryFailure> {
        let resource = probe.resource().map(|(name, value)| (name.to_owned(), Value::StringValue(value.to_owned()))).into();
        let query = Query { range, signals: vec![Signal::Logs], resource, trace: None, before: None, limit: NonZero::<u32>::MAX };
        self.selected(at, &query).map_ok(|record| record.batch.probes(probe).collect::<Vec<_>>()).try_concat().await
    }

    pub(crate) fn selected(&self, at: Timestamp, query: &Query) -> impl Stream<Item = Result<Recorded, HistoryFailure>> {
        let resource = query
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
            SELECT sequence, received, signal, payload FROM observations
            WHERE sequence < ?1 AND received <= ?2 AND ifnull(first_measurement, received) <= ?3 AND ifnull(last_measurement, received) >= ?4
              AND (json_array_length(?5) = 0 OR signal IN (SELECT value FROM json_each(?5)))
              AND ifnull(instr(payload, ?6), TRUE)
              AND NOT EXISTS (SELECT 1 FROM json_each(?7) WHERE NOT instr(payload, CAST(value AS BLOB)))
            ORDER BY sequence DESC
            ",
            )
            .bind(query.before.unwrap_or(i64::MAX))
            .bind(time_key(at))
            .bind(time_key(*query.range.end()))
            .bind(time_key(*query.range.start()))
            .bind(Json(&query.signals))
            .bind(query.trace.map(TraceId::to_bytes))
            .bind(Json(resource))
            .try_map(|row: SqliteRow| {
                let sequence = row.try_get("sequence")?;
                stored(&row, sequence).map_err(|source| sqlx::Error::ColumnDecode { index: format!("values of observation {sequence}"), source })
            })
            .fetch(readers)
        }))
        .flatten()
        .err_into()
        .try_filter_map(async |mut record: Recorded| Ok(record.batch.select(query, record.received).then_some(record)))
    }

    pub async fn advance_alert(&self, identity: &str, through: Timestamp, firing: bool, payload: &str) -> Result<(), HistoryFailure> {
        let (writer, _) = self.writable()?;
        let mut transaction = writer.begin().await?;
        sqlx::query(
            "
            INSERT INTO objective_notifications (identity, payload)
            SELECT ?1, ?4 WHERE ?3 <> ifnull((SELECT iif(through < ?2, firing, ?3) FROM objective_state WHERE identity = ?1), FALSE);
            INSERT INTO objective_state (identity, through, firing) VALUES (?1, ?2, ?3)
            ON CONFLICT (identity) DO UPDATE SET through = excluded.through, firing = excluded.firing WHERE excluded.through > through;
            ",
        )
        .bind(identity)
        .bind(time_key(through))
        .bind(firing)
        .bind(payload)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(())
    }

    pub async fn pending_alert(&self, identity: &str) -> Result<Option<Notification>, HistoryFailure> {
        match self.readers() {
            Some(readers) =>
                Ok(sqlx::query_as("SELECT sequence, delivery, payload FROM objective_notifications WHERE identity = ? ORDER BY sequence LIMIT 1").bind(identity).fetch_optional(readers).await?),
            None => Ok(None),
        }
    }

    pub async fn acknowledge_alert(&self, sequence: i64) -> Result<(), HistoryFailure> {
        let (writer, _) = self.writable()?;
        sqlx::query("DELETE FROM objective_notifications WHERE sequence = ?").bind(sequence).execute(writer).await?;
        Ok(())
    }
}

// --- [ROWS] -----------------------------------------------------------------------------

fn time_key(at: Timestamp) -> [u8; 16] { (at.as_nanosecond() ^ i128::MIN).to_be_bytes() }

fn stored(row: &SqliteRow, sequence: i64) -> Result<Recorded, BoxDynError> {
    let received = Timestamp::from_nanosecond(i128::from_be_bytes(row.try_get("received")?) ^ i128::MIN)?;
    let batch = Batch::decode(row.try_get::<Text<_>, _>("signal")?.0, row.try_get("payload")?)?;
    Ok(Recorded { sequence, received, batch })
}

// --- [SELECTION] ------------------------------------------------------------------------

fn measured(start: u64, end: u64, received: Timestamp) -> [Timestamp; 2] {
    match (timestamp(start), timestamp(end)) {
        (Some(start), Some(end)) => [start.min(end), start.max(end)],
        (Some(at), None) | (None, Some(at)) => [at, at],
        (None, None) => [received, received],
    }
}

fn prune<T>(items: &mut Vec<T>, keep: impl FnMut(&mut T) -> bool) -> bool {
    items.retain_mut(keep);
    !items.is_empty()
}

impl Batch {
    fn extent(&self, received: Timestamp) -> Option<[Timestamp; 2]> {
        let widen = |[first, last]: [Timestamp; 2], [start, end]: [Timestamp; 2]| [first.min(start), last.max(end)];
        self.metric_data()
            .filter_map(|data| metrics_data!(data, series => series.data_points.iter().map(|point| measured(point.time_unix_nano, point.time_unix_nano, received)).reduce(widen)))
            .chain(self.logs().map(|(_, log)| [Self::log_time(log, received); 2]))
            .chain(self.spans().map(|(_, span)| measured(span.start_time_unix_nano, span.end_time_unix_nano, received)))
            .reduce(widen)
    }

    fn select(&mut self, query: &Query, received: Timestamp) -> bool {
        let within = |[start, end]: [Timestamp; 2]| start <= *query.range.end() && end >= *query.range.start();
        let dated = |nanos| within(measured(nanos, nanos, received));
        let traced = |trace: &[u8]| query.trace.is_none_or(|id| trace == id.to_bytes());
        let described = |resource: Option<&Resource>| query.resource.iter().all(|(name, value)| resource.and_then(|resource| Self::attribute(&resource.attributes, name)) == Some(value));
        match self {
            Self::Metrics(request) => prune(&mut request.resource_metrics, |group| {
                described(group.resource.as_ref())
                    && prune(&mut group.scope_metrics, |scope| {
                        prune(&mut scope.metrics, |metric| {
                            metric.data.as_mut().is_some_and(|data| {
                                metrics_data!(data, series => prune(&mut series.data_points, |point| {
                                    dated(point.time_unix_nano) && (query.trace.is_none() || prune(&mut point.exemplars, |sample| traced(&sample.trace_id)))
                                }), query.trace.is_none() && prune(&mut series.data_points, |point| dated(point.time_unix_nano)))
                            })
                        })
                    })
            }),
            Self::Logs(request) => prune(&mut request.resource_logs, |group| {
                described(group.resource.as_ref()) && prune(&mut group.scope_logs, |scope| prune(&mut scope.log_records, |log| within([Self::log_time(log, received); 2]) && traced(&log.trace_id)))
            }),
            Self::Traces(request) => prune(&mut request.resource_spans, |group| {
                described(group.resource.as_ref())
                    && prune(&mut group.scope_spans, |scope| prune(&mut scope.spans, |span| within(measured(span.start_time_unix_nano, span.end_time_unix_nano, received)) && traced(&span.trace_id)))
            }),
        }
    }
}
