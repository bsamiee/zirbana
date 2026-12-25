use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::bufread::{ZlibDecoder, ZlibEncoder};
use futures::TryStreamExt;
use jiff::{SignedDuration, Timestamp};
use opentelemetry::trace::TraceId;
use prost::bytes::Bytes;
use serde::{Deserialize, Serialize};
use sqlx::query::Query as Statement;
use sqlx::types::{Json, Text};
use sqlx::{AssertSqlSafe, FromRow, Row};
use sqlx_sqlite::{Sqlite, SqliteArguments, SqliteConnection, SqlitePool, SqliteRow};
use tokio::task::spawn_blocking;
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
use crate::signals::{Batch, Protocol, ServiceIdentity, Signal, read};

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
    ("trace", "trace = unhex(?1 ->> 'trace')"),
    ("severity", "severity >= ?3"),
    (
        "contains",
        r#"sequence IN (SELECT rowid >> 28 FROM telemetry_text WHERE telemetry_text MATCH ('"' || replace(?1 ->> 'contains', '"', '""') || '"*'))
           AND +record.id IN (SELECT rowid FROM telemetry_text WHERE telemetry_text MATCH ('"' || replace(?1 ->> 'contains', '"', '""') || '"*'))"#,
    ),
];

const BATCH: [(&str, &str); 2] = [("signal", "signal = ?1 ->> 'signal'"), ("metric", "metric IN (SELECT value FROM json_each(?4))")];

const UNINDEXED: &str = "
    SELECT sequence, signal, received, payload FROM telemetry_batch
    WHERE sequence < ifnull((SELECT min(id) FROM telemetry_record) >> 28, 1 << 62) ORDER BY sequence DESC LIMIT 1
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

impl FromRow<'_, SqliteRow> for StoredBatch {
    fn from_row(row: &SqliteRow) -> sqlx::Result<Self> {
        let Json(records) = row.try_get::<Json<Vec<(u64, u64, Option<String>)>>, _>("records")?;
        let (runs, traces) = records.into_iter().map(|(position, count, trace)| (position..position + count, trace)).unzip::<_, _, Vec<_>, Vec<_>>();
        let positions = runs.into_iter().flatten().collect::<BTreeSet<_>>();
        let (mut batch, mut position) = (stored_batch(row)?, 0..);
        batch.retain(|| position.next().is_some_and(|position| positions.contains(&position)));
        Ok(Self { sequence: row.try_get("sequence")?, received: row.try_get::<UnixNanos, _>("received")?.into(), batch, traces: traces.into_iter().flatten().collect() })
    }
}

#[derive(Debug, thiserror::Error)]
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

    pub async fn expire(&self, now: Timestamp) -> Result<(), StoreError> { Ok(evict(&mut *self.writer().await?.acquire().await?, now).await?) }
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
        let compressed = spawn_blocking(move || Ok((read(ZlibEncoder::new(&*message, Compression::default()))?, message)));
        let (payload, encoded) = compressed.await.unwrap_or_else(|stopped| Err(stopped.into())).map_err(sqlx::Error::Io)?;
        let (signal, identity, rows, at) = (Text(batch.signal()), identity.map(Text), Rows::new(batch, received), UnixNanos::from(received));
        let mut transaction = self.writer().await?.begin_with("BEGIN IMMEDIATE").await?;
        let stored = sqlx::query("SELECT sequence, payload FROM telemetry_batch WHERE (signal, identity) = (?, ?)").bind(signal).bind(identity).fetch_optional(&mut *transaction).await?;
        let (stored, is_same) = stored.map(|row| Ok::<_, sqlx::Error>((row.try_get::<i64, _>("sequence")?, content(&row)? == encoded))).transpose()?.unzip();
        sqlx::query(
            "
            INSERT INTO telemetry_destination SELECT value, ?3 FROM json_each(?4) WHERE TRUE ON CONFLICT (name) DO UPDATE SET named = max(named, excluded.named);
            UPDATE telemetry_batch SET received = max(received, ?3) WHERE sequence = ?1 AND ?2;
            DELETE FROM telemetry_batch WHERE sequence = ?1 AND NOT ?2;
            ",
        )
        .bind(stored)
        .bind(is_same)
        .bind(at)
        .bind(Json(destinations))
        .execute(&mut *transaction)
        .await?;
        let replayed = stored.filter(|_| is_same == Some(true));
        let sequence = match replayed {
            Some(sequence) => sequence,
            None => {
                let [first, last] = rows.period();
                let inserted = sqlx::query_scalar("INSERT INTO telemetry_batch (signal, identity, payload, received, first, last) VALUES (?, ?, ?, ?, ?, ?) RETURNING sequence");
                let sequence = inserted.bind(signal).bind(identity).bind(payload).bind(at).bind(first).bind(last).fetch_one(&mut *transaction).await?;
                index(&mut transaction, sequence, &rows).await?;
                sequence
            }
        };
        let owed = sqlx::query("INSERT OR IGNORE INTO delivery (topic, destination, item) SELECT 'telemetry', value, json_array(?, ?) FROM json_each(?)");
        owed.bind(signal).bind(sequence).bind(Json(destinations)).execute(&mut *transaction).await?;
        evict(&mut transaction, received).await?;
        transaction.commit().await?;
        Ok(replayed.is_none().then_some(sequence))
    }

    async fn writer(&self) -> Result<&SqlitePool, StoreError> {
        let writer = self.database.writer().await?;
        while sqlx::query(UNINDEXED).fetch_optional(writer).await?.is_some() {
            let mut transaction = writer.begin_with("BEGIN IMMEDIATE").await?;
            if let Some(row) = sqlx::query(UNINDEXED).fetch_optional(&mut *transaction).await? {
                index(&mut transaction, row.try_get("sequence")?, &Rows::new(&stored_batch(&row)?, row.try_get::<UnixNanos, _>("received")?.into())).await?;
            }
            transaction.commit().await?;
        }
        Ok(writer)
    }

    async fn reader(&self) -> Result<SqlitePool, StoreError> {
        let reader = self.database.reader().await?;
        if sqlx::query(UNINDEXED).fetch_optional(&reader).await?.is_some() {
            self.writer().await?;
        }
        Ok(reader)
    }
}

async fn index(connection: &mut SqliteConnection, sequence: i64, rows: &Rows<'_>) -> sqlx::Result<()> {
    sqlx::query(records::RECORDS).bind(sequence).bind(Json(&rows.records)).bind(Json(&rows.resources)).execute(&mut *connection).await?;
    let errors = rows.errors();
    if !errors.is_empty() {
        sqlx::query(records::ERRORS).bind(sequence).bind(Json(errors)).execute(connection).await?;
    }
    Ok(())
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
        let [since, until] =
            self.stored(query, now, &[&RECORD, &BATCH, &[("before", "sequence < ?1 ->> 'before'")]], Some(query.limit().get().saturating_add(1)), |stored| records.push(stored)).await?;
        let has_earlier = records.len() > limit;
        records.truncate(limit);
        Ok(Page { since, until, before: records.last().filter(|_| has_earlier).map(|stored| stored.sequence), omitted: None, records })
    }

    async fn stored(&self, query: &Query, now: Timestamp, filters: &[&[(&str, &str)]], limit: Option<u32>, mut each: impl FnMut(StoredBatch)) -> Result<[Timestamp; 2], StoreError> {
        let (query, period, stated) = query.applied(now, filters)?;
        let sql = format!(
            "WITH period AS MATERIALIZED (
                 SELECT sequence, signal FROM telemetry_batch INDEXED BY telemetry_batch_period
                 WHERE last >= ?1 ->> 'since' AND first <= ?1 ->> 'until' AND received <= ?2 ORDER BY sequence DESC
             ), selected AS (
                 SELECT sequence, json_group_array(json_array(position, count, nullif(lower(hex(trace)), ''))) AS records
                 FROM period CROSS JOIN telemetry_record AS record ON record.id BETWEEN sequence << 28 AND (sequence + 1 << 28) - 1 JOIN telemetry_resource ON telemetry_resource.id = resource
                 WHERE record.first <= ?1 ->> 'until' AND record.last >= ?1 ->> 'since'{stated}
                 GROUP BY sequence ORDER BY sequence DESC LIMIT ifnull(?5, -1)
             )
             SELECT sequence, received, signal, payload, records FROM selected JOIN telemetry_batch USING (sequence) ORDER BY sequence DESC"
        );
        let reader = self.reader().await?;
        let mut rows = query.bound(sql, now).bind(limit).fetch(&reader);
        while let Some(row) = rows.try_next().await? {
            each(StoredBatch::from_row(&row)?);
        }
        Ok(period)
    }

    async fn payloads(&self, sequences: impl IntoIterator<Item = i64>) -> Result<BTreeMap<i64, Batch>, StoreError> {
        let held = sqlx::query("SELECT sequence, signal, payload FROM telemetry_batch WHERE sequence IN (SELECT value FROM json_each(?))").bind(Json(sequences.into_iter().collect::<Vec<_>>()));
        Ok(held.fetch_all(&self.reader().await?).await?.iter().map(|row| Ok((row.try_get("sequence")?, stored_batch(row)?))).collect::<sqlx::Result<_>>()?)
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
        let (query, [since, until], stated) = query.applied(now, filters)?;
        let sql = format!(
            "WITH selected AS NOT MATERIALIZED (
                 {source} JOIN telemetry_batch ON telemetry_batch.sequence = record.batch JOIN telemetry_resource ON telemetry_resource.id = resource
                 WHERE received <= ?2 AND {period}{stated}
             ), {answer} LIMIT ?1 ->> 'limit'"
        );
        let rows = query.bound(sql, now).fetch_all(&self.reader().await?).await?;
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

    fn applied(&self, now: Timestamp, filters: &[&[(&str, &str)]]) -> Result<(Self, [Timestamp; 2], String), StoreError> {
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
        let [since, until] = self.period(now)?;
        let trace = self.trace.as_deref().map(|text| {
            let trace = TraceId::from_hex(text).ok().filter(|trace| text.len() == 32 && *trace != TraceId::INVALID);
            trace.map(|trace| trace.to_string()).ok_or_else(|| StoreError::Query(format!("`{text}` is no OpenTelemetry trace ID of 32 hexadecimal characters")))
        });
        let query = Self { since: Some(since), until: Some(until), trace: trace.transpose()?, limit: Some(self.limit()), ..self.clone() };
        let filters = filters.iter().copied().chain([COMMON.as_slice()]).flatten().copied().collect::<BTreeMap<_, _>>();
        let stated = serde_json::to_value(&query).map_err(encoding)?;
        let stated = stated.as_object().into_iter().flatten().filter(|(_, value)| !value.is_null()).map(|(name, _)| {
            let filter = filters.get(name.as_str()).ok_or_else(|| StoreError::Query(format!("this report has no filter `{name}`")))?;
            Ok(format!(" AND {filter}"))
        });
        let stated = stated.collect::<Result<String, StoreError>>()?;
        Ok((query, [since, until], stated))
    }

    fn bound(&self, sql: String, now: Timestamp) -> Statement<'static, Sqlite, SqliteArguments> {
        let families = self.metric.iter().flat_map(|metric| families(metric)).map(str::to_owned).collect::<Vec<_>>();
        sqlx::query(AssertSqlSafe(sql)).bind(Json(self.clone())).bind(UnixNanos::from(now)).bind(self.severity.map(|severity| severity as i32)).bind(Json(families))
    }
}
