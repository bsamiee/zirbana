use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::bufread::{ZlibDecoder, ZlibEncoder};
use futures::TryStreamExt;
use futures::future::OptionFuture;
use jiff::{SignedDuration, Timestamp};
use opentelemetry::trace::TraceId;
use prost::bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::types::{Json, Text};
use sqlx::{AssertSqlSafe, ConnectOptions, FromRow, Row, Transaction};
use sqlx_sqlite::{Sqlite, SqliteConnectOptions, SqliteConnection, SqliteExecutor, SqliteRow};
use tokio::task::spawn_blocking;
use uuid::Uuid;

pub use self::database::{Database, Queued, UnixNanos};
pub use self::errors::{ErrorGroup, Exception};
#[cfg(feature = "export")]
pub use self::exports::{Export, ExportFailure, RefusedBatch};
pub use self::latency::{Latency, LatencyChange, RouteStatistics};
pub(crate) use self::records::{Record, RecordRow};
use self::records::{index, placed};
pub use self::series::{Sample, StoredSeries};
use crate::metrics::families;
use crate::protocol::Protocol;
use crate::signals::{Batch, ServiceIdentity, Signal, read};

// --- [MODULES] -------------------------------------------------------------------------

mod database;
mod display;
mod errors;
#[cfg(feature = "export")]
mod exports;
mod latency;
mod records;
mod series;

// --- [VALUES] --------------------------------------------------------------------------

const MATCHED: &str = "
    ifnull(namespace = ?1 ->> 'namespace', ?1 ->> 'namespace' IS NULL) AND ifnull(environment = ?1 ->> 'environment', ?1 ->> 'environment' IS NULL)
    AND ifnull(service = ?1 ->> 'service', ?1 ->> 'service' IS NULL) AND ifnull(host = ?1 ->> 'host', ?1 ->> 'host' IS NULL)
    AND (?1 ->> 'deployment' IS NULL OR deployment IN (?1 ->> 'deployment', ?1 ->> 'baseline')) AND ifnull(severity >= ?1 ->> 'severity', ?1 ->> 'severity' IS NULL)
";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TelemetryStore {
    database: Database,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Query {
    pub signal: Option<Signal>,
    #[serde(serialize_with = "jiff::fmt::serde::timestamp::nanosecond::optional::serialize")]
    pub since: Option<Timestamp>,
    #[serde(serialize_with = "jiff::fmt::serde::timestamp::nanosecond::optional::serialize")]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::Display, strum::EnumString, strum::IntoStaticStr, strum::VariantArray)]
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

#[derive(Debug, Serialize, strum::EnumDiscriminants)]
#[strum_discriminants(name(QueryKind), derive(Default, Deserialize, strum::Display, strum::EnumString, strum::IntoStaticStr, strum::VariantArray))]
#[strum_discriminants(serde(rename_all = "lowercase"), strum(serialize_all = "lowercase"))]
#[serde(untagged)]
pub enum QueryResult {
    #[strum_discriminants(default)]
    Batches(Page<StoredBatch>),
    Errors(Page<ErrorGroup>),
    Series(Page<StoredSeries>),
    Services(Page<RouteStatistics>),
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

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    #[error("open observation store `{}`: {error}", path.display())]
    Open { path: PathBuf, error: sqlx::Error },
    #[error("observation query: {0}")]
    Query(String),
    #[error("query the observation store: {error}")]
    Database { error: sqlx::Error },
}

impl From<sqlx::Error> for StoreError {
    fn from(error: sqlx::Error) -> Self { Self::Database { error } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    #[must_use]
    pub fn new(path: &Path) -> Self { Self { database: Database::new(path, include_str!("storage.sql")).deriving(include_str!("storage/index.sql")) } }
}

// --- [RETENTION]

impl TelemetryStore {
    pub async fn retention(&self) -> Result<BTreeMap<String, Duration>, StoreError> { self.database.retention().await }

    pub async fn retain(&self, signal: Signal, age: Duration, now: Timestamp) -> Result<(), StoreError> {
        self.database.retain(signal.into(), age).await?;
        self.expire(now).await
    }

    pub async fn expire(&self, now: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.indexed().await?;
        evict(&mut transaction, now).await?;
        Ok(transaction.commit().await?)
    }
}

async fn evict(connection: &mut SqliteConnection, now: Timestamp) -> sqlx::Result<()> {
    let expired = sqlx::query(
        "
        DELETE FROM telemetry_batch WHERE sequence IN (
            SELECT sequence FROM retention CROSS JOIN telemetry_batch AS batch ON signal = subject AND received < ?1 - age
            WHERE NOT EXISTS (
                SELECT 1 FROM delivery JOIN telemetry_destination ON name = destination
                WHERE topic = 'telemetry' AND item = json_array(signal, batch.sequence) AND NOT settled AND named >= ?1 - age
            )
        );
        DELETE FROM telemetry_destination WHERE named < ?1 - (SELECT max(age) FROM retention);
        ",
    );
    expired.bind(UnixNanos::from(now)).execute(connection).await.map(drop)
}

// --- [WRITES]

impl TelemetryStore {
    pub async fn record(&self, batch: &Batch, received: Timestamp, identity: Option<Uuid>, destinations: &[&str]) -> Result<Option<i64>, StoreError> {
        self.record_encoded(batch, batch.encode(Protocol::HttpProtobuf).map_err(encoding)?.into(), received, identity, destinations).await
    }

    pub(crate) async fn record_encoded(&self, batch: &Batch, message: Bytes, received: Timestamp, identity: Option<Uuid>, destinations: &[&str]) -> Result<Option<i64>, StoreError> {
        if batch.is_empty() {
            return Ok(None);
        }
        let compressed = spawn_blocking(move || Ok((read(ZlibEncoder::new(&*message, Compression::new(3)))?, message)));
        let rows = batch.rows(received);
        let (first, last) = placed(&rows).map(|(.., row)| (row.first, row.last)).reduce(|(first, last), (start, end)| (first.min(start), last.max(end))).unzip();
        let (payload, encoded) = compressed.await.unwrap_or_else(|stopped| Err(stopped.into())).map_err(sqlx::Error::Io)?;
        let (signal, identity) = (Text(batch.signal()), identity.map(Text));
        let mut transaction = self.indexed().await?;
        let held = sqlx::query("SELECT sequence, payload FROM telemetry_batch WHERE (signal, identity) = (?, ?)").bind(signal).bind(identity).fetch_optional(&mut *transaction).await?;
        let repeated = held.map(|row| Ok::<_, sqlx::Error>((content(&row)? == encoded).then_some(row.try_get::<i64, _>("sequence")?))).transpose()?.flatten();
        let recorded = sqlx::query_scalar::<_, i64>(
            "
            INSERT INTO telemetry_destination SELECT value, ?1 FROM json_each(?2) WHERE TRUE ON CONFLICT (name) DO UPDATE SET named = max(named, excluded.named);
            UPDATE telemetry_batch SET received = max(received, ?1) WHERE sequence = ?3;
            DELETE FROM telemetry_batch WHERE sequence IS NOT ?3 AND (signal, identity) = (?4, ?5);
            INSERT INTO telemetry_batch (received, signal, identity, payload, first, last) SELECT ?1, ?4, ?5, ?6, ?7, ?8 WHERE ?3 IS NULL RETURNING sequence;
            ",
        );
        let recorded = recorded.bind(UnixNanos::from(received)).bind(Json(destinations)).bind(repeated).bind(signal).bind(identity).bind(payload).bind(first).bind(last);
        let recorded = recorded.fetch_optional(&mut *transaction).await?;
        if let Some(sequence) = recorded {
            index(&mut transaction, sequence, &rows).await?;
        }
        let owed = sqlx::query("INSERT OR IGNORE INTO delivery (topic, destination, item) SELECT 'telemetry', value, json_array(?, ?) FROM json_each(?)");
        owed.bind(signal).bind(recorded.or(repeated)).bind(Json(destinations)).execute(&mut *transaction).await?;
        evict(&mut transaction, received).await?;
        transaction.commit().await?;
        Ok(recorded)
    }

    async fn indexed(&self) -> Result<Transaction<'static, Sqlite>, StoreError> {
        let writer = self.database.writer().await?;
        loop {
            let mut transaction = writer.begin_with("BEGIN IMMEDIATE").await?;
            let Some(row) = unindexed(&mut *transaction).await? else { break Ok(transaction) };
            let batch = stored_batch(&row)?;
            index(&mut transaction, row.try_get("sequence")?, &batch.rows(row.try_get::<UnixNanos, _>("received")?.into())).await?;
            transaction.commit().await?;
        }
    }

    async fn snapshot(&self) -> Result<Transaction<'static, Sqlite>, StoreError> {
        let reader = self.database.reader().await?;
        loop {
            let mut snapshot = reader.begin().await?;
            if unindexed(&mut *snapshot).await?.is_none() {
                break Ok(snapshot);
            }
            self.indexed().await?.rollback().await?;
        }
    }
}

async fn unindexed(database: impl SqliteExecutor<'_>) -> sqlx::Result<Option<SqliteRow>> {
    let earlier = "SELECT sequence, signal, received, payload FROM telemetry_batch WHERE sequence < ifnull((SELECT min(batch) FROM telemetry_source), 1 << 62) ORDER BY sequence DESC LIMIT 1";
    sqlx::query(earlier).fetch_optional(database).await
}

fn encoding(source: serde_json::Error) -> sqlx::Error { sqlx::Error::Encode(source.into()) }

// --- [QUERIES]

impl TelemetryStore {
    pub async fn search(&self, kind: QueryKind, query: &Query, now: Timestamp) -> Result<QueryResult, StoreError> {
        Ok(match kind {
            QueryKind::Batches => QueryResult::Batches(self.batches(query, now).await?),
            QueryKind::Errors => QueryResult::Errors(self.errors(query, now).await?),
            QueryKind::Series => QueryResult::Series(self.series(query, now).await?),
            QueryKind::Services => QueryResult::Services(self.latencies(query, now).await?),
        })
    }

    pub async fn batches(&self, query: &Query, now: Timestamp) -> Result<Page<StoredBatch>, StoreError> {
        let (limit, mut records) = (query.limit().get() as usize, Vec::new());
        let [since, until] = self.stored(query, now, &["signal", "metric", "trace", "severity", "contains", "before"], limit + 1, |stored| records.push(stored)).await?;
        let has_earlier = records.len() > limit;
        records.truncate(limit);
        Ok(Page { since, until, before: records.last().filter(|_| has_earlier).map(|stored| stored.sequence), omitted: None, records })
    }

    async fn stored(&self, query: &Query, now: Timestamp, filters: &[&str], limit: usize, mut each: impl FnMut(StoredBatch)) -> Result<[Timestamp; 2], StoreError> {
        let (query, stated, period) = query.applied(now, filters)?;
        let sql = format!(
            "WITH period AS MATERIALIZED (
                 SELECT sequence FROM telemetry_batch INDEXED BY telemetry_batch_period
                 WHERE last >= ?1 ->> 'since' AND first <= ?1 ->> 'until' AND received <= ?2 AND ifnull(signal = ?1 ->> 'signal', ?1 ->> 'signal' IS NULL)
                     AND ifnull(sequence < ?1 ->> 'before', TRUE)
                     AND (?1 ->> 'keys' IS NULL OR sequence IN (SELECT rowid >> 28 FROM telemetry_text WHERE telemetry_text MATCH ?1 ->> 'keys'))
                     AND (?1 ->> 'contains' IS NULL OR sequence IN (SELECT rowid >> 28 FROM telemetry_text WHERE telemetry_text MATCH ?1 ->> 'contains'))
                 ORDER BY sequence DESC
             )
             SELECT sequence, received, signal, payload, (
                 SELECT json_group_array(position) FROM telemetry_source JOIN telemetry_resource AS resource ON resource.id = resource WHERE batch = sequence AND {MATCHED}
             ) AS sources
             FROM period CROSS JOIN telemetry_batch USING (sequence) WHERE sources <> '[]' ORDER BY sequence DESC"
        );
        let (mut snapshot, mut left) = (self.snapshot().await?, limit);
        let words = query.contains.is_some().then(|| SqliteConnectOptions::new().in_memory(true));
        let mut words = OptionFuture::from(words.as_ref().map(ConnectOptions::connect)).await.transpose()?;
        let mut rows = sqlx::query(AssertSqlSafe(sql)).bind(Json(stated)).bind(UnixNanos::from(now)).fetch(&mut *snapshot);
        while left > 0
            && let Some(row) = rows.try_next().await?
        {
            if let Some(stored) = query.held(words.as_mut(), &row).await? {
                each(stored);
                left -= 1;
            }
        }
        Ok(period)
    }

    async fn page<Answer: for<'row> FromRow<'row, SqliteRow>>(&self, query: &Query, now: Timestamp, filters: &[&str], answer: &str) -> Result<Page<Answer>, StoreError> {
        let (_, stated, [since, until]) = query.applied(now, filters)?;
        let sql = format!(
            "WITH record AS NOT MATERIALIZED (
                 SELECT latest.*, attributes, namespace, service, environment, deployment, version
                 FROM telemetry_latest AS latest JOIN telemetry_batch ON sequence = batch JOIN telemetry_resource ON telemetry_resource.id = resource
                 WHERE received <= ?2 AND {MATCHED} AND ifnull(trace = unhex(?1 ->> 'trace'), ?1 ->> 'trace' IS NULL)
                     AND (?1 ->> 'contains' IS NULL OR latest.id IN (SELECT rowid FROM telemetry_text WHERE telemetry_text MATCH ?1 ->> 'contains'))
             ), {answer} LIMIT ?1 ->> 'limit'"
        );
        let rows = sqlx::query(AssertSqlSafe(sql)).bind(Json(stated)).bind(UnixNanos::from(now)).fetch_all(&mut *self.snapshot().await?).await?;
        let total = rows.first().map_or(Ok(0), |row| row.try_get::<u64, _>("total"))?;
        let records = rows.iter().map(Answer::from_row).collect::<Result<Vec<_>, _>>()?;
        Ok(Page { since, until, before: None, omitted: NonZero::new(total - records.len() as u64), records })
    }
}

fn stored_batch(row: &SqliteRow) -> sqlx::Result<Batch> {
    let Text(signal) = row.try_get("signal")?;
    Batch::decode(signal, Protocol::HttpProtobuf, &content(row)?).map_err(sqlx::Error::Decode)
}

fn content(row: &SqliteRow) -> sqlx::Result<Vec<u8>> { Ok(read(ZlibDecoder::new(row.try_get::<&[u8], _>("payload")?))?) }

impl Query {
    fn limit(&self) -> NonZero<u32> { self.limit.unwrap_or(const { NonZero::new(100).unwrap() }) }

    fn period(&self, now: Timestamp) -> Result<[Timestamp; 2], StoreError> {
        let until = self.until.unwrap_or(now);
        let since = self.since.unwrap_or_else(|| until.saturating_sub(SignedDuration::from_hours(1)).unwrap_or(Timestamp::MIN));
        (since <= until).then(|| [since, until].map(|at| UnixNanos::from(at).into())).ok_or_else(|| StoreError::Query(format!("start {since} is later than end {until}")))
    }

    fn applied(&self, now: Timestamp, filters: &[&str]) -> Result<(Self, Value, [Timestamp; 2]), StoreError> {
        let [since, until] = self.period(now)?;
        let trace = self.trace.as_deref().map(|text| {
            let trace = TraceId::from_hex(text).ok().filter(|trace| text.len() == 32 && *trace != TraceId::INVALID);
            trace.map(|trace| trace.to_string()).ok_or_else(|| StoreError::Query(format!("`{text}` is no OpenTelemetry trace ID of 32 hexadecimal characters")))
        });
        let phrase = |text: &str| format!("\"{}\"", text.replace('"', "\"\""));
        let contains = self.contains.as_deref().map(|text| format!("body : {} *", phrase(text)));
        let query = Self { since: Some(since), until: Some(until), trace: trace.transpose()?, contains, limit: Some(self.limit()), ..self.clone() };
        let stated = serde_json::to_value(&query).map_err(encoding)?;
        let stated = stated.as_object().into_iter().flatten().map(|(name, value)| (name.as_str(), value.clone()));
        let common = ["since", "until", "limit", "namespace", "environment", "service", "host", "deployment"];
        let refused = stated.clone().find(|(name, value)| !value.is_null() && !common.iter().chain(filters).any(|filter| filter == name));
        refused.map_or(Ok(()), |(name, _)| Err(StoreError::Query(format!("this report has no filter `{name}`"))))?;
        let metric = query.metric.as_deref().map(|metric| families(metric).map(|name| phrase(&hex::encode(name))).collect::<Vec<_>>().join(" OR "));
        let keys = [query.trace.as_ref(), metric.as_ref()].into_iter().flatten().map(|keys| format!("keys : ({keys})")).collect::<Vec<_>>();
        let read = [("keys", (!keys.is_empty()).then(|| keys.join(" AND ")).into()), ("severity", query.severity.map(|severity| severity as i32).into())];
        let stated = stated.chain(read).collect();
        Ok((query, stated, [since, until]))
    }

    async fn held(&self, words: Option<&mut SqliteConnection>, stored: &SqliteRow) -> Result<Option<StoredBatch>, StoreError> {
        let (mut batch, received) = (stored_batch(stored)?, stored.try_get::<UnixNanos, _>("received")?.into());
        let (rows, Json(sources)) = (batch.rows(received), stored.try_get::<Json<BTreeSet<usize>>, _>("sources")?);
        let mut held = placed(&rows).filter(|(_, source, row)| sources.contains(source) && self.matches(row)).map(|(position, _, row)| (position as u64, row)).collect::<BTreeMap<_, _>>();
        if let Some((contains, words)) = self.contains.as_ref().zip(words) {
            let found = sqlx::query_scalar::<_, u64>(
                "
                CREATE VIRTUAL TABLE IF NOT EXISTS line USING fts5 (body, content = '');
                INSERT INTO line (line) VALUES ('delete-all');
                INSERT INTO line (rowid, body) SELECT value ->> 0, value ->> 1 FROM json_each(?1);
                SELECT rowid FROM line WHERE line MATCH ?2;
                ",
            );
            let texts = held.iter().filter_map(|(position, row)| Some((position, row.text.as_deref()?))).collect::<Vec<_>>();
            let found = found.bind(Json(texts)).bind(contains).fetch_all(words).await?.into_iter().collect::<BTreeSet<_>>();
            held.retain(|position, _| found.contains(position));
        }
        let traces = held.values().flat_map(|row| &row.traces).cloned().collect();
        let (positions, mut next) = (held.into_keys().collect::<BTreeSet<_>>(), 0..);
        batch.retain(|| next.next().is_some_and(|position| positions.contains(&position)));
        Ok((!positions.is_empty()).then_some(StoredBatch { sequence: stored.try_get("sequence")?, received, batch, traces }))
    }

    fn matches(&self, row: &RecordRow<'_>) -> bool {
        self.until.is_none_or(|until| row.first <= until.into())
            && self.since.is_none_or(|since| row.last >= since.into())
            && self.trace.as_ref().is_none_or(|trace| row.traces.contains(trace))
            && self.severity.is_none_or(|least| row.severity.is_some_and(|severity| severity >= least as i32))
            && self.metric.as_ref().is_none_or(|metric| families(metric).any(|name| row.metric == Some(name)))
    }
}
