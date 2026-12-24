mod exceptions;
mod latency;
mod records;

use core::future::ready;
use core::num::NonZero;
use core::ops::RangeInclusive;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use futures::{Stream, StreamExt, TryStreamExt};
use jiff::{SignedDuration, Timestamp};
use opentelemetry::trace::TraceId;
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_semantic_conventions::attribute::{DEPLOYMENT_ENVIRONMENT_NAME, DEPLOYMENT_ID, HOST_NAME, SERVICE_NAME, SERVICE_NAMESPACE};
use serde::{Deserialize, Serialize};
use sqlx::error::BoxDynError;
use sqlx::sqlite::{SqliteAutoVacuum, SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::types::{Json, Text};
use sqlx::{QueryBuilder, Sqlite, SqlitePool};
use uuid::Uuid;

pub use self::exceptions::{ErrorEvent, ExceptionGroup, ExceptionOrigin};
pub use self::latency::{Latency, Route, RouteChange, RouteComparison, RouteStatistics};
pub(crate) use self::records::{Record, ResourceRecord, retain};
use crate::signals::{Batch, Encoding, Signal, text};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TelemetryStore {
    readers: Option<SqlitePool>,
    writer: Option<(SqlitePool, Retention)>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Retention {
    pub age: Duration = Duration::from_hours(168),
    pub batches: NonZero<u32> = const { NonZero::new(20_000).unwrap() },
    pub bytes: NonZero<u64> = const { NonZero::new(512 * 1024 * 1024).unwrap() },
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
#[serde(untagged)]
pub enum QueryResult {
    Batches(Page<StoredBatch>),
    Errors(Page<ErrorEvent>),
    Services(Page<RouteStatistics>),
    Comparison(Page<RouteComparison>),
}

#[derive(Debug, Serialize)]
pub struct Page<T> {
    pub since: Timestamp,
    pub until: Timestamp,
    pub before: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub omitted: Option<NonZero<u64>>,
    pub records: Vec<T>,
}

#[derive(Debug, Serialize)]
pub struct StoredBatch {
    pub sequence: i64,
    pub received: Timestamp,
    pub batch: Batch,
    pub traces: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, sqlx::FromRow)]
pub struct ServiceIdentity {
    pub namespace: Option<String>,
    #[serde(rename = "service")]
    #[sqlx(rename = "service")]
    pub name: Option<String>,
    pub environment: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct Selection {
    range: RangeInclusive<Timestamp>,
    received: Timestamp,
    resource: Vec<(&'static str, &'static str, String)>,
    trace: Option<TraceId>,
    limit: NonZero<u32>,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("open telemetry store `{}`", path.display())]
    Open { path: PathBuf, source: sqlx::Error },
    #[error("the telemetry store is open for reading only")]
    ReadOnly,
    #[error("telemetry query: {0}")]
    Query(String),
    #[error("query the telemetry store")]
    Database(#[from] sqlx::Error),
    #[error("telemetry batch is {bytes} bytes, exceeding the retained payload limit of {limit}")]
    TooLarge { bytes: usize, limit: u64 },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [WRITES]

impl TelemetryStore {
    pub async fn open(path: &Path, retention: Retention) -> Result<Self, StoreError> {
        let failed = |source| StoreError::Open { path: path.to_owned(), source };
        let options = SqliteConnectOptions::new().filename(std::path::absolute(path).map_err(|source| failed(source.into()))?);
        let writable = options.clone().create_if_missing(true).auto_vacuum(SqliteAutoVacuum::Full).journal_mode(SqliteJournalMode::Wal);
        let writer = SqlitePoolOptions::new().max_connections(1).connect_with(writable).await.map_err(failed)?;
        sqlx::raw_sql(include_str!("storage.sql")).execute(&writer).await.map_err(failed)?;
        Ok(Self { readers: Some(SqlitePool::connect_lazy_with(options.read_only(true))), writer: Some((writer, retention)) })
    }

    pub async fn open_read_only(path: &Path) -> Result<Self, StoreError> {
        let failed = |source| StoreError::Open { path: path.to_owned(), source };
        let readers = match fs_err::tokio::canonicalize(path).await {
            Ok(file) => Some(SqlitePool::connect_with(SqliteConnectOptions::new().filename(file).read_only(true)).await.map_err(failed)?),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(failed(error.into())),
        };
        Ok(Self { readers, writer: None })
    }

    pub async fn record(&self, batch: &Batch, received: Timestamp, identity: Option<Uuid>) -> Result<WriteResult, StoreError> {
        let (writer, retention) = self.writer.as_ref().ok_or(StoreError::ReadOnly)?;
        let (bytes, limit) = (batch.encoded_len(), retention.bytes.get());
        (bytes as u64 <= limit).ok_or(StoreError::TooLarge { bytes, limit })?;
        let resources = batch.resources(received);
        let Some([first, last]) = records::time_range(&resources) else { return Ok(WriteResult::default()) };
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
        .bind(first)
        .bind(last)
        .bind(batch.encode(Encoding::Protobuf).map_err(|source| sqlx::Error::Encode(Box::new(source)))?)
        .bind(oldest)
        .fetch_optional(&mut *transaction)
        .await?;
        if let Some(sequence) = sequence {
            sqlx::query(
                "
                INSERT INTO telemetry_resource (batch, position, namespace, environment, service, host, deployment, version)
                SELECT ?1, key, value->>'namespace', value->>'environment', value->>'service', value->>'host', value->>'deployment', value->>'version' FROM json_each(?2);
                INSERT INTO telemetry_measurement (batch, resource, first, last, trace)
                SELECT ?1, resource.key, measured.value->>'first', measured.value->>'last', measured.value->>'trace'
                FROM json_each(?2) AS resource, json_each(resource.value, '$.measurements') AS measured;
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
            .bind(Json(resources))
            .execute(&mut *transaction)
            .await?;
        }
        let evicted = sqlx::query(
            "
            WITH kept AS (
                SELECT sequence, row_number() OVER newest AS batches, sum(octet_length(payload)) OVER newest AS bytes
                FROM telemetry_batch WHERE received >= ?1 WINDOW newest AS (ORDER BY sequence DESC)
            )
            DELETE FROM telemetry_batch WHERE sequence NOT IN (SELECT sequence FROM kept WHERE batches <= ?2 AND bytes <= ?3)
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
}

pub(crate) fn nanoseconds(at: Timestamp) -> i64 {
    let nanos = at.as_nanosecond();
    i64::try_from(nanos).unwrap_or(if nanos < 0 { i64::MIN } else { i64::MAX })
}

fn from_nanoseconds(nanos: i64) -> Result<Timestamp, BoxDynError> { Ok(Timestamp::from_nanosecond(nanos.into())?) }

// --- [QUERIES]

impl TelemetryStore {
    pub async fn search(&self, kind: QueryKind, query: &Query, baseline: Option<String>, now: Timestamp) -> Result<QueryResult, StoreError> {
        match (kind, baseline) {
            (QueryKind::Services, Some(baseline)) => self.compare(query, baseline, now).await.map(QueryResult::Comparison),
            (_, Some(_)) => Err(StoreError::Query("a baseline deployment compares services alone".to_owned())),
            (QueryKind::Services, None) => self.latencies(query, now).await.map(QueryResult::Services),
            (QueryKind::Errors, None) => self.errors(query, now).await.map(QueryResult::Errors),
            (QueryKind::All, None) => self.batches(query, None, now).await.map(QueryResult::Batches),
            (QueryKind::Logs, None) => self.batches(query, Some(Signal::Logs), now).await.map(QueryResult::Batches),
            (QueryKind::Metrics, None) => self.batches(query, Some(Signal::Metrics), now).await.map(QueryResult::Batches),
            (QueryKind::Traces, None) => self.batches(query, Some(Signal::Traces), now).await.map(QueryResult::Batches),
        }
    }

    pub async fn batches(&self, query: &Query, signal: Option<Signal>, now: Timestamp) -> Result<Page<StoredBatch>, StoreError> {
        let selection = query.selection(now)?;
        let Some(readers) = &self.readers else { return Ok(selection.page(Vec::new())) };
        let mut select = selection.batch_query(query.before, signal);
        let size = selection.limit.get() as usize;
        let mut records = selection.read_batches(&mut select, readers).take(size.saturating_add(1)).try_collect::<Vec<_>>().await?;
        let has_more = records.len() > size;
        records.truncate(size);
        let before = records.last().filter(|_| has_more).map(|record| record.sequence);
        Ok(Page { before, ..selection.page(records) })
    }

    pub async fn fold_batches<A>(&self, query: &Query, signal: Option<Signal>, now: Timestamp, initial: A, mut fold: impl FnMut(A, StoredBatch) -> A) -> Result<A, StoreError> {
        let selection = query.selection(now)?;
        let Some(readers) = &self.readers else { return Ok(initial) };
        let mut select = selection.batch_query(query.before, signal);
        Ok(selection.read_batches(&mut select, readers).try_fold(initial, |state, record| ready(Ok(fold(state, record)))).await?)
    }
}

impl Selection {
    fn batch_query(&self, before: Option<i64>, signal: Option<Signal>) -> QueryBuilder<Sqlite> {
        let mut select = QueryBuilder::new("SELECT sequence, received, signal, payload FROM telemetry_batch WHERE sequence < ");
        select.push_bind(before.unwrap_or(i64::MAX)).push(" AND received <= ").push_bind(nanoseconds(self.received));
        select.push(" AND first_measurement <= ").push_bind(nanoseconds(*self.range.end())).push(" AND last_measurement >= ").push_bind(nanoseconds(*self.range.start()));
        if let Some(signal) = signal {
            select.push(" AND signal = ").push_bind(Text(signal));
        }
        select.push(" AND EXISTS (SELECT 1 FROM telemetry_resource AS resource JOIN telemetry_measurement AS measured");
        select.push(" ON (measured.batch, measured.resource) = (resource.batch, resource.position) WHERE resource.batch = sequence");
        self.push_resource(&mut select);
        select.push(" AND measured.first <= ").push_bind(nanoseconds(*self.range.end())).push(" AND measured.last >= ").push_bind(nanoseconds(*self.range.start()));
        if let Some(trace) = self.trace {
            select.push(" AND measured.trace = ").push_bind(trace.to_string());
        }
        select.push(") ORDER BY sequence DESC");
        select
    }

    fn read_batches<'query>(&'query self, select: &'query mut QueryBuilder<Sqlite>, readers: &'query SqlitePool) -> impl Stream<Item = Result<StoredBatch, sqlx::Error>> + 'query {
        select
            .build_query_as::<(i64, i64, Text<Signal>, Vec<u8>)>()
            .fetch(readers)
            .map(|row| {
                let (sequence, received, Text(kind), payload) = row?;
                let decoded = try bikeshed Result<_, BoxDynError> {
                    StoredBatch { sequence, received: from_nanoseconds(received)?, batch: Batch::decode(kind, Encoding::Protobuf, &payload)?, traces: BTreeSet::new() }
                };
                decoded.map_err(|source| sqlx::Error::ColumnDecode { index: format!("values of batch {sequence}"), source })
            })
            .try_filter_map(async |mut record| Ok(self.narrow(&mut record).then_some(record)))
    }
}

impl Query {
    fn window(&self, now: Timestamp) -> Result<Selection, StoreError> {
        self.before.map_or_else(|| self.selection(now), |cursor| Err(StoreError::Query(format!("batch cursor {cursor} applies only to raw batches"))))
    }

    fn selection(&self, now: Timestamp) -> Result<Selection, StoreError> {
        let until = self.until.unwrap_or(now);
        let since = self.since.unwrap_or_else(|| until.saturating_sub(SignedDuration::from_hours(1)).unwrap_or(Timestamp::MIN));
        (since <= until).ok_or_else(|| StoreError::Query(format!("start {since} is later than end {until}")))?;
        let trace = self.trace.as_deref().map(|text| {
            let bytes = hex::decode(text).ok().and_then(|bytes| records::trace_id(&bytes));
            bytes.ok_or_else(|| StoreError::Query(format!("`{text}` is no OpenTelemetry trace ID of 32 hexadecimal characters")))
        });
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
        Ok(Selection { range: since..=until, received: now, resource, trace: trace.transpose()?, limit: self.limit.unwrap_or(const { NonZero::new(100).unwrap() }) })
    }
}

impl Selection {
    const fn page<T>(&self, records: Vec<T>) -> Page<T> { Page { since: *self.range.start(), until: *self.range.end(), before: None, omitted: None, records } }

    fn limited_page<T>(&self, total: usize, records: impl Iterator<Item = T>) -> Page<T> {
        let records = records.take(self.limit.get() as usize).collect::<Vec<_>>();
        Page { omitted: NonZero::new(total.saturating_sub(records.len()) as u64), ..self.page(records) }
    }

    fn push_records(&self, select: &mut QueryBuilder<Sqlite>, time: &'static str) {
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

    fn narrow(&self, StoredBatch { batch, received, traces, .. }: &mut StoredBatch) -> bool {
        let describes = |attributes: &[KeyValue]| self.resource.iter().all(|(attribute, _, value)| text(attributes, attribute) == Some(value));
        let trace = |bytes: &[u8]| {
            let id = records::trace_id(bytes);
            let matches = self.trace.is_none() || id == self.trace;
            traces.extend(id.filter(|_| matches).map(|id| id.to_string()));
            matches
        };
        batch.retain(describes, self, *received, trace)
    }

    fn overlaps(&self, [start, end]: [Timestamp; 2]) -> bool { start <= *self.range.end() && end >= *self.range.start() }
}
