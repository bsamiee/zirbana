use core::{fmt, iter, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use futures::{Stream, stream};
use itertools::Itertools;
use jiff::fmt::friendly::{Direction, SpanPrinter};
use jiff::{SignedDuration, Timestamp};
use opentelemetry_proto::tonic::logs::v1::SeverityNumber;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::{FromRow, Row, Transaction};
use sqlx_sqlite::{Sqlite, SqliteExecutor, SqliteRow};
use tokio::time::timeout;
use uuid::Uuid;

use super::database::UnixNanos;
use super::{StoreError, TelemetryStore, encoding};
use crate::ServiceIdentity;

// --- [MODULES] -------------------------------------------------------------------------

mod batches;
pub(super) mod errors;
pub(super) mod latency;
mod series;
mod traces;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, strum::Display, strum::EnumString, strum::IntoStaticStr, strum::VariantArray)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum QueryKind {
    #[default]
    Batches,
    Errors,
    Exports,
    Routes,
    Series,
    Services,
    Traces,
}

pub trait Request: Serialize + DeserializeOwned + Send + Sync {
    type Response: Serialize + DeserializeOwned + Send;

    const KIND: QueryKind;

    #[doc(hidden)]
    fn answer(&self, store: &TelemetryStore, now: Timestamp) -> impl Future<Output = Result<Self::Response, StoreError>> + Send;
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query<F> {
    #[serde(flatten)]
    pub origin: ServiceIdentity,
    pub route: Option<String>,
    pub since: Option<Timestamp>,
    pub until: Option<Timestamp>,
    pub after: Option<i64>,
    pub limit: Option<NonZero<u32>>,
    #[serde(flatten)]
    pub filter: F,
}

impl<F> From<F> for Query<F> {
    fn from(filter: F) -> Self { Self { origin: ServiceIdentity::default(), route: None, since: None, until: None, after: None, limit: None, filter } }
}

impl<F> Query<F> {
    fn limit(&self) -> NonZero<u32> { self.limit.unwrap_or(const { NonZero::new(100).unwrap() }) }

    fn period(&self, now: Timestamp, trace: Option<Uuid>) -> Result<[Timestamp; 2], StoreError> {
        let recent = || self.until.unwrap_or(now).min(now).saturating_sub(SignedDuration::from_hours(1)).unwrap_or(Timestamp::MIN);
        let [first, last] = match (trace, self.after) {
            (None, None) => [recent(), now],
            (Some(_), _) | (None, Some(_)) => [Timestamp::UNIX_EPOCH, Timestamp::MAX],
        };
        let (since, until) = (self.since.unwrap_or(first), self.until.unwrap_or(last));
        (since <= until).then_some([since, until]).ok_or_else(|| StoreError::Query(format!("start {since} is later than end {until}")))
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", schemars(rename = "Page_of_{T}"))]
pub struct Page<T> {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub since: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub until: Timestamp,
    pub after: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub omitted: Option<Omitted>,
    pub records: Vec<T>,
}

impl<T: fmt::Display> fmt::Display for Page<T> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Records from {} to {}: {}", self.since, self.until, self.records.len())?;
        self.records.iter().try_for_each(|record| writeln!(out, "  {record}"))?;
        match self.omitted {
            Some(Omitted::Records(count)) => writeln!(out, "Records left out: {count}"),
            Some(Omitted::Before(sequence)) => writeln!(out, "Earlier records lie before sequence {sequence}"),
            None => Ok(()),
        }
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "lowercase")]
pub enum Omitted {
    Records(NonZero<u64>),
    Before(i64),
}

struct Scope<'query> {
    snapshot: Transaction<'static, Sqlite>,
    selection: Selection<'query>,
    now: Timestamp,
    latest: i64,
}

#[derive(Serialize)]
struct Selection<'query> {
    since: UnixNanos,
    until: UnixNanos,
    after: i64,
    limit: NonZero<u32>,
    route: Option<&'query str>,
    deployment: Option<&'query str>,
    resources: Vec<i64>,
}

impl Selection<'_> {
    fn parameters(&self, filter: &impl Serialize) -> Result<String, StoreError> {
        #[derive(Serialize)]
        struct Parameters<'request, F> {
            #[serde(flatten)]
            selection: &'request Selection<'request>,
            #[serde(flatten)]
            filter: &'request F,
        }

        Ok(serde_json::to_string(&Parameters { selection: self, filter }).map_err(encoding)?)
    }
}

impl Scope<'_> {
    fn page<R>(&self, records: Vec<R>, total: u64) -> Page<R> {
        let [since, until] = [self.selection.since, self.selection.until].map(Timestamp::from);
        let omitted = NonZero::new(total.saturating_sub(records.len() as u64)).map(Omitted::Records);
        Page { since, until: until.min(self.now.max(since)), after: self.latest, omitted, records }
    }

    fn page_of_rows<R: for<'row> FromRow<'row, SqliteRow>>(&self, rows: &[SqliteRow]) -> Result<Page<R>, StoreError> {
        let total = rows.first().map_or(Ok(0), |row| row.try_get("total"))?;
        Ok(self.page(rows.iter().map(R::from_row).collect::<Result<_, _>>()?, total))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn read<Q: Request>(&self, request: &Q, now: Timestamp) -> Result<Q::Response, StoreError> { request.answer(self, now).await }

    pub fn follow<F, R: Send>(&self, query: Query<F>) -> impl Stream<Item = Result<Page<R>, StoreError>> + Send + use<F, R>
    where Query<F>: Request<Response = Page<R>> {
        stream::try_unfold((self.clone(), query), async |(store, mut next)| {
            loop {
                if let Some(position) = next.after {
                    store.arrival_after(position).await?;
                }
                let page = store.read(&next, Timestamp::now()).await?;
                let is_first = next.after.replace(page.after).is_none();
                if is_first || !page.records.is_empty() {
                    break Ok::<_, StoreError>(Some((page, (store, next))));
                }
            }
        })
    }

    async fn arrival_after(&self, position: i64) -> Result<(), StoreError> {
        let mut arrivals = self.arrivals.subscribe();
        while latest_sequence(&self.database.reader().await?).await? <= position {
            drop(timeout(Duration::from_secs(1), arrivals.wait_for(|sequence| *sequence > position)).await);
        }
        Ok(())
    }

    async fn scope<'query, F>(&self, query: &'query Query<F>, now: Timestamp, trace: Option<Uuid>, baseline: Option<&str>) -> Result<Scope<'query>, StoreError> {
        let deployment = query.origin.deployment.as_deref();
        (baseline.is_none() || deployment.is_some()).ok_or_else(|| StoreError::Query("a comparison names both deployments".to_owned()))?;
        let [since, until] = query.period(now, trace)?.map(UnixNanos::from);
        let compared = baseline.map(|baseline| ServiceIdentity { deployment: Some(baseline.to_owned()), ..query.origin.clone() });
        let origins = iter::once(&query.origin).chain(&compared).map(|origin| origin.pairs().collect()).collect::<Vec<BTreeMap<_, _>>>();
        let mut snapshot = self.indexed_snapshot().await?;
        let matching = sqlx::query_scalar(
            "
            SELECT id FROM telemetry_resource WHERE EXISTS (
                SELECT 1 FROM json_each(?) AS origin WHERE NOT EXISTS (SELECT 1 FROM json_each(origin.value) AS stated WHERE attributes ->> stated.key IS NOT stated.value)
            )
            ",
        );
        let resources = matching.bind(Json(origins)).fetch_all(&mut *snapshot).await?;
        let latest = latest_sequence(&mut *snapshot).await?;
        let after = query.after.unwrap_or_default();
        let selection = Selection { since, until, after, limit: query.limit(), route: query.route.as_deref(), deployment, resources };
        Ok(Scope { snapshot, selection, now, latest: latest.max(after) })
    }
}

async fn latest_sequence(database: impl SqliteExecutor<'_>) -> sqlx::Result<i64> {
    let sequence = sqlx::query_scalar::<_, Option<i64>>("SELECT max(seq) FROM sqlite_sequence WHERE name = 'telemetry_batch'");
    Ok(sequence.fetch_one(database).await?.unwrap_or_default())
}

pub(super) fn joined(separator: &str, parts: impl IntoIterator<Item = String>) -> String { parts.into_iter().filter(|part| !part.is_empty()).join(separator) }

pub(super) fn named(name: &str, value: Option<impl fmt::Display>) -> String { value.map_or_default(|value| format!("{name} {value}")) }

fn quoted(text: Option<&str>) -> String { text.map_or_default(|text| serde_json::Value::from(text).to_string()) }

fn labelled(labels: &BTreeMap<String, serde_json::Value>) -> String { labels.iter().map(|(key, value)| format!("{key}={value}")).join(" ") }

fn measured(value: Option<f64>, unit: &str) -> String {
    match (value, unit) {
        (None, _) => "no value".to_owned(),
        (Some(value), "" | "1") => value.to_string(),
        (Some(value), unit) => format!("{value} {}", unit.replace(['{', '}'], "")),
    }
}

fn severity_name(number: i32) -> Option<&'static str> {
    let severity = SeverityNumber::try_from(number).ok().filter(|severity| *severity != SeverityNumber::Unspecified)?;
    severity.as_str_name().strip_prefix("SEVERITY_NUMBER_")
}

fn elapsed(nanos: i128, direction: Direction) -> String {
    let unit = 10_i128.pow(nanos.unsigned_abs().checked_ilog10().unwrap_or_default().saturating_sub(2));
    SpanPrinter::new().direction(direction).duration_to_string(&SignedDuration::from_nanos_i128((nanos + nanos.signum() * unit / 2) / unit * unit))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::batches::{BatchFilter, StoredBatch};
pub use self::errors::{ErrorFilter, ErrorGroup, Exception};
pub use self::latency::{Latency, LatencyChange, RouteFilter, RouteStatistics, ServiceFilter};
pub use self::series::{Sample, SeriesFilter, StoredSeries};
pub use self::traces::{Trace, TraceEvent, TraceFilter, TraceSpan};
