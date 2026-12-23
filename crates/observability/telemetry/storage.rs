use core::num::NonZero;
use core::ops::RangeInclusive;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use futures::{StreamExt, TryStreamExt};
use jiff::{SignedDuration, Timestamp};
use opentelemetry::trace::TraceId;
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_semantic_conventions::attribute::{DEPLOYMENT_ENVIRONMENT_NAME, DEPLOYMENT_ID, HOST_NAME, SERVICE_NAME, SERVICE_NAMESPACE, SERVICE_VERSION};
use serde::{Deserialize, Serialize};
use sqlx::error::BoxDynError;
use sqlx::sqlite::{SqliteAutoVacuum, SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow};
use sqlx::types::{Json, Text};
use sqlx::{QueryBuilder, Row, Sqlite, SqlitePool};
use uuid::Uuid;

use crate::exceptions::ErrorRecord;
use crate::latency::RequestRecord;
use crate::logs::record_time;
use crate::resources::{ServiceIdentity, string_attribute};
use crate::signals::{Batch, Encoding, Signal, attributes, metrics_data, timestamp};
use crate::traces::trace_id;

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

#[derive(Debug, Clone, Copy)]
pub struct Retention {
    pub age: Duration,
    pub batches: NonZero<u32>,
    pub bytes: NonZero<u64>,
}

#[derive(Debug, Serialize)]
pub struct StoredBatch {
    pub sequence: i64,
    pub received: Timestamp,
    pub batch: Batch,
}

#[derive(Debug, Default, Serialize)]
pub struct WriteResult {
    pub sequence: Option<i64>,
    pub evicted: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Query {
    pub since: Option<Timestamp>,
    pub until: Option<Timestamp>,
    pub namespace: Option<String>,
    pub environment: Option<String>,
    pub service: Option<String>,
    pub host: Option<String>,
    pub deployment: Option<String>,
    pub trace: Option<String>,
    pub before: Option<i64>,
    pub limit: Option<NonZero<u32>>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, strum::Display, strum::EnumString, strum::IntoStaticStr, strum::VariantArray)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum QueryKind {
    #[default]
    All,
    Logs,
    Metrics,
    Traces,
    Errors,
    Services,
}

#[derive(Debug, Serialize)]
pub struct Page<T = StoredBatch> {
    pub since: Timestamp,
    pub until: Timestamp,
    pub before: Option<i64>,
    #[serde(skip_serializing_if = "is_default")]
    pub omitted: usize,
    pub records: Vec<T>,
}

#[derive(Debug, Clone)]
pub(crate) struct Selection {
    pub(crate) range: RangeInclusive<Timestamp>,
    received: Timestamp,
    signals: &'static [Signal],
    resource: Vec<(&'static str, &'static str, String)>,
    trace: Option<TraceId>,
    pub(crate) limit: NonZero<u32>,
}

#[derive(Serialize)]
struct ResourceRecord {
    #[serde(flatten)]
    identity: ServiceIdentity,
    host: Option<String>,
    deployment: Option<String>,
    version: Option<String>,
    traces: BTreeSet<String>,
    requests: Vec<RequestRecord>,
    errors: Vec<ErrorRecord>,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("open telemetry store `{}`", path.display())]
    Open { path: PathBuf, source: sqlx::Error },
    #[error("the telemetry store is open for reading only")]
    ReadOnly,
    #[error("query start {since} is later than end {until}")]
    Times { since: Timestamp, until: Timestamp },
    #[error("invalid OpenTelemetry trace ID {0}. Use 32 hexadecimal characters")]
    Trace(String),
    #[error("batch cursor {0} applies only to raw batches")]
    Cursor(i64),
    #[error("query the telemetry store")]
    Database(#[from] sqlx::Error),
    #[error("telemetry batch is {bytes} bytes, exceeding the retained payload limit of {limit}")]
    TooLarge { bytes: usize, limit: u64 },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STORE]

impl TelemetryStore {
    pub async fn open(path: &Path, retention: Retention) -> Result<Self, StoreError> {
        let failed = |source| StoreError::Open { path: path.to_owned(), source };
        let file = std::path::absolute(path).map_err(|source| failed(source.into()))?;
        let options = SqliteConnectOptions::new().filename(file);
        let writable = options.clone().create_if_missing(true).auto_vacuum(SqliteAutoVacuum::Full).journal_mode(SqliteJournalMode::Wal);
        let writer = SqlitePoolOptions::new().max_connections(1).connect_with(writable).await.map_err(failed)?;
        sqlx::raw_sql(include_str!("storage.sql")).execute(&writer).await.map_err(failed)?;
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

    pub(crate) const fn readers(&self) -> Option<&SqlitePool> {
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
        let oldest = nanoseconds(received.checked_sub(retention.age).unwrap_or(Timestamp::MIN));
        let mut transaction = writer.begin().await?;
        let sequence = sqlx::query_scalar::<_, i64>(
            "
            INSERT OR REPLACE INTO telemetry_batch (signal, identity, received, first_measurement, last_measurement, payload)
            SELECT ?1, ?2, ?3, ?4, ?5, ?6
            WHERE NOT EXISTS (SELECT 1 FROM telemetry_batch WHERE signal = ?1 AND identity = ?2 AND payload = ?6 AND received >= ?7)
            RETURNING sequence
            ",
        )
        .bind(Text(batch.signal()))
        .bind(identity.map(Text))
        .bind(nanoseconds(received))
        .bind(nanoseconds(first))
        .bind(nanoseconds(last))
        .bind(batch.encode(Encoding::Protobuf).map_err(|source| sqlx::Error::Encode(Box::new(source)))?)
        .bind(oldest)
        .fetch_optional(&mut *transaction)
        .await?;
        if let Some(sequence) = sequence {
            sqlx::query(
                "
                INSERT INTO telemetry_resource (batch, position, namespace, environment, service, host, deployment, version)
                SELECT ?1, key, value->>'namespace', value->>'environment', value->>'service', value->>'host', value->>'deployment', value->>'version' FROM json_each(?2);
                INSERT INTO telemetry_trace (trace, batch) SELECT trace.value, ?1 FROM json_each(?2) AS resource, json_each(resource.value, '$.traces') AS trace;
                INSERT INTO telemetry_request (batch, resource, trace, span, ended, kind, route, method, duration_bucket, failed)
                SELECT ?1, resource.key, request.value->>'trace', request.value->>'span', request.value->>'ended', request.value->>'kind', request.value->>'route',
                       request.value->>'method', request.value->>'duration_bucket', request.value->>'failed'
                FROM json_each(?2) AS resource, json_each(resource.value, '$.requests') AS request;
                INSERT INTO telemetry_error (batch, resource, record, event, trace, span, at, kind, function, file, frame, message)
                SELECT ?1, resource.key, error.value->>'record', error.value->>'event', error.value->>'trace', error.value->>'span', error.value->>'at', error.value->>'kind',
                       error.value->>'function', error.value->>'file', error.value->>'frame', error.value->>'message'
                FROM json_each(?2) AS resource, json_each(resource.value, '$.errors') AS error;
                ",
            )
            .bind(sequence)
            .bind(Json(batch.resources(received)))
            .execute(&mut *transaction)
            .await?;
        }
        let evicted = sqlx::query(
            "
            WITH RECURSIVE excess (sequence, batches, bytes) AS (
                SELECT 0, count(*) - ?2, sum(octet_length(payload)) - ?3 FROM telemetry_batch WHERE received >= ?1
                UNION ALL
                SELECT oldest.sequence, batches - 1, bytes - octet_length(payload)
                FROM excess JOIN telemetry_batch AS oldest
                    ON oldest.sequence = (SELECT min(sequence) FROM telemetry_batch WHERE sequence > excess.sequence AND received >= ?1)
                WHERE batches > 0 OR bytes > 0
            )
            DELETE FROM telemetry_batch WHERE received < ?1 OR sequence IN (SELECT sequence FROM excess)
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

    pub async fn batches(&self, query: &Query, signals: &'static [Signal], now: Timestamp) -> Result<Page, StoreError> {
        let selection = query.selection(signals, now)?;
        let Some(readers) = self.readers() else { return Ok(selection.page(Vec::new())) };
        let mut select = QueryBuilder::new("SELECT sequence, received, signal, payload FROM telemetry_batch WHERE sequence < ");
        select.push_bind(query.before.unwrap_or(i64::MAX)).push(" AND received <= ").push_bind(nanoseconds(now));
        select.push(" AND first_measurement <= ").push_bind(nanoseconds(*selection.range.end())).push(" AND last_measurement >= ").push_bind(nanoseconds(*selection.range.start()));
        if !selection.signals.is_empty() {
            select.push(" AND signal IN (SELECT value FROM json_each(").push_bind(Json(selection.signals)).push("))");
        }
        if let Some(trace) = selection.trace {
            select.push(" AND EXISTS (SELECT 1 FROM telemetry_trace WHERE batch = sequence AND trace = ").push_bind(trace.to_string()).push(")");
        }
        select.push(" AND EXISTS (SELECT 1 FROM telemetry_resource AS resource WHERE batch = sequence");
        selection.push_resource(&mut select);
        let size = selection.limit.get() as usize;
        let mut records = select
            .push(") ORDER BY sequence DESC")
            .build()
            .try_map(|row: SqliteRow| {
                let sequence = row.try_get("sequence")?;
                stored(&row, sequence).map_err(|source| sqlx::Error::ColumnDecode { index: format!("values of batch {sequence}"), source })
            })
            .fetch(readers)
            .try_filter_map(async |mut record| Ok(record.batch.retain_selected(&selection, record.received).then_some(record)))
            .take(size.saturating_add(1))
            .try_collect::<Vec<_>>()
            .await?;
        let has_more = records.len() > size;
        records.truncate(size);
        let before = records.last().filter(|_| has_more).map(|record| record.sequence);
        Ok(Page { before, ..selection.page(records) })
    }
}

pub(crate) fn nanoseconds(at: Timestamp) -> i64 {
    let nanos = at.as_nanosecond();
    i64::try_from(nanos).unwrap_or(if nanos < 0 { i64::MIN } else { i64::MAX })
}

pub(crate) fn from_nanoseconds(nanos: i64) -> Result<Timestamp, BoxDynError> { Ok(Timestamp::from_nanosecond(nanos.into())?) }

fn stored(row: &SqliteRow, sequence: i64) -> Result<StoredBatch, BoxDynError> {
    let batch = Batch::decode(row.try_get::<Text<_>, _>("signal")?.0, Encoding::Protobuf, row.try_get("payload")?)?;
    Ok(StoredBatch { sequence, received: from_nanoseconds(row.try_get("received")?)?, batch })
}

// --- [QUERIES]

impl QueryKind {
    #[must_use]
    pub const fn signals(self) -> &'static [Signal] {
        match self {
            Self::All => &[],
            Self::Logs => &[Signal::Logs],
            Self::Metrics => &[Signal::Metrics],
            Self::Traces | Self::Services => &[Signal::Traces],
            Self::Errors => &[Signal::Logs, Signal::Traces],
        }
    }
}

impl Query {
    pub(crate) fn window(&self, kind: QueryKind, now: Timestamp) -> Result<Selection, StoreError> {
        match self.before {
            Some(cursor) => Err(StoreError::Cursor(cursor)),
            None => self.selection(kind.signals(), now),
        }
    }

    fn selection(&self, signals: &'static [Signal], now: Timestamp) -> Result<Selection, StoreError> {
        let until = self.until.unwrap_or(now);
        let since = self.since.unwrap_or_else(|| until.saturating_sub(SignedDuration::from_hours(1)).unwrap_or(Timestamp::MIN));
        (since <= until).then_some(()).ok_or(StoreError::Times { since, until })?;
        let trace = self
            .trace
            .as_deref()
            .map(|text| {
                TraceId::from_hex(text)
                    .ok()
                    .filter(|id| text.as_bytes().iter().all(u8::is_ascii_hexdigit) && text.len() == id.to_bytes().len() * 2 && *id != TraceId::INVALID)
                    .ok_or_else(|| StoreError::Trace(text.to_owned()))
            })
            .transpose()?;
        let resource = [
            (SERVICE_NAMESPACE, "namespace", &self.namespace),
            (DEPLOYMENT_ENVIRONMENT_NAME, "environment", &self.environment),
            (SERVICE_NAME, "service", &self.service),
            (HOST_NAME, "host", &self.host),
            (DEPLOYMENT_ID, "deployment", &self.deployment),
        ]
        .into_iter()
        .filter_map(|(attribute, column, value)| Some((attribute, column, value.clone()?)))
        .collect();
        Ok(Selection { range: since..=until, received: now, signals, resource, trace, limit: self.limit.unwrap_or(const { NonZero::new(100).unwrap() }) })
    }
}

impl Selection {
    pub(crate) const fn page<T>(&self, records: Vec<T>) -> Page<T> { Page { since: *self.range.start(), until: *self.range.end(), before: None, omitted: 0, records } }

    pub(crate) fn push_records(&self, select: &mut QueryBuilder<Sqlite>, time: &'static str) {
        select.push("JOIN telemetry_resource AS resource ON (resource.batch, resource.position) = (record.batch, record.resource) JOIN telemetry_batch AS batch ON batch.sequence = record.batch");
        select.push(" WHERE batch.received <= ").push_bind(nanoseconds(self.received)).push(" AND record.").push(time).push(" BETWEEN ").push_bind(nanoseconds(*self.range.start()));
        select.push(" AND ").push_bind(nanoseconds(*self.range.end()));
        if let Some(trace) = self.trace {
            select.push(" AND record.trace = ").push_bind(trace.to_string());
        }
        self.push_resource(select);
    }

    fn push_resource(&self, select: &mut QueryBuilder<Sqlite>) {
        self.resource.iter().for_each(|(_, column, value)| {
            select.push(" AND resource.").push(column).push(" = ").push_bind(value.clone());
        });
    }

    fn describes(&self, resource: Option<&Resource>) -> bool { self.resource.iter().all(|(attribute, _, value)| string_attribute(attributes(resource), attribute) == Some(value)) }
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool { *value == T::default() }

// --- [SELECTION]

impl Batch {
    fn time_range(&self, received: Timestamp) -> Option<[Timestamp; 2]> {
        let widen = |[first, last]: [Timestamp; 2], [start, end]: [Timestamp; 2]| [first.min(start), last.max(end)];
        self.metric_data()
            .filter_map(|data| metrics_data!(data, series => series.data_points.iter().map(|point| point_time_range(point.time_unix_nano, point.time_unix_nano, received)).reduce(widen)))
            .chain(self.logs().map(|(_, log)| [record_time(log, received); 2]))
            .chain(self.spans().map(|(_, span)| point_time_range(span.start_time_unix_nano, span.end_time_unix_nano, received)))
            .reduce(widen)
    }

    fn retain_selected(&mut self, selection: &Selection, received: Timestamp) -> bool {
        let within = |[start, end]: [Timestamp; 2]| start <= *selection.range.end() && end >= *selection.range.start();
        let dated = |nanos| within(point_time_range(nanos, nanos, received));
        let traced = |trace: &[u8]| selection.trace.is_none_or(|id| trace == id.to_bytes());
        match self {
            Self::Metrics(request) => retain_matching(&mut request.resource_metrics, |group| {
                selection.describes(group.resource.as_ref())
                    && retain_matching(&mut group.scope_metrics, |scope| {
                        retain_matching(&mut scope.metrics, |metric| {
                            metric.data.as_mut().is_some_and(|data| {
                                metrics_data!(data, series => retain_matching(&mut series.data_points, |point| {
                                    dated(point.time_unix_nano) && (selection.trace.is_none() || retain_matching(&mut point.exemplars, |sample| traced(&sample.trace_id)))
                                }), selection.trace.is_none() && retain_matching(&mut series.data_points, |point| dated(point.time_unix_nano)))
                            })
                        })
                    })
            }),
            Self::Logs(request) => retain_matching(&mut request.resource_logs, |group| {
                selection.describes(group.resource.as_ref())
                    && retain_matching(&mut group.scope_logs, |scope| retain_matching(&mut scope.log_records, |log| within([record_time(log, received); 2]) && traced(&log.trace_id)))
            }),
            Self::Traces(request) => retain_matching(&mut request.resource_spans, |group| {
                selection.describes(group.resource.as_ref())
                    && retain_matching(&mut group.scope_spans, |scope| {
                        retain_matching(&mut scope.spans, |span| within(point_time_range(span.start_time_unix_nano, span.end_time_unix_nano, received)) && traced(&span.trace_id))
                    })
            }),
        }
    }

    fn resources(&self, received: Timestamp) -> Vec<ResourceRecord> {
        let mut positions = 0_u64..;
        match self {
            Self::Metrics(request) => request
                .resource_metrics
                .iter()
                .map(|group| {
                    let data = group.scope_metrics.iter().flat_map(|scope| &scope.metrics).filter_map(|metric| metric.data.as_ref());
                    let traces = data.flat_map(|data| {
                        metrics_data!(data, series => {
                            series.data_points.iter().flat_map(|point| &point.exemplars).filter_map(|sample| trace_id(&sample.trace_id)).collect::<Vec<_>>()
                        }, series.data_points.iter().filter_map(|_| None).collect())
                    });
                    ResourceRecord::new(attributes(group.resource.as_ref()), traces)
                })
                .collect(),
            Self::Logs(request) => request
                .resource_logs
                .iter()
                .map(|group| {
                    let logs = group.scope_logs.iter().flat_map(|scope| &scope.log_records);
                    let errors = logs.clone().zip(positions.by_ref()).filter_map(|(log, record)| ErrorRecord::from_log(log, record, received)).collect();
                    ResourceRecord { errors, ..ResourceRecord::new(attributes(group.resource.as_ref()), logs.filter_map(|log| trace_id(&log.trace_id))) }
                })
                .collect(),
            Self::Traces(request) => request
                .resource_spans
                .iter()
                .map(|group| {
                    let spans = group.scope_spans.iter().flat_map(|scope| &scope.spans);
                    let requests = spans.clone().filter_map(RequestRecord::from_span).collect();
                    let errors = spans.clone().zip(positions.by_ref()).flat_map(|(span, record)| ErrorRecord::from_span(span, record, received)).collect();
                    ResourceRecord { requests, errors, ..ResourceRecord::new(attributes(group.resource.as_ref()), spans.filter_map(|span| trace_id(&span.trace_id))) }
                })
                .collect(),
        }
    }
}

impl ResourceRecord {
    fn new(attributes: &[KeyValue], traces: impl Iterator<Item = TraceId>) -> Self {
        let read = |key| string_attribute(attributes, key).map(str::to_owned);
        Self {
            identity: ServiceIdentity::from_resource(attributes),
            host: read(HOST_NAME),
            deployment: read(DEPLOYMENT_ID),
            version: read(SERVICE_VERSION),
            traces: traces.map(|trace| trace.to_string()).collect(),
            requests: Vec::new(),
            errors: Vec::new(),
        }
    }
}

fn point_time_range(start: u64, end: u64, received: Timestamp) -> [Timestamp; 2] {
    match (timestamp(start), timestamp(end)) {
        (Some(start), Some(end)) => [start.min(end), start.max(end)],
        (Some(at), None) | (None, Some(at)) => [at, at],
        (None, None) => [received, received],
    }
}

fn retain_matching<T>(items: &mut Vec<T>, keep: impl FnMut(&mut T) -> bool) -> bool {
    items.retain_mut(keep);
    !items.is_empty()
}
