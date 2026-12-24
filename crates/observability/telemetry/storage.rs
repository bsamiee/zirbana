use core::num::NonZero;
use core::ops::RangeInclusive;
use core::time::Duration;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use futures::TryStreamExt;
use jiff::{SignedDuration, Timestamp};
use opentelemetry::trace::TraceId;
use serde::{Deserialize, Serialize};
use sqlx::types::{Json, Text};
use sqlx::{QueryBuilder, Sqlite, SqliteConnection};
use strum::VariantArray;
use uuid::Uuid;

pub use self::database::{Database, UnixNanos};
pub use self::exceptions::{ErrorEvent, ExceptionGroup, ExceptionOrigin};
#[cfg(feature = "export")]
pub use self::exports::{Export, ExportFailure, RefusedBatch};
pub use self::latency::{Latency, Route, RouteChange, RouteComparison, RouteStatistics};
pub(crate) use self::records::{Record, Rows};
pub use self::series::{Sample, StoredSeries};
use crate::signals::{Batch, Encoding, Signal};

// --- [MODULES] -------------------------------------------------------------------------

mod database;
mod exceptions;
#[cfg(feature = "export")]
mod exports;
mod latency;
mod records;
mod series;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TelemetryStore {
    database: Database,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Retention {
    pub age: Duration,
    pub batches: NonZero<u32>,
    pub bytes: NonZero<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SignalRetention {
    pub signal: Signal,
    #[serde(flatten)]
    pub limits: Retention,
    pub held_batches: u64,
    pub held_bytes: u64,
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
    pub baseline: Option<String>,
    pub trace: Option<String>,
    pub severity: Option<Severity>,
    pub contains: Option<String>,
    pub metric: Option<String>,
    pub step: Option<SignedDuration>,
    pub before: Option<i64>,
    pub limit: Option<NonZero<u32>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, strum::Display, strum::EnumString, strum::IntoStaticStr, strum::VariantArray)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Severity {
    Trace = 1,
    Debug = 5,
    Info = 9,
    Warn = 13,
    Error = 17,
    Fatal = 21,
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
    Series,
    Services,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum QueryResult {
    Batches(Page<StoredBatch>),
    Errors(Page<ErrorEvent>),
    Series(Page<StoredSeries>),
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

struct Selection<'query> {
    query: &'query Query,
    range: RangeInclusive<Timestamp>,
    received: Timestamp,
    trace: Option<TraceId>,
    limit: NonZero<u32>,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("open observation store `{}`", path.display())]
    Open { path: PathBuf, source: sqlx::Error },
    #[error("the observation store is open for reading only")]
    ReadOnly,
    #[error("observation query: {0}")]
    Query(String),
    #[error("query the observation store")]
    Database(#[from] sqlx::Error),
    #[error("telemetry batch is {bytes} bytes, exceeding the retained payload limit of {limit}")]
    TooLarge { bytes: usize, limit: u64 },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn open(path: &Path) -> Result<Self, StoreError> {
        let database = Database::open(path, include_str!("storage.sql")).await?;
        sqlx::query("INSERT OR IGNORE INTO telemetry_retention (signal) SELECT value FROM json_each(?)").bind(Json(Signal::VARIANTS)).execute(database.writer()?).await?;
        Ok(Self { database })
    }

    pub async fn open_read_only(path: &Path) -> Result<Self, StoreError> { Ok(Self { database: Database::open_read_only(path, include_str!("storage.sql")).await? }) }
}

// --- [RETENTION]

impl TelemetryStore {
    pub async fn retention(&self) -> Result<Vec<SignalRetention>, StoreError> {
        let Some(readers) = self.database.readers() else { return Ok(Vec::new()) };
        let rows = sqlx::query_as::<_, (Text<Signal>, u64, u32, u64, u64, u64)>("SELECT signal, age, batches, bytes, held_batches, held_bytes FROM telemetry_retention ORDER BY signal").fetch(readers);
        let rows = rows.map_ok(|(Text(signal), age, batches, bytes, held_batches, held_bytes)| SignalRetention {
            signal,
            limits: Retention { age: Duration::from_nanos(age), batches: NonZero::new(batches).unwrap_or(NonZero::<u32>::MIN), bytes: NonZero::new(bytes).unwrap_or(NonZero::<u64>::MIN) },
            held_batches,
            held_bytes,
        });
        Ok(rows.try_collect().await?)
    }

    pub async fn retain(&self, signal: Signal, Retention { age, batches, bytes }: Retention, now: Timestamp) -> Result<u64, StoreError> {
        let mut transaction = self.database.writer()?.begin().await?;
        sqlx::query("UPDATE telemetry_retention SET age = ?, batches = ?, bytes = ? WHERE signal = ?")
            .bind(i64::try_from(age.as_nanos()).unwrap_or(i64::MAX))
            .bind(batches.get())
            .bind(i64::try_from(bytes.get()).unwrap_or(i64::MAX))
            .bind(Text(signal))
            .execute(&mut *transaction)
            .await?;
        let evicted = evict(&mut transaction, now).await?;
        transaction.commit().await?;
        Ok(evicted)
    }
}

async fn evict(connection: &mut SqliteConnection, now: Timestamp) -> Result<u64, StoreError> {
    let mut evicted = 0;
    loop {
        let removed = sqlx::query(
            "
            DELETE FROM telemetry_batch WHERE sequence IN (
                SELECT (SELECT min(batch.sequence) FROM telemetry_batch AS batch WHERE batch.signal = retention.signal)
                FROM telemetry_retention AS retention WHERE held_batches > batches OR held_bytes > bytes
                UNION ALL
                SELECT batch.sequence
                FROM telemetry_retention AS retention CROSS JOIN telemetry_batch AS batch ON batch.signal = retention.signal AND batch.received < ? - retention.age
            )
            ",
        );
        match removed.bind(UnixNanos::from(now)).execute(&mut *connection).await?.rows_affected() {
            0 => break Ok(evicted),
            removed => evicted += removed,
        }
    }
}

// --- [WRITES]

impl TelemetryStore {
    pub async fn record(&self, batch: &Batch, received: Timestamp, identity: Option<Uuid>, destinations: &[&str]) -> Result<WriteResult, StoreError> {
        let writer = self.database.writer()?;
        let rows = Rows::new(batch, received);
        let Some([first, last]) = rows.range() else { return Ok(WriteResult::default()) };
        let (signal, identity, at) = (batch.signal(), identity.map(Text), UnixNanos::from(received));
        let payload = batch.encode(Encoding::Protobuf).map_err(|source| sqlx::Error::Encode(source.into()))?;
        let mut transaction = writer.begin().await?;
        sqlx::query(
            "
            DELETE FROM telemetry_batch
            WHERE (signal, identity) = (?1, ?2) AND (payload <> ?3 OR received < ?4 - (SELECT age FROM telemetry_retention WHERE signal = ?1))
            ",
        )
        .bind(Text(signal))
        .bind(identity)
        .bind(&payload)
        .bind(at)
        .execute(&mut *transaction)
        .await?;
        let limit = sqlx::query_scalar::<_, u64>("SELECT bytes FROM telemetry_retention WHERE signal = ?").bind(Text(signal)).fetch_one(&mut *transaction).await?;
        (payload.len() as u64 <= limit).ok_or(StoreError::TooLarge { bytes: payload.len(), limit })?;
        let sequence =
            sqlx::query_scalar::<_, i64>("INSERT INTO telemetry_batch (signal, identity, received, first, last, payload) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING RETURNING sequence")
                .bind(Text(signal))
                .bind(identity)
                .bind(at)
                .bind(first)
                .bind(last)
                .bind(payload)
                .fetch_optional(&mut *transaction)
                .await?;
        if let Some(sequence) = sequence {
            sqlx::query(records::INSERT).bind(sequence).bind(Json(rows)).execute(&mut *transaction).await?;
        }
        sqlx::query(
            "
            INSERT OR IGNORE INTO telemetry_export (batch, destination, signal)
            SELECT batch.sequence, destination.value, batch.signal
            FROM telemetry_batch AS batch CROSS JOIN json_each(?1) AS destination
            WHERE batch.sequence = ifnull(?2, (SELECT sequence FROM telemetry_batch WHERE (signal, identity) = (?3, ?4)))
            ",
        )
        .bind(Json(destinations))
        .bind(sequence)
        .bind(Text(signal))
        .bind(identity)
        .execute(&mut *transaction)
        .await?;
        let evicted = evict(&mut transaction, received).await?;
        transaction.commit().await?;
        Ok(WriteResult { sequence, evicted })
    }
}

// --- [QUERIES]

impl TelemetryStore {
    pub async fn search(&self, kind: QueryKind, query: &Query, now: Timestamp) -> Result<QueryResult, StoreError> {
        let batches = async |signal| self.batches(query, signal, now).await.map(QueryResult::Batches);
        match (kind, &query.baseline) {
            (QueryKind::Services, Some(baseline)) => self.compare(query, baseline, now).await.map(QueryResult::Comparison),
            (_, Some(_)) => Err(StoreError::Query("a baseline deployment compares services alone".to_owned())),
            (QueryKind::Services, None) => self.latencies(query, now).await.map(QueryResult::Services),
            (QueryKind::Errors, None) => self.errors(query, now).await.map(QueryResult::Errors),
            (QueryKind::Series, None) => self.series(query, now).await.map(QueryResult::Series),
            (QueryKind::All, None) => batches(None).await,
            (QueryKind::Logs, None) => batches(Some(Signal::Logs)).await,
            (QueryKind::Metrics, None) => batches(Some(Signal::Metrics)).await,
            (QueryKind::Traces, None) => batches(Some(Signal::Traces)).await,
        }
    }

    pub async fn batches(&self, query: &Query, signal: Option<Signal>, now: Timestamp) -> Result<Page<StoredBatch>, StoreError> {
        let selection = query.selection(now)?;
        let Some(readers) = self.database.readers() else { return Ok(selection.page(Vec::new())) };
        let size = selection.limit.get() as usize;
        let mut select = QueryBuilder::new("WITH matched AS NOT MATERIALIZED (SELECT record.batch, record.position, record.trace FROM telemetry_record AS record ");
        selection.push(&mut select, ["record.first", "record.last"]);
        select.push(" AND batch.first <= ").push_bind(UnixNanos::from(*selection.range.end())).push(" AND batch.last >= ").push_bind(UnixNanos::from(*selection.range.start()));
        select.push(" AND record.batch < ").push_bind(query.before.unwrap_or(i64::MAX));
        if let Some(signal) = signal {
            select.push(" AND batch.signal = ").push_bind(Text(signal));
        }
        select.push("), page AS MATERIALIZED (SELECT DISTINCT batch FROM matched ORDER BY batch DESC LIMIT ").push_bind(i64::from(selection.limit.get()) + 1);
        select.push(
            ") SELECT batch.sequence, batch.received, batch.signal, batch.payload,
                      (SELECT json_group_array(json_array(matched.position, matched.trace)) FROM matched WHERE matched.batch = page.batch) AS records
               FROM page JOIN telemetry_batch AS batch ON batch.sequence = page.batch ORDER BY batch.sequence DESC",
        );
        let mut records = select
            .build_query_as::<(i64, UnixNanos, Text<Signal>, Vec<u8>, Json<Vec<(u64, Option<String>)>>)>()
            .fetch(readers)
            .and_then(async |(sequence, received, Text(kind), payload, Json(held))| {
                let mut batch = Batch::decode(kind, Encoding::Protobuf, &payload).map_err(sqlx::Error::Decode)?;
                let (positions, traces) = held.into_iter().unzip::<_, _, BTreeSet<_>, Vec<_>>();
                let mut position = 0..;
                batch.retain(|| position.next().is_some_and(|position| positions.contains(&position)));
                Ok(StoredBatch { sequence, received: received.into(), batch, traces: traces.into_iter().flatten().collect() })
            })
            .try_collect::<Vec<_>>()
            .await?;
        let has_more = records.len() > size;
        records.truncate(size);
        Ok(Page { before: records.last().filter(|_| has_more).map(|record| record.sequence), ..selection.page(records) })
    }
}

impl Query {
    fn window(&self, now: Timestamp) -> Result<Selection<'_>, StoreError> {
        self.before.map_or_else(|| self.selection(now), |cursor| Err(StoreError::Query(format!("batch cursor {cursor} applies only to raw batches"))))
    }

    fn selection(&self, now: Timestamp) -> Result<Selection<'_>, StoreError> {
        let until = self.until.unwrap_or(now);
        let since = self.since.unwrap_or_else(|| until.saturating_sub(SignedDuration::from_hours(1)).unwrap_or(Timestamp::MIN));
        (since <= until).ok_or_else(|| StoreError::Query(format!("start {since} is later than end {until}")))?;
        let trace = self.trace.as_deref().map(|text| {
            let trace = TraceId::from_hex(text).ok().filter(|trace| text.len() == 32 && *trace != TraceId::INVALID);
            trace.ok_or_else(|| StoreError::Query(format!("`{text}` is no OpenTelemetry trace ID of 32 hexadecimal characters")))
        });
        Ok(Selection { query: self, range: since..=until, received: now, trace: trace.transpose()?, limit: self.limit.unwrap_or(const { NonZero::new(100).unwrap() }) })
    }
}

impl Selection<'_> {
    const fn page<T>(&self, records: Vec<T>) -> Page<T> { Page { since: *self.range.start(), until: *self.range.end(), before: None, omitted: None, records } }

    fn limited_page<T>(&self, total: usize, records: impl Iterator<Item = T>) -> Page<T> {
        let records = records.take(self.limit.get() as usize).collect::<Vec<_>>();
        Page { omitted: NonZero::new(total.saturating_sub(records.len()) as u64), ..self.page(records) }
    }

    fn push(&self, select: &mut QueryBuilder<Sqlite>, time: [&'static str; 2]) {
        select.push("JOIN telemetry_batch AS batch ON batch.sequence = record.batch JOIN telemetry_resource AS resource ON resource.id = record.resource WHERE ");
        self.push_scope(select, time);
        if let Some(trace) = self.trace {
            select.push(" AND record.trace = ").push_bind(trace.to_string());
        }
        if let Some(severity) = self.query.severity {
            select.push(" AND record.severity >= ").push_bind(severity as i32);
        }
        if let Some(text) = &self.query.contains {
            select.push(" AND record.id IN (SELECT rowid FROM telemetry_text WHERE telemetry_text MATCH ").push_bind(format!("\"{}\"*", text.replace('"', "\"\""))).push(")");
        }
        if let Some(metric) = &self.query.metric {
            select.push(" AND (record.batch, record.position) IN (SELECT point.batch, point.position FROM telemetry_point AS point JOIN telemetry_series AS series ON series.id = point.series WHERE ");
            push_metric(select, metric);
            select.push(")");
        }
    }

    fn push_scope(&self, select: &mut QueryBuilder<Sqlite>, [first, last]: [&'static str; 2]) {
        let Query { namespace, environment, service, host, deployment, .. } = self.query;
        select.push("batch.received <= ").push_bind(UnixNanos::from(self.received));
        select.push(" AND ").push(first).push(" <= ").push_bind(UnixNanos::from(*self.range.end()));
        select.push(" AND ").push(last).push(" >= ").push_bind(UnixNanos::from(*self.range.start()));
        [("namespace", namespace), ("environment", environment), ("service", service), ("host", host), ("deployment", deployment)].into_iter().for_each(|(column, stated)| {
            stated.iter().for_each(|value| {
                select.push(" AND resource.").push(column).push(" = ").push_bind(value.clone());
            });
        });
    }
}

fn push_metric(select: &mut QueryBuilder<Sqlite>, metric: &str) { select.push("series.name IN (SELECT ").push_bind(metric.to_owned()).push(r#" || value FROM json_each('["", "_count", "_sum"]'))"#); }
