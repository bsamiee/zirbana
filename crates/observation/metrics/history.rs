use core::num::NonZero;
use core::ops::RangeInclusive;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::Path;

use futures::{Stream, StreamExt, TryStreamExt};
use jiff::{SignedDuration, Timestamp};
use opentelemetry::trace::TraceId;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::resource::v1::Resource;
use serde::Serialize;
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteAutoVacuum, SqliteConnectOptions, SqlitePoolOptions};
use sqlx::types::Json;
use uuid::Uuid;

use crate::availability::{ProbeKey, Reading};
use crate::error::HistoryError;
use crate::otlp::{Batch, Signal, metrics_data};

// --- [API] ------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Retention {
    pub age: Duration,
    pub batches: NonZero<u32>,
    pub bytes: NonZero<u64>,
}

#[derive(Debug, Clone)]
pub struct History {
    pool: SqlitePool,
    retention: Retention,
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

impl History {
    pub async fn open(path: &Path, retention: Retention) -> Result<Self, HistoryError> {
        let options = SqliteConnectOptions::new().filename(path).create_if_missing(true);
        Self::connect(options, retention).await
    }

    pub async fn connect(options: SqliteConnectOptions, retention: Retention) -> Result<Self, HistoryError> {
        let options = options.auto_vacuum(SqliteAutoVacuum::Full);
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(options).await?;
        sqlx::raw_sql(include_str!("history.sql")).execute(&pool).await?;
        Ok(Self { pool, retention })
    }

    pub async fn record(&self, batch: &Batch, received: Timestamp, identity: Option<Uuid>) -> Result<Retained, HistoryError> {
        let Some((first, last)) = batch.extent(received) else { return Ok(Retained::default()) };
        let bytes = batch.encoded_len();
        let limit = self.retention.bytes.get();
        (u64::try_from(bytes).unwrap_or(u64::MAX) <= limit).then_some(()).ok_or(HistoryError::TooLarge { bytes, limit })?;
        let mut transaction = self.pool.begin().await?;
        let sequence = sqlx::query_scalar::<_, i64>(
            "
            INSERT INTO observations (signal, identity, received, first_measurement, last_measurement, payload)
            VALUES (?, ?, ?, ?, ?, ?)
            ON CONFLICT(signal, identity) DO UPDATE SET
                sequence = excluded.sequence,
                received = excluded.received,
                first_measurement = excluded.first_measurement,
                last_measurement = excluded.last_measurement,
                payload = excluded.payload
            WHERE observations.payload <> excluded.payload
            RETURNING sequence
            ",
        )
        .bind(batch.signal().to_string())
        .bind(identity.map(|id| id.to_string()))
        .bind(time_key(received.as_nanosecond()).to_vec())
        .bind(first.as_slice())
        .bind(last.as_slice())
        .bind(batch.encode())
        .fetch_optional(&mut *transaction)
        .await?;
        let cutoff = time_key(self.cutoff(received).as_nanosecond());
        let evicted = sqlx::query(
            "
            DELETE FROM observations
            WHERE received < ? OR sequence IN (
               SELECT sequence FROM (
                   SELECT sequence,
                          row_number() OVER kept AS batches,
                          sum(length(payload)) OVER kept AS bytes
                   FROM observations
                   WHERE received >= ?
                   WINDOW kept AS (ORDER BY sequence DESC ROWS UNBOUNDED PRECEDING)
               )
               WHERE batches > ? OR bytes > ?
            )
            ",
        )
        .bind(cutoff.as_slice())
        .bind(cutoff.as_slice())
        .bind(i64::from(self.retention.batches.get()))
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .execute(&mut *transaction)
        .await?
        .rows_affected();
        transaction.commit().await?;
        Ok(Retained { sequence, evicted })
    }

    pub async fn read(&self, at: Timestamp, query: &Query) -> Result<Vec<Recorded>, HistoryError> {
        self.scan(at, &query.range, &query.signals, query.before)
            .try_filter_map(async |mut record| {
                record.batch.select(query, record.received);
                Ok((!record.batch.is_empty()).then_some(record))
            })
            .take(usize::try_from(query.limit.get()).unwrap_or(usize::MAX))
            .try_collect()
            .await
    }

    pub async fn probes(&self, at: Timestamp, range: RangeInclusive<Timestamp>, probe: ProbeKey<'_>) -> Result<Vec<Reading>, HistoryError> {
        self.scan(at, &range, &[Signal::Logs], None)
            .try_fold(BTreeMap::<_, Reading>::new(), async |mut readings, record| {
                record.batch.probes(probe).filter(|reading| range.contains(&reading.scheduled) && range.contains(&reading.observed) && reading.scheduled <= reading.observed).for_each(|reading| {
                    readings.entry(reading.scheduled).and_modify(|last| *last = last.first(reading)).or_insert(reading);
                });
                Ok(readings)
            })
            .await
            .map(|readings| readings.into_values().collect())
    }

    fn scan<'history>(&'history self, at: Timestamp, range: &RangeInclusive<Timestamp>, signals: &[Signal], before: Option<i64>) -> impl Stream<Item = Result<Recorded, HistoryError>> + use<'history> {
        sqlx::query_as::<_, (i64, Vec<u8>, String, Vec<u8>)>(
            "
            SELECT sequence, received, signal, payload FROM observations
            WHERE received BETWEEN ?1 AND ?2
              AND (json_array_length(?3) = 0 OR signal IN (SELECT value FROM json_each(?3)))
              AND last_measurement >= ?4 AND first_measurement <= ?5
              AND (?6 IS NULL OR sequence < ?6)
            ORDER BY sequence DESC
            ",
        )
        .bind(time_key(self.cutoff(at).as_nanosecond()).to_vec())
        .bind(time_key(at.as_nanosecond()).to_vec())
        .bind(Json(signals.to_vec()))
        .bind(time_key(range.start().as_nanosecond()).to_vec())
        .bind(time_key(range.end().as_nanosecond()).to_vec())
        .bind(before)
        .fetch(&self.pool)
        .map_err(HistoryError::from)
        .and_then(async |(sequence, received, signal, payload)| {
            Ok(Recorded { sequence, received: Timestamp::from_nanosecond(i128::from_be_bytes(received.as_slice().try_into()?) ^ i128::MIN)?, batch: Batch::decode(signal.parse()?, &payload)? })
        })
    }

    fn cutoff(&self, at: Timestamp) -> Timestamp { at.saturating_sub(SignedDuration::try_from(self.retention.age).unwrap_or(SignedDuration::MAX)).unwrap_or(Timestamp::MIN) }
}

fn time_key(nanoseconds: i128) -> [u8; 16] { (nanoseconds ^ i128::MIN).to_be_bytes() }

// --- [SELECTION] ------------------------------------------------------------------------

impl Batch {
    fn extent(&self, received: Timestamp) -> Option<([u8; 16], [u8; 16])> {
        let extrema = |extent: Option<(i128, i128)>, (start, end)| match extent {
            None => Some((start, end)),
            Some((first, last)) => Some((first.min(start), last.max(end))),
        };
        let moment = |time| (time, time);
        let log_moment = |log| moment(Self::log_time(log, received).as_nanosecond());
        let extent = match self {
            Self::Traces(_) => self.spans().map(|(_, span)| (i128::from(span.start_time_unix_nano), i128::from(span.end_time_unix_nano.max(span.start_time_unix_nano)))).fold(None, extrema),
            Self::Logs(_) => self.logs().map(|(_, log)| log_moment(log)).fold(None, extrema),
            Self::Metrics(_) => self
                .metric_data()
                .fold(None, |extent, data| metrics_data!(data, measurement => measurement.data_points.iter().map(|point| moment(i128::from(point.time_unix_nano))).fold(extent, extrema))),
        };
        extent.map(|(first, last)| (time_key(first), time_key(last)))
    }

    fn select(&mut self, query: &Query, received: Timestamp) {
        let range = query.range.start().as_nanosecond()..=query.range.end().as_nanosecond();
        let time = |nanos| nanos != 0 && range.contains(&i128::from(nanos));
        let trace = |trace: &[u8]| query.trace.is_none_or(|id| trace == id.to_bytes());
        let resource = |resource: &Option<Resource>| query.resource.iter().all(|(name, value)| resource.as_ref().and_then(|resource| Self::attribute(&resource.attributes, name)) == Some(value));
        macro_rules! retain {
            ($groups:expr, $scopes:ident, $records:ident, $select:expr) => {
                $groups.retain_mut(|group| {
                    resource(&group.resource) && {
                        group.$scopes.retain_mut(|scope| {
                            scope.$records.retain_mut($select);
                            !scope.$records.is_empty()
                        });
                        !group.$scopes.is_empty()
                    }
                })
            };
        }
        match self {
            Self::Metrics(request) => retain!(request.resource_metrics, scope_metrics, metrics, |metric| {
                metric.data.as_mut().is_some_and(|data| {
                    metrics_data!(data, measurement => {
                        measurement.data_points.retain_mut(|point| {
                            time(point.time_unix_nano) && query.trace.is_none_or(|id| {
                                point.exemplars.retain(|sample| sample.trace_id == id.to_bytes());
                                !point.exemplars.is_empty()
                            })
                        });
                        !measurement.data_points.is_empty()
                    }, {
                        measurement.data_points.retain(|point| query.trace.is_none() && time(point.time_unix_nano));
                        !measurement.data_points.is_empty()
                    })
                })
            }),
            Self::Logs(request) => retain!(request.resource_logs, scope_logs, log_records, |log| { query.range.contains(&Self::log_time(log, received)) && trace(&log.trace_id) }),
            Self::Traces(request) => retain!(request.resource_spans, scope_spans, spans, |span| {
                span.start_time_unix_nano != 0
                    && i128::from(span.start_time_unix_nano) <= *range.end()
                    && i128::from(span.end_time_unix_nano.max(span.start_time_unix_nano)) >= *range.start()
                    && trace(&span.trace_id)
            }),
        }
    }
}
