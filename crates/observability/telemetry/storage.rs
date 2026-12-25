use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::bufread::{ZlibDecoder, ZlibEncoder};
use jiff::{SignedDuration, Timestamp};
use opentelemetry::trace::TraceId;
use serde::{Deserialize, Serialize};
use sqlx::types::{Json, Text};
use sqlx::{AssertSqlSafe, FromRow, Row};
use sqlx_sqlite::{SqliteConnection, SqliteRow};
use uuid::Uuid;

pub use self::database::{Database, Queued, UnixNanos};
pub use self::errors::{ErrorGroup, Evidence, Exception};
#[cfg(feature = "export")]
pub use self::exports::{Export, ExportFailure, RefusedBatch};
pub use self::latency::{Latency, LatencyChange, RouteStatistics};
use self::records::Rows;
pub(crate) use self::records::{Record, RecordRow};
pub use self::series::{Sample, StoredSeries};
use crate::metrics::families;
use crate::signals::{Batch, Protocol, Signal, read};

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

const RECORD: [(&str, &str); 3] = [
    ("trace", "trace = ?1 ->> 'trace'"),
    ("severity", "severity >= ?3"),
    ("contains", r#"record.id IN (SELECT rowid FROM telemetry_text WHERE telemetry_text MATCH ('"' || replace(?1 ->> 'contains', '"', '""') || '"*'))"#),
];

const BATCH: [(&str, &str); 2] = [("signal", "signal = ?1 ->> 'signal'"), ("metric", "metric IN (SELECT value FROM json_each(?4))")];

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

impl FromRow<'_, SqliteRow> for StoredBatch {
    fn from_row(row: &SqliteRow) -> sqlx::Result<Self> {
        let Json(records) = row.try_get::<Json<Vec<(u64, Option<String>)>>, _>("records")?;
        let (positions, traces) = records.into_iter().unzip::<_, _, BTreeSet<_>, Vec<_>>();
        let (mut batch, mut position) = (stored_batch(row)?, 0..);
        batch.retain(|| position.next().is_some_and(|position| positions.contains(&position)));
        Ok(Self { sequence: row.try_get("sequence")?, received: row.try_get::<UnixNanos, _>("received")?.into(), batch, traces: traces.into_iter().flatten().collect() })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, sqlx::FromRow)]
pub struct ServiceIdentity {
    pub namespace: Option<String>,
    #[serde(rename = "service")]
    #[sqlx(rename = "service")]
    pub name: Option<String>,
    pub environment: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("open observation store `{}`", path.display())]
    Open { path: PathBuf, source: sqlx::Error },
    #[error("observation query: {0}")]
    Query(String),
    #[error("query the observation store")]
    Database(#[from] sqlx::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    #[must_use]
    pub fn new(path: &Path) -> Self { Self { database: Database::new(path, include_str!("storage.sql")) } }
}

// --- [RETENTION]

impl TelemetryStore {
    pub async fn retention(&self) -> Result<BTreeMap<String, Duration>, StoreError> { self.database.retention().await }

    pub async fn retain(&self, signal: Signal, age: Duration, now: Timestamp) -> Result<(), StoreError> {
        self.database.retain(signal.into(), age).await?;
        self.expire(now).await
    }

    pub async fn expire(&self, now: Timestamp) -> Result<(), StoreError> { evict(&mut *self.database.writer().await?.acquire().await?, now).await }
}

async fn evict(connection: &mut SqliteConnection, now: Timestamp) -> Result<(), StoreError> {
    let expired = sqlx::query(
        "
        DELETE FROM telemetry_batch WHERE sequence IN (
            SELECT sequence FROM retention CROSS JOIN telemetry_batch AS batch ON signal = subject AND received < ?1 - age
            WHERE NOT EXISTS (
                    SELECT 1 FROM delivery AS owed WHERE topic = 'telemetry' AND item = json_array(signal, batch.sequence) AND NOT settled AND EXISTS (
                        SELECT 1 FROM delivery AS named JOIN telemetry_batch AS latest ON latest.sequence = named.item ->> 1
                        WHERE (named.topic, named.destination) = (owed.topic, owed.destination) AND latest.received >= ?1 - age ORDER BY named.sequence DESC LIMIT 1
                    )
                )
                AND NOT EXISTS (
                    SELECT 1 FROM telemetry_record AS record JOIN telemetry_error AS error ON error.record = record.id
                    WHERE record.batch = batch.sequence AND at = (SELECT min(at) FROM telemetry_error WHERE identity = error.identity)
                        AND ?1 - age <= (SELECT max(at) FROM telemetry_error WHERE identity = error.identity)
                )
        )
        ",
    );
    let evicted = expired.bind(UnixNanos::from(now)).execute(&mut *connection).await?.rows_affected();
    sqlx::query("INSERT INTO telemetry_text (telemetry_text, rank) SELECT 'merge', 64 * ?1 WHERE ?1 > 0").bind(i64::try_from(evicted).unwrap_or(i64::MAX)).execute(connection).await?;
    Ok(())
}

// --- [WRITES]

impl TelemetryStore {
    pub async fn record(&self, batch: &Batch, received: Timestamp, identity: Option<Uuid>, destinations: &[&str]) -> Result<Option<i64>, StoreError> {
        let writer = self.database.writer().await?;
        if batch.is_empty() {
            return Ok(None);
        }
        let encoded = |source: serde_json::Error| sqlx::Error::Encode(source.into());
        let (plain, rows) = (batch.encode(Protocol::HttpProtobuf).map_err(encoded)?, serde_json::to_string(&Rows::new(batch, received)).map_err(encoded)?);
        let payload = read(ZlibEncoder::new(plain.as_slice(), Compression::default())).map_err(sqlx::Error::Io)?;
        let (signal, identity) = (Text(batch.signal()), identity.map(Text));
        let mut transaction = writer.begin().await?;
        sqlx::query("DELETE FROM telemetry_batch WHERE (signal, identity) = (?, ?) AND payload <> ?").bind(signal).bind(identity).bind(&payload).execute(&mut *transaction).await?;
        let sequence = sqlx::query_scalar::<_, i64>(
            "
            INSERT INTO telemetry_batch (signal, identity, payload, received, first, last)
            SELECT ?1, ?2, ?3, ?4, min(value ->> 'first'), max(value ->> 'last') FROM json_each(?5, '$.records') WHERE TRUE
            ON CONFLICT DO NOTHING RETURNING sequence
            ",
        )
        .bind(signal)
        .bind(identity)
        .bind(payload)
        .bind(UnixNanos::from(received))
        .bind(&rows)
        .fetch_optional(&mut *transaction)
        .await?;
        if let Some(sequence) = sequence {
            sqlx::query(records::INSERT).bind(sequence).bind(rows).execute(&mut *transaction).await?;
        }
        sqlx::query(
            "
            INSERT OR IGNORE INTO delivery (topic, destination, item)
            SELECT 'telemetry', value, json_array(signal, sequence)
            FROM telemetry_batch CROSS JOIN json_each(?) WHERE sequence = ? OR (signal, identity) = (?, ?)
            ",
        )
        .bind(Json(destinations))
        .bind(sequence)
        .bind(signal)
        .bind(identity)
        .execute(&mut *transaction)
        .await?;
        evict(&mut transaction, received).await?;
        transaction.commit().await?;
        Ok(sequence)
    }
}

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
        let page = self.stored(query, now, &[&RECORD, &BATCH, &[("before", "record.batch < ?1 ->> 'before'")]]).await?;
        Ok(Page { before: page.omitted.and(page.records.last()).map(|record| record.sequence), omitted: None, ..page })
    }

    async fn stored(&self, query: &Query, now: Timestamp, filters: &[&[(&str, &str)]]) -> Result<Page<StoredBatch>, StoreError> {
        self.page(
            query,
            now,
            "SELECT record.batch, position, trace FROM telemetry_record AS record",
            "record.first <= ?1 ->> 'until' AND record.last >= ?1 ->> 'since' AND telemetry_batch.first <= ?1 ->> 'until' AND telemetry_batch.last >= ?1 ->> 'since'",
            filters,
            "newest AS MATERIALIZED (SELECT DISTINCT batch FROM selected ORDER BY batch DESC LIMIT 1 + ?1 ->> 'limit')
             SELECT sequence, received, signal, payload, count(*) OVER () AS total,
                    (SELECT json_group_array(json_array(position, trace)) FROM selected WHERE selected.batch = newest.batch) AS records
             FROM newest JOIN telemetry_batch ON sequence = newest.batch ORDER BY sequence DESC",
        )
        .await
    }

    async fn payloads(&self, sequences: impl IntoIterator<Item = i64>) -> Result<BTreeMap<i64, Batch>, StoreError> {
        let held = sqlx::query("SELECT sequence, signal, payload FROM telemetry_batch WHERE sequence IN (SELECT value FROM json_each(?))").bind(Json(sequences.into_iter().collect::<Vec<_>>()));
        Ok(held.fetch_all(&self.database.reader().await?).await?.iter().map(|row| Ok((row.try_get("sequence")?, stored_batch(row)?))).collect::<sqlx::Result<_>>()?)
    }

    async fn page<Answer: for<'row> FromRow<'row, SqliteRow>>(
        &self,
        query: &Query,
        now: Timestamp,
        source: &str,
        period: &str,
        filters: &[&[(&str, &str)]],
        answer: &str,
    ) -> Result<Page<Answer>, StoreError> {
        const COMMON: [(&str, &str); 8] = [
            ("since", "TRUE"),
            ("until", "TRUE"),
            ("limit", "TRUE"),
            ("namespace", "namespace = ?1 ->> 'namespace'"),
            ("environment", "environment = ?1 ->> 'environment'"),
            ("service", "service = ?1 ->> 'service'"),
            ("host", "host = ?1 ->> 'host'"),
            ("deployment", "deployment IN (?1 ->> 'deployment', ?1 ->> 'baseline')"),
        ];
        let [since, until] = query.period(now)?;
        let trace = query.trace.as_deref().map(|text| {
            let trace = TraceId::from_hex(text).ok().filter(|trace| text.len() == 32 && *trace != TraceId::INVALID);
            trace.map(|trace| trace.to_string()).ok_or_else(|| StoreError::Query(format!("`{text}` is no OpenTelemetry trace ID of 32 hexadecimal characters")))
        });
        let query = Query { since: Some(since), until: Some(until), trace: trace.transpose()?, limit: Some(query.limit()), ..query.clone() };
        let filters = filters.iter().copied().chain([COMMON.as_slice()]).flatten().copied().collect::<BTreeMap<_, _>>();
        let stated = serde_json::to_value(&query).map_err(|error| sqlx::Error::Encode(error.into()))?;
        let stated = stated.as_object().into_iter().flatten().filter(|(_, value)| !value.is_null()).map(|(name, _)| {
            let filter = filters.get(name.as_str()).ok_or_else(|| StoreError::Query(format!("this report has no filter `{name}`")))?;
            Ok(format!(" AND {filter}"))
        });
        let stated = stated.collect::<Result<String, StoreError>>()?;
        let sql = format!(
            "WITH selected AS NOT MATERIALIZED (
                 {source} JOIN telemetry_batch ON telemetry_batch.sequence = record.batch JOIN telemetry_resource ON telemetry_resource.id = resource
                 WHERE received <= ?2 AND {period}{stated}
             ), {answer} LIMIT ?1 ->> 'limit'"
        );
        let severity = query.severity.map(|severity| severity as i32);
        let families = Json(query.metric.iter().flat_map(|metric| families(metric)).collect::<Vec<_>>());
        let rows = sqlx::query(AssertSqlSafe(sql)).bind(Json(&query)).bind(UnixNanos::from(now)).bind(severity).bind(families).fetch_all(&self.database.reader().await?).await?;
        let total = rows.first().map_or(Ok(0), |row| row.try_get::<u64, _>("total"))?;
        let records = rows.iter().map(Answer::from_row).collect::<Result<Vec<_>, _>>()?;
        Ok(Page { since, until, before: None, omitted: NonZero::new(total - records.len() as u64), records })
    }
}

fn stored_batch(row: &SqliteRow) -> sqlx::Result<Batch> {
    let Text(signal) = row.try_get("signal")?;
    Batch::decode(signal, Protocol::HttpProtobuf, &read(ZlibDecoder::new(row.try_get::<&[u8], _>("payload")?))?).map_err(sqlx::Error::Decode)
}

impl Query {
    fn limit(&self) -> NonZero<u32> { self.limit.unwrap_or(const { NonZero::new(100).unwrap() }) }

    fn period(&self, now: Timestamp) -> Result<[Timestamp; 2], StoreError> {
        let until = self.until.unwrap_or(now);
        let since = self.since.unwrap_or_else(|| until.saturating_sub(SignedDuration::from_hours(1)).unwrap_or(Timestamp::MIN));
        (since <= until).then(|| [since, until].map(|at| UnixNanos::from(at).into())).ok_or_else(|| StoreError::Query(format!("start {since} is later than end {until}")))
    }
}
