use core::{future::ready, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::bufread::{ZlibDecoder, ZlibEncoder};
use futures::{StreamExt, TryStreamExt};
use jiff::{SignedDuration, Timestamp};
use prost::bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::types::{Json, Text};
use sqlx::{AssertSqlSafe, FromRow, Row, Transaction};
use sqlx_sqlite::{Sqlite, SqliteExecutor, SqliteRow};
use tokio::task::spawn_blocking;
use uuid::Uuid;

use self::records::{hex_identifier, index_batch};
use crate::signals::{Batch, ServiceIdentity, Signal, read};
use crate::{Protocol, metrics::families};

// --- [MODULES] -------------------------------------------------------------------------

mod database;
#[cfg(feature = "export")]
mod delivery;
mod display;
mod errors;
mod latency;
mod records;
mod series;

// --- [VALUES] --------------------------------------------------------------------------

const MATCHED: &str = "
    ifnull(namespace = ?1 ->> 'namespace', ?1 ->> 'namespace' IS NULL) AND ifnull(environment = ?1 ->> 'environment', ?1 ->> 'environment' IS NULL)
    AND ifnull(service = ?1 ->> 'service', ?1 ->> 'service' IS NULL) AND ifnull(host = ?1 ->> 'host', ?1 ->> 'host' IS NULL)
    AND (?1 ->> 'instance' IS NULL OR attributes ->> 'service.instance.id' = ?1 ->> 'instance')
    AND (?1 ->> 'deployment' IS NULL OR deployment IN (?1 ->> 'deployment', ?1 ->> 'baseline')) AND ifnull(severity >= ?1 ->> 'severity', ?1 ->> 'severity' IS NULL)
";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TelemetryStore {
    database: Database,
}

pub(crate) enum Receipt<'source> {
    Record(Option<Uuid>),
    Journal {
        source: &'source str,
        position: &'source str,
    },
    #[cfg(feature = "receive")]
    Forwarded {
        identity: Option<Uuid>,
        origin: Option<Timestamp>,
        history: Option<Timestamp>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    pub age: Duration,
    pub bytes: Option<NonZero<u64>>,
    pub backlog: Option<NonZero<u64>> = None,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Query {
    pub signal: Option<Signal>,
    pub since: Option<Timestamp>,
    pub until: Option<Timestamp>,
    pub namespace: Option<String>,
    pub environment: Option<String>,
    pub service: Option<String>,
    pub instance: Option<String>,
    pub route: Option<String>,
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
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "LogSeverity"))]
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

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, derive_more::Display, strum::EnumDiscriminants)]
#[strum_discriminants(name(QueryKind), derive(Default, Deserialize, strum::Display, strum::EnumString, strum::IntoStaticStr, strum::VariantArray))]
#[cfg_attr(feature = "schema", strum_discriminants(derive(schemars::JsonSchema)))]
#[strum_discriminants(serde(rename_all = "lowercase"), strum(serialize_all = "lowercase"))]
#[serde(untagged)]
pub enum QueryResult {
    #[strum_discriminants(default)]
    Batches(Page<StoredBatch>),
    Errors(Page<ErrorGroup>),
    Exports(Page<QueueStatus>),
    Routes(Page<RouteStatistics>),
    Series(Page<StoredSeries>),
    Services(Page<RouteStatistics>),
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", schemars(rename = "Page_of_{T}"))]
pub struct Page<T> {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub since: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub until: Timestamp,
    pub before: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub omitted: Option<NonZero<u64>>,
    pub records: Vec<T>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize)]
pub struct StoredBatch {
    pub sequence: i64,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub received: Timestamp,
    pub batch: Batch,
    pub traces: BTreeSet<String>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize)]
pub struct QueueStatus {
    pub destination: String,
    pub signal: Signal,
    pub pending: u64,
    pub bytes: u64,
    pub dropped: u64,
    pub refused: u64,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub oldest: Option<Timestamp>,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub attempted: Option<Timestamp>,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub available: Option<Timestamp>,
    pub failure: Option<String>,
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
    #[cfg(feature = "receive")]
    #[error("query the shared observation store")]
    Receiver(#[source] Box<dyn core::error::Error + Send + Sync>),
    #[error("the compressed {signal} batch exceeds its retention limit of {limit} bytes")]
    Oversized { signal: Signal, limit: u64 },
    #[error("telemetry delivery {sequence} was evicted or claimed by another sender before settlement")]
    Displaced { sequence: i64 },
    #[error("query the observation store: {error}")]
    Database {
        #[source]
        error: sqlx::Error,
    },
}

impl From<sqlx::Error> for StoreError {
    fn from(error: sqlx::Error) -> Self { Self::Database { error } }
}

impl TelemetryStore {
    #[must_use]
    pub fn new(path: &Path) -> Self { Self { database: Database::new(path, include_str!("storage.sql")).with_derived_schema(include_str!("storage/index.sql")) } }

    // --- [WRITES]

    pub async fn record(&self, batch: &Batch, received: Timestamp, identity: Option<Uuid>, destinations: &[&str]) -> Result<Option<i64>, StoreError> {
        self.record_encoded(batch, batch.encode(Protocol::HttpProtobuf).map_err(encoding)?.into(), received, Receipt::Record(identity), destinations).await
    }

    pub async fn checkpoint(&self, source: &str) -> Result<Option<String>, StoreError> {
        Ok(sqlx::query_scalar("SELECT position FROM telemetry_checkpoint WHERE source = ?").bind(source).fetch_optional(&self.database.reader().await?).await?)
    }

    pub async fn record_checkpoint(&self, batch: &Batch, received: Timestamp, destinations: &[&str], source: &str, cursor: &str) -> Result<(), StoreError> {
        self.record_encoded(batch, batch.encode(Protocol::HttpProtobuf).map_err(encoding)?.into(), received, Receipt::Journal { source, position: cursor }, destinations).await.map(drop)
    }

    pub(crate) async fn record_encoded(&self, batch: &Batch, message: Bytes, now: Timestamp, receipt: Receipt<'_>, destinations: &[&str]) -> Result<Option<i64>, StoreError> {
        let (identity, received, origin, refresh) = match receipt {
            Receipt::Record(identity) => (identity, now, now, true),
            Receipt::Journal { .. } => (None, now, now, false),
            #[cfg(feature = "receive")]
            Receipt::Forwarded { identity, origin, history } => (identity, history.unwrap_or(now).min(now), origin.or(history).unwrap_or(now), false),
        };
        if batch.is_empty() {
            if let Receipt::Journal { source, position } = receipt {
                let mut transaction = self.indexed_writer().await?;
                save_checkpoint(&mut transaction, source, position).await?;
                expire_and_commit(transaction, now).await?;
            }
            return Ok(None);
        }
        let compressed = spawn_blocking(move || read(ZlibEncoder::new(&*message, Compression::new(3))));
        let rows = batch.rows(received);
        let payload = compressed.await.unwrap_or_else(|stopped| Err(stopped.into())).map_err(sqlx::Error::Io)?;
        let (signal, mut transaction) = (Text(batch.signal()), self.indexed_writer().await?);
        if let Receipt::Journal { source, position } = receipt
            && !save_checkpoint(&mut transaction, source, position).await?
        {
            return Ok(None);
        }
        let limit = sqlx::query_scalar::<_, Option<u64>>("SELECT bytes FROM telemetry_limit WHERE signal = ?").bind(signal).fetch_one(&mut *transaction).await?;
        let bytes = payload.len() as u64;
        limit.filter(|limit| bytes > *limit).map_or(Ok(()), |limit| Err(StoreError::Oversized { signal: batch.signal(), limit }))?;
        let stored = sqlx::query_as::<_, (i64, bool)>(
            "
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
        let Some((sequence, is_new)) = stored.bind(UnixNanos::from(origin)).fetch_optional(&mut *transaction).await? else { return Ok(None) };
        if is_new {
            index_batch(&mut transaction, sequence, &rows).await?;
        }
        let owed = sqlx::query(
            "INSERT INTO telemetry_delivery (batch, signal, destination, bytes, replica)
             SELECT ?1, ?2, value, ?3, value IN (SELECT destination FROM telemetry_replica) FROM json_each(?4)
             WHERE NOT EXISTS (SELECT 1 FROM telemetry_delivery WHERE batch = ?1 AND destination = value AND NOT history)
             ON CONFLICT DO NOTHING",
        );
        owed.bind(sequence).bind(signal).bind(bytes.cast_signed()).bind(Json(destinations)).execute(&mut *transaction).await?;
        expire_and_commit(transaction, now).await?;
        Ok(is_new.then_some(sequence))
    }

    async fn indexed_writer(&self) -> Result<Transaction<'static, Sqlite>, StoreError> {
        let writer = self.database.writer().await?;
        loop {
            let mut transaction = writer.begin_with("BEGIN IMMEDIATE").await?;
            let Some(row) = previous_unindexed_batch(&mut *transaction).await? else { break Ok(transaction) };
            let batch = decode_stored_batch(&row)?;
            index_batch(&mut transaction, row.try_get("sequence")?, &batch.rows(row.try_get::<UnixNanos, _>("received")?.into())).await?;
            transaction.commit().await?;
        }
    }

    async fn indexed_snapshot(&self) -> Result<Transaction<'static, Sqlite>, StoreError> {
        let reader = self.database.reader().await?;
        loop {
            let mut snapshot = reader.begin().await?;
            if previous_unindexed_batch(&mut *snapshot).await?.is_none() {
                break Ok(snapshot);
            }
            snapshot.rollback().await?;
            self.indexed_writer().await?.rollback().await?;
        }
    }

    // --- [RETENTION]

    pub async fn retention(&self) -> Result<BTreeMap<String, Duration>, StoreError> { self.database.retention().await }

    pub async fn retain(&self, signal: Signal, age: Duration, now: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.indexed_writer().await?;
        sqlx::query("UPDATE retention SET age = ? WHERE subject = ?").bind(i64::try_from(age.as_nanos()).unwrap_or(i64::MAX)).bind(Text(signal)).execute(&mut *transaction).await?;
        Ok(expire_and_commit(transaction, now).await?)
    }

    pub async fn apply_retention(&self, policy: impl IntoIterator<Item = (Signal, Retention)>, now: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.indexed_writer().await?;
        let count = |value: Option<NonZero<u64>>| value.map(|limit| i64::try_from(limit.get()).unwrap_or(i64::MAX));
        for (signal, Retention { age, bytes, backlog }) in policy {
            let age = i64::try_from(age.as_nanos()).unwrap_or(i64::MAX);
            let limits = sqlx::query(
                "
                UPDATE retention SET age = ?2 WHERE subject = ?1;
                UPDATE telemetry_limit SET bytes = ?3, backlog = ?4 WHERE signal = ?1;
                ",
            );
            limits.bind(Text(signal)).bind(age).bind(count(bytes)).bind(count(backlog)).execute(&mut *transaction).await?;
        }
        Ok(expire_and_commit(transaction, now).await?)
    }

    pub async fn abandon(&self, destination: &str, now: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.indexed_writer().await?;
        sqlx::query(
            "UPDATE telemetry_delivery SET outcome = 'abandoned' WHERE destination = ?1 AND outcome IS NULL;
             UPDATE telemetry_queue SET owner = NULL, available = NULL, failure = NULL WHERE destination = ?1;",
        )
        .bind(destination)
        .execute(&mut *transaction)
        .await?;
        Ok(expire_and_commit(transaction, now).await?)
    }

    pub async fn replicate(&self, destination: &str, target: Option<&str>, now: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.indexed_writer().await?;
        expire_history(&mut transaction, now).await?;
        let change = match target {
            Some(target) => sqlx::query("INSERT INTO telemetry_replica VALUES (?, ?) ON CONFLICT (destination) DO UPDATE SET target = excluded.target WHERE target <> excluded.target")
                .bind(destination)
                .bind(target),
            None => sqlx::query("DELETE FROM telemetry_replica WHERE destination = ?").bind(destination),
        };
        if change.execute(&mut *transaction).await?.rows_affected() > 0 {
            let redirect = sqlx::query(
                "
                UPDATE telemetry_queue SET owner = NULL, available = NULL, failure = NULL WHERE destination = ?1;
                UPDATE telemetry_delivery SET outcome = 'abandoned' WHERE destination = ?1 AND history AND outcome IS NULL AND NOT ?2;
                DELETE FROM telemetry_delivery WHERE destination = ?1 AND replica AND outcome IS NOT NULL;
                UPDATE telemetry_delivery SET replica = ?2 WHERE destination = ?1 AND outcome IS NULL;
                WITH history AS MATERIALIZED (
                    SELECT batch.sequence, batch.signal, received, length(payload) AS bytes, capacity - coalesce(queue.bytes, 0) AS budget,
                           sum(length(payload)) OVER (PARTITION BY batch.signal ORDER BY received DESC, batch.sequence DESC) AS total
                    FROM telemetry_batch AS batch JOIN telemetry_limit USING (signal)
                    LEFT JOIN telemetry_queue AS queue ON queue.destination = ?1 AND queue.signal = batch.signal
                    WHERE ?2 AND NOT EXISTS (SELECT 1 FROM telemetry_delivery AS owed WHERE owed.destination = ?1 AND owed.batch = batch.sequence AND owed.replica)
                )
                INSERT INTO telemetry_delivery (batch, signal, destination, bytes, replica, history, outcome)
                SELECT sequence, signal, ?1, bytes, TRUE, TRUE, iif(total > budget, 'dropped', NULL) FROM history ORDER BY received, sequence;
                ",
            );
            redirect.bind(destination).bind(target.is_some()).execute(&mut *transaction).await?;
        }
        Ok(transaction.commit().await?)
    }

    pub async fn expire(&self, now: Timestamp) -> Result<(), StoreError> { Ok(expire_and_commit(self.indexed_writer().await?, now).await?) }

    // --- [QUERIES]

    pub async fn search(&self, kind: QueryKind, query: &Query, now: Timestamp) -> Result<QueryResult, StoreError> {
        Ok(match kind {
            QueryKind::Batches => QueryResult::Batches(self.batches(query, now).await?),
            QueryKind::Errors => QueryResult::Errors(self.errors(query, now).await?),
            QueryKind::Exports => QueryResult::Exports(self.exports(query, now).await?),
            QueryKind::Routes => QueryResult::Routes(self.routes(query, now).await?),
            QueryKind::Series => QueryResult::Series(self.series(query, now).await?),
            QueryKind::Services => QueryResult::Services(self.latencies(query, now).await?),
        })
    }

    pub async fn exports(&self, query: &Query, now: Timestamp) -> Result<Page<QueueStatus>, StoreError> {
        query.filters(&["signal", "limit"])?;
        let queues = sqlx::query(
            "
            SELECT *, count(*) OVER () AS total, (
                SELECT min(received) FROM telemetry_delivery AS item JOIN telemetry_batch ON telemetry_batch.sequence = item.batch
                WHERE (item.destination, item.signal) = (queue.destination, queue.signal) AND item.outcome IS NULL
            ) AS oldest FROM telemetry_queue AS queue WHERE ?1 IS NULL OR signal = ?1 ORDER BY destination, signal LIMIT ?2
            ",
        );
        let rows = queues.bind(query.signal.map(Text)).bind(query.limit().get()).fetch_all(&self.database.reader().await?).await?;
        let total = rows.first().map_or(Ok(0), |row| row.try_get::<u64, _>("total"))?;
        let records = rows
            .iter()
            .map(|row| {
                let time = |name: &str| row.try_get::<Option<UnixNanos>, _>(name).map(|held| held.map(Timestamp::from));
                Ok(QueueStatus {
                    destination: row.try_get("destination")?,
                    signal: row.try_get::<Text<Signal>, _>("signal")?.0,
                    pending: row.try_get("pending")?,
                    bytes: row.try_get("bytes")?,
                    dropped: row.try_get("dropped")?,
                    refused: row.try_get("refused")?,
                    oldest: time("oldest")?,
                    attempted: time("attempted")?,
                    available: time("available")?,
                    failure: row.try_get("failure")?,
                })
            })
            .collect::<sqlx::Result<Vec<_>>>()?;
        Ok(Page { since: now, until: now, before: None, omitted: NonZero::new(total - records.len() as u64), records })
    }

    pub async fn batches(&self, query: &Query, now: Timestamp) -> Result<Page<StoredBatch>, StoreError> {
        let (limit, mut records) = (query.limit().get() as usize, Vec::new());
        let [since, until] = self.stored(query, now, &["signal", "metric", "trace", "severity", "contains", "before"], Some(limit + 1), |stored| records.push(stored)).await?;
        let has_earlier = records.len() > limit;
        records.truncate(limit);
        Ok(Page { since, until, before: records.last().filter(|_| has_earlier).map(|stored| stored.sequence), omitted: None, records })
    }

    async fn stored(&self, query: &Query, now: Timestamp, filters: &[&str], page: Option<usize>, mut each: impl FnMut(StoredBatch)) -> Result<[Timestamp; 2], StoreError> {
        let (query, stated, period) = query.applied(now, filters)?;
        let order = match page {
            Some(_) => "sequence DESC",
            None => "received DESC, sequence DESC",
        };
        let sql = format!(
            "WITH period AS MATERIALIZED (
                 SELECT sequence FROM telemetry_batch INDEXED BY telemetry_batch_period
                 WHERE last >= ?1 ->> 'since' AND first <= ?1 ->> 'until' AND received <= ?2 AND ifnull(signal = ?1 ->> 'signal', ?1 ->> 'signal' IS NULL)
                     AND ifnull(sequence < ?1 ->> 'before', TRUE)
                     AND (?1 ->> 'keys' IS NULL OR sequence IN (SELECT rowid >> 28 FROM telemetry_text WHERE telemetry_text MATCH ?1 ->> 'keys'))
                     AND (?1 ->> 'contains' IS NULL OR sequence IN (SELECT rowid >> 28 FROM telemetry_text WHERE telemetry_text MATCH ?1 ->> 'contains'))
             )
             SELECT sequence, received, signal, payload, (
                 SELECT json_group_array(position) FROM telemetry_source JOIN telemetry_resource AS resource ON resource.id = resource WHERE batch = sequence AND {MATCHED}
                     AND (?1 ->> 'route' IS NULL OR signal = 'traces' OR ?1 ->> 'route' IN (attributes ->> 'http.route', (attributes ->> 'server.address') || (attributes ->> 'http.route')))
             ) AS sources, iif(?1 ->> 'contains' IS NULL, '[]', (
                 SELECT json_group_array(rowid & (1 << 28) - 1) FROM telemetry_text
                 WHERE telemetry_text MATCH ?1 ->> 'contains' AND rowid BETWEEN sequence << 28 AND (sequence + 1 << 28) - 1
             )) AS positions
             FROM period CROSS JOIN telemetry_batch USING (sequence) WHERE sources <> '[]' ORDER BY {order}"
        );
        let mut snapshot = self.indexed_snapshot().await?;
        let rows = sqlx::query(AssertSqlSafe(sql)).bind(Json(stated)).bind(UnixNanos::from(now)).fetch(&mut *snapshot).err_into::<StoreError>();
        let held = rows.try_filter_map(|row| ready(query.filter_batch(&row))).take(page.unwrap_or(usize::MAX)).try_for_each(|stored| {
            each(stored);
            ready(Ok(()))
        });
        held.await.map(|()| period)
    }

    async fn page<Answer: for<'row> FromRow<'row, SqliteRow>>(&self, query: &Query, now: Timestamp, filters: &[&str], answer: &str) -> Result<Page<Answer>, StoreError> {
        let (_, stated, [since, until]) = query.applied(now, filters)?;
        let sql = format!(
            "WITH record AS NOT MATERIALIZED (
                 SELECT latest.*, attributes, namespace, service, environment, deployment, version
                 FROM telemetry_record AS latest JOIN telemetry_batch ON sequence = batch JOIN telemetry_resource ON telemetry_resource.id = resource
                 WHERE received <= ?2 AND {MATCHED} AND ifnull(trace = unhex(?1 ->> 'trace'), ?1 ->> 'trace' IS NULL)
                     AND (latest.span IS NULL OR NOT EXISTS (
                         SELECT 1 FROM telemetry_record AS other
                         JOIN telemetry_batch AS receipt ON receipt.sequence = other.batch
                         JOIN telemetry_resource AS origin ON origin.id = other.resource
                         WHERE (other.first, other.trace, other.span) = (latest.first, latest.trace, latest.span)
                             AND (origin.namespace, origin.environment) IS (telemetry_resource.namespace, telemetry_resource.environment)
                             AND receipt.received <= ?2 AND (receipt.received, other.id) > (telemetry_batch.received, latest.id)
                     ))
                     AND (?1 ->> 'route' IS NULL OR ?1 ->> 'route' IN (
                         coalesce(route, attributes ->> 'http.route'), coalesce(server, attributes ->> 'server.address') || coalesce(route, attributes ->> 'http.route')
                     ))
                     AND (?1 ->> 'contains' IS NULL OR latest.id IN (SELECT rowid FROM telemetry_text WHERE telemetry_text MATCH ?1 ->> 'contains'))
             ), {answer} LIMIT ?1 ->> 'limit'"
        );
        let rows = sqlx::query(AssertSqlSafe(sql)).bind(Json(stated)).bind(UnixNanos::from(now)).fetch_all(&mut *self.indexed_snapshot().await?).await?;
        let total = rows.first().map_or(Ok(0), |row| row.try_get::<u64, _>("total"))?;
        let records = rows.iter().map(Answer::from_row).collect::<Result<Vec<_>, _>>()?;
        Ok(Page { since, until, before: None, omitted: NonZero::new(total - records.len() as u64), records })
    }
}

impl Query {
    fn limit(&self) -> NonZero<u32> { self.limit.unwrap_or(const { NonZero::new(100).unwrap() }) }

    fn period(&self, now: Timestamp) -> Result<[Timestamp; 2], StoreError> {
        let until = self.until.unwrap_or(now);
        let since = self.since.unwrap_or_else(|| until.saturating_sub(SignedDuration::from_hours(1)).unwrap_or(Timestamp::MIN));
        (since <= until).then(|| [since, until].map(|at| UnixNanos::from(at).into())).ok_or_else(|| StoreError::Query(format!("start {since} is later than end {until}")))
    }

    fn filters(&self, supported: &[&str]) -> Result<Value, StoreError> {
        let stated = serde_json::to_value(self).map_err(encoding)?;
        let refused = stated.as_object().into_iter().flatten().find(|(name, value)| !value.is_null() && !supported.contains(&name.as_str()));
        refused.map_or(Ok(()), |(name, _)| Err(StoreError::Query(format!("this report has no filter `{name}`"))))?;
        Ok(stated)
    }

    fn applied(&self, now: Timestamp, filters: &[&str]) -> Result<(Self, Value, [Timestamp; 2]), StoreError> {
        let [since, until] = self.period(now)?;
        let trace = self.trace.as_deref().map(|text| {
            let trace = Uuid::try_parse(text).ok().and_then(|id| hex_identifier::<16>(id.as_bytes()));
            trace.ok_or_else(|| StoreError::Query(format!("expected a nonzero OpenTelemetry trace ID or release UUID, got `{text}`")))
        });
        let phrase = |text: &str| format!("\"{}\"", text.replace('"', "\"\""));
        let contains = self.contains.as_deref().map(|text| format!("body : {} *", phrase(text)));
        let query = Self { since: Some(since), until: Some(until), trace: trace.transpose()?, contains, limit: Some(self.limit()), ..self.clone() };
        let common = ["since", "until", "limit", "namespace", "environment", "service", "instance", "route", "host", "deployment"];
        let stated = query.filters(&[common.as_slice(), filters].concat())?;
        let stated = stated.as_object().into_iter().flatten().map(|(name, value)| (name.as_str(), value.clone()));
        let metric = query.metric.as_deref().map(|metric| families(metric).map(|name| phrase(&hex::encode(name))).collect::<Vec<_>>().join(" OR "));
        let keys = [query.trace.as_ref(), metric.as_ref()].into_iter().flatten().map(|keys| format!("keys : ({keys})")).collect::<Vec<_>>();
        let read = [
            ("keys", (!keys.is_empty()).then(|| keys.join(" AND ")).into()),
            ("severity", query.severity.map(|severity| severity as i32).into()),
            ("since", serde_json::to_value(UnixNanos::from(since)).map_err(encoding)?),
            ("until", serde_json::to_value(UnixNanos::from(until)).map_err(encoding)?),
        ];
        let stated = stated.chain(read).collect();
        Ok((query, stated, [since, until]))
    }

    fn filter_batch(&self, stored: &SqliteRow) -> Result<Option<StoredBatch>, StoreError> {
        let (mut batch, received) = (decode_stored_batch(stored)?, stored.try_get::<UnixNanos, _>("received")?.into());
        let (Json(sources), Json(spoken)) = (stored.try_get::<Json<BTreeSet<usize>>, _>("sources")?, stored.try_get::<Json<BTreeSet<usize>>, _>("positions")?);
        let rows = batch.rows(received);
        let selected = rows.iter().enumerate().filter(|(position, row)| {
            sources.contains(&row.source)
                && self.route.as_deref().is_none_or(|route| row.matches_route(route))
                && (self.contains.is_none() || spoken.contains(position))
                && self.until.is_none_or(|until| row.first <= until.into())
                && self.since.is_none_or(|since| row.last >= since.into())
                && self.trace.as_ref().is_none_or(|trace| row.traces.contains(trace))
                && self.severity.is_none_or(|least| row.severity.is_some_and(|severity| severity >= least as i32))
                && self.metric.as_ref().is_none_or(|metric| families(metric).any(|name| row.metric == Some(name)))
        });
        let (mut positions, mut traces) = (Vec::new(), BTreeSet::new());
        selected.for_each(|(position, row)| {
            positions.push(position);
            traces.extend(row.traces.iter().cloned());
        });
        let has_records = !positions.is_empty();
        let mut positions = positions.into_iter().peekable();
        let mut next = 0..;
        batch.retain(|| next.next().is_some_and(|position| positions.next_if_eq(&position).is_some()));
        Ok(has_records.then_some(StoredBatch { sequence: stored.try_get("sequence")?, received, batch, traces }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn expire_history(transaction: &mut Transaction<'_, Sqlite>, now: Timestamp) -> sqlx::Result<()> {
    let expired = sqlx::query(
        "
        DELETE FROM telemetry_batch WHERE sequence IN (
            SELECT sequence FROM retention CROSS JOIN telemetry_batch AS batch ON signal = subject AND retention_start < ? - age
        );
        ",
    );
    expired.bind(UnixNanos::from(now)).execute(&mut **transaction).await?;
    let oldest = "
        DELETE FROM telemetry_batch WHERE sequence IN (
            SELECT (SELECT sequence FROM telemetry_batch WHERE signal = usage.signal ORDER BY retention_start, sequence LIMIT 1)
            FROM telemetry_usage AS usage JOIN telemetry_limit USING (signal) WHERE usage.bytes > telemetry_limit.bytes
        );
    ";
    let overflow = "
        UPDATE telemetry_delivery SET outcome = 'dropped' WHERE sequence IN (
            SELECT (SELECT sequence FROM telemetry_delivery WHERE (destination, signal) = (queue.destination, queue.signal) AND outcome IS NULL ORDER BY sequence LIMIT 1)
            FROM telemetry_limit CROSS JOIN telemetry_queue AS queue USING (signal) WHERE queue.bytes > capacity
        );
    ";
    for trim in [oldest, overflow] {
        while sqlx::query(trim).execute(&mut **transaction).await?.rows_affected() > 0 {}
    }
    Ok(())
}

async fn expire_and_commit(mut transaction: Transaction<'_, Sqlite>, now: Timestamp) -> sqlx::Result<()> {
    expire_history(&mut transaction, now).await?;
    transaction.commit().await
}

async fn save_checkpoint(transaction: &mut Transaction<'_, Sqlite>, source: &str, position: &str) -> sqlx::Result<bool> {
    let stored = sqlx::query("INSERT INTO telemetry_checkpoint (source, position) VALUES (?, ?) ON CONFLICT (source) DO UPDATE SET position = excluded.position WHERE position <> excluded.position");
    Ok(stored.bind(source).bind(position).execute(&mut **transaction).await?.rows_affected() > 0)
}

async fn previous_unindexed_batch(database: impl SqliteExecutor<'_>) -> sqlx::Result<Option<SqliteRow>> {
    let earlier = "SELECT sequence, signal, received, payload FROM telemetry_batch WHERE sequence < ifnull((SELECT min(batch) FROM telemetry_source), 1 << 62) ORDER BY sequence DESC LIMIT 1";
    sqlx::query(earlier).fetch_optional(database).await
}

fn encoding(source: serde_json::Error) -> sqlx::Error { sqlx::Error::Encode(source.into()) }

fn decode_stored_batch(row: &SqliteRow) -> sqlx::Result<Batch> {
    let Text(signal) = row.try_get("signal")?;
    Batch::decode(signal, Protocol::HttpProtobuf, &content(row)?).map_err(sqlx::Error::Decode)
}

fn content(row: &SqliteRow) -> sqlx::Result<Vec<u8>> { Ok(read(ZlibDecoder::new(row.try_get::<&[u8], _>("payload")?))?) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::database::{Database, UnixNanos};
#[cfg(feature = "export")]
pub use self::delivery::{Export, ExportFailure, RefusedBatch};
pub use self::errors::{ErrorGroup, Exception};
pub use self::latency::{Latency, LatencyChange, RouteStatistics};
pub use self::series::{Sample, StoredSeries};
