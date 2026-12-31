use core::{fmt, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use futures::{Stream, stream};
use itertools::Itertools;
use jiff::fmt::friendly::{Direction, SpanPrinter};
use jiff::{SignedDuration, Timestamp};
use opentelemetry_proto::tonic::logs::v1::SeverityNumber;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, PickFirst, serde_as};
use sqlx::types::Json;
use sqlx::{FromRow, Row, Transaction};
use sqlx_sqlite::{Sqlite, SqliteExecutor, SqliteRow};
use tokio::time::timeout;

use super::database::UnixNanos;
use super::{StoreError, TelemetryStore};
use crate::{ServiceIdentity, protocol::encoding::read_json};

// --- [MODULES] -------------------------------------------------------------------------

mod batches;
pub(super) mod errors;
mod queues;
mod releases;
pub(super) mod requests;
mod series;
mod traces;

// --- [TYPES] ---------------------------------------------------------------------------

pub impl(crate) trait Filter: Clone + Serialize + Send + Sync + 'static {
    type Record: Serialize + Send + 'static;

    fn kind(&self) -> QueryKind;

    #[doc(hidden)]
    fn decode(&self, page: &[u8]) -> Result<Page<Self::Record>, serde_path_to_error::Error<serde_json::Error>>;

    #[doc(hidden)]
    fn read(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> impl Future<Output = Result<Page<Self::Record>, StoreError>> + Send;
}

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query<F> {
    #[serde(flatten)]
    pub origin: ServiceIdentity,
    pub route: Option<String>,
    pub since: Option<Timestamp>,
    pub until: Option<Timestamp>,
    #[serde_as(as = "Option<PickFirst<(_, DisplayFromStr)>>")]
    pub after: Option<i64>,
    #[serde_as(as = "Option<PickFirst<(_, DisplayFromStr)>>")]
    pub limit: Option<NonZero<u32>>,
    #[serde(flatten)]
    pub filter: F,
}

impl<F> From<F> for Query<F> {
    fn from(filter: F) -> Self { Self { origin: ServiceIdentity::default(), route: None, since: None, until: None, after: None, limit: None, filter } }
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

impl<T> Page<T> {
    fn map<U>(self, convert: impl FnMut(T) -> U) -> Page<U> { Page { records: self.records.into_iter().map(convert).collect(), ..self } }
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

// --- [KINDS]

macro_rules! queries {
    ($($(#[$first:ident])? $kind:ident: $filter:ident => $record:ident),+ $(,)?) => {
        #[derive(Debug, Clone, Serialize, strum::EnumDiscriminants)]
        #[serde(untagged)]
        #[strum_discriminants(name(QueryKind), derive(Default, Deserialize, Serialize, strum::Display, strum::EnumString, strum::IntoStaticStr, strum::VariantArray))]
        #[strum_discriminants(cfg_attr(feature = "schema", derive(schemars::JsonSchema)), serde(rename_all = "lowercase"), strum(serialize_all = "lowercase"))]
        pub enum AnyFilter {
            $($(#[strum_discriminants($first)])? $kind($filter),)+
        }

        impl QueryKind {
            pub fn query(self, fields: serde_json::Value) -> Result<Query<AnyFilter>, StoreError> {
                let read = match self {
                    $(Self::$kind => serde_path_to_error::deserialize::<_, Query<$filter>>(fields).map(|query| Query { filter: AnyFilter::$kind(query.filter), ..query }),)+
                };
                read.map_err(|error| StoreError::Query(format!("{self}: {error}")))
            }
        }

        #[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "TelemetryRecord"))]
        #[derive(Debug, Serialize)]
        #[serde(untagged)]
        pub enum AnyRecord {
            $($kind($record),)+
        }

        impl fmt::Display for AnyRecord {
            fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self {
                    $(Self::$kind(record) => record.fmt(out),)+
                }
            }
        }

        impl Filter for AnyFilter {
            type Record = AnyRecord;

            fn kind(&self) -> QueryKind { self.into() }

            fn decode(&self, page: &[u8]) -> Result<Page<AnyRecord>, serde_path_to_error::Error<serde_json::Error>> {
                match self {
                    $(Self::$kind(filter) => Ok(filter.decode(page)?.map(AnyRecord::$kind)),)+
                }
            }

            async fn read(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<AnyRecord>, StoreError> {
                match &query.filter {
                    $(Self::$kind(filter) => Ok(store.read(&Query { filter: filter.clone(), ..query.clone() }, now).await?.map(AnyRecord::$kind)),)+
                }
            }
        }

        $(impl Filter for $filter {
            type Record = $record;

            fn kind(&self) -> QueryKind { QueryKind::$kind }

            fn decode(&self, page: &[u8]) -> Result<Page<$record>, serde_path_to_error::Error<serde_json::Error>> { read_json(page) }

            async fn read(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<$record>, StoreError> { Self::page(query, store, now).await }
        })+
    };
}

queries! {
    #[default]
    Batches: BatchFilter => StoredBatch,
    Copies: CopyFilter => CopyUsage,
    Errors: ErrorFilter => ErrorGroup,
    Exports: QueueFilter => QueueStatus,
    Releases: ReleaseFilter => ReleaseStatistics,
    Routes: RouteFilter => RouteStatistics,
    Series: SeriesFilter => StoredSeries,
    Services: ServiceFilter => RouteStatistics,
    Traces: TraceFilter => Trace,
}

// --- [SELECTIONS]

#[derive(Serialize)]
struct Selection<'query, F> {
    since: UnixNanos,
    until: UnixNanos,
    after: i64,
    limit: NonZero<u32>,
    route: Option<&'query str>,
    deployment: Option<&'query str>,
    resources: Vec<i64>,
    #[serde(flatten)]
    filter: &'query F,
    #[serde(skip)]
    latest: i64,
    #[serde(skip)]
    now: Timestamp,
}

impl<F> Selection<'_, F> {
    fn page<R>(&self, mut records: Vec<R>, total: u64) -> Page<R> {
        let [since, until] = [self.since, self.until].map(Timestamp::from);
        let total = total.max(records.len() as u64);
        records.truncate(self.limit.get() as usize);
        let omitted = NonZero::new(total - records.len() as u64).map(Omitted::Records);
        Page { since, until: until.min(self.now.max(since)), after: self.latest, omitted, records }
    }

    fn page_of_rows<R: for<'row> FromRow<'row, SqliteRow>>(&self, rows: &[SqliteRow]) -> Result<Page<R>, StoreError> {
        let total = rows.first().map_or(Ok(0), |row| row.try_get("total"))?;
        Ok(self.page(rows.iter().map(R::from_row).collect::<Result<_, _>>()?, total))
    }
}

// --- [LINES]

struct Line<'line, 'out>(&'line mut fmt::Formatter<'out>, Result<&'static str, fmt::Error>);

impl<'line, 'out> Line<'line, 'out> {
    const fn new(out: &'line mut fmt::Formatter<'out>) -> Self { Self(out, Ok("")) }

    fn with(self, parts: impl IntoIterator<Item: fmt::Display>) -> Self {
        let Self(out, written) = self;
        let mut parts = parts.into_iter().map(|part| part.to_string()).filter(|part| !part.is_empty());
        let written = written.and_then(|separator| parts.try_fold(separator, |separator, part| write!(out, "{separator}{part}").map(|()| " · ")));
        Self(out, written)
    }

    fn field(self, name: &str, value: Option<impl fmt::Display>) -> Self { self.with(value.map(|value| format!("{name} {value}"))) }

    fn end(self) -> fmt::Result { self.1.map(drop) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceIdentity {
    fn program(self) -> Self { Self { session: None, container: None, instance: None, host: None, version: None, ..self } }
}

impl TelemetryStore {
    pub async fn read<F: Filter>(&self, query: &Query<F>, now: Timestamp) -> Result<Page<F::Record>, StoreError> { F::read(query, self, now).await }

    pub fn follow<F: Filter>(&self, query: Query<F>) -> impl Stream<Item = Result<Page<F::Record>, StoreError>> + Send + use<F> {
        stream::unfold((self.clone(), query), async |(store, mut next)| {
            let page = async {
                loop {
                    if let Some(position) = next.after {
                        store.arrival_after(position).await?;
                    }
                    let page = store.read(&next, Timestamp::now()).await?;
                    let is_first = next.after.replace(page.after).is_none();
                    if is_first || !page.records.is_empty() {
                        break Ok::<_, StoreError>(page);
                    }
                }
            };
            Some((page.await, (store, next)))
        })
    }

    async fn arrival_after(&self, position: i64) -> Result<(), StoreError> {
        let mut arrivals = self.arrivals.subscribe();
        while latest_sequence(&self.database.reader().await?).await? <= position {
            drop(timeout(Duration::from_secs(1), arrivals.wait_for(|sequence| *sequence > position)).await);
        }
        Ok(())
    }

    async fn select<'query, F: Filter>(&self, query: &'query Query<F>, now: Timestamp, after: Option<i64>) -> Result<(Transaction<'static, Sqlite>, Selection<'query, F>), StoreError> {
        let mut snapshot = self.snapshot().await?;
        let matching = sqlx::query_as::<_, (Json<Vec<i64>>, bool, bool)>(include_str!("queries/resources.sql"));
        let (Json(resources), is_traced, is_comparable) = matching.bind(Json(query)).fetch_one(&mut *snapshot).await?;
        is_comparable.ok_or_else(|| StoreError::Query("a comparison names both deployments".to_owned()))?;
        let recent = query.until.unwrap_or(now).min(now).saturating_sub(SignedDuration::from_hours(1)).unwrap_or(Timestamp::MIN);
        let [first, last] = if is_traced || after.is_some() { [Timestamp::UNIX_EPOCH, Timestamp::MAX] } else { [recent, now] };
        let (since, until) = (query.since.unwrap_or(first), query.until.unwrap_or(last));
        (since <= until).ok_or_else(|| StoreError::Query(format!("start {since} is later than end {until}")))?;
        let [since, until] = [since, until].map(UnixNanos::from);
        let latest = latest_sequence(&mut *snapshot).await?.max(query.after.unwrap_or_default());
        let (filter, route, deployment) = (&query.filter, query.route.as_deref(), query.origin.deployment.as_deref());
        Ok((snapshot, Selection { since, until, after: after.unwrap_or_default(), limit: query.limit.unwrap_or(NonZero::<u32>::MAX), route, deployment, resources, filter, latest, now }))
    }
}

async fn latest_sequence(database: impl SqliteExecutor<'_>) -> sqlx::Result<i64> {
    let sequence = sqlx::query_scalar::<_, Option<i64>>("SELECT max(seq) FROM sqlite_sequence WHERE name = 'telemetry_batch'");
    Ok(sequence.fetch_one(database).await?.unwrap_or_default())
}

fn label_list(labels: &BTreeMap<String, serde_json::Value>) -> String { labels.iter().map(|(key, value)| format!("{key}={value}")).join(" ") }

fn quantity(value: Option<f64>, unit: &str) -> String {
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

fn elapsed(duration: SignedDuration, direction: Direction) -> String {
    let nanos = duration.as_nanos();
    let unit = 10_i128.pow(nanos.unsigned_abs().checked_ilog10().unwrap_or_default().saturating_sub(2));
    SpanPrinter::new().direction(direction).duration_to_string(&SignedDuration::from_nanos_i128((nanos + nanos.signum() * unit / 2) / unit * unit))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::batches::{BatchFilter, StoredBatch};
pub use self::errors::{ErrorFilter, ErrorGroup, Exception};
pub use self::queues::{QueueFilter, QueueStatus};
pub use self::releases::{ReleaseFilter, ReleaseStatistics, RequestPeriod, RequestSource};
pub use self::requests::{Latency, RouteFilter, RouteStatistics, ServiceFilter};
pub use self::series::{CopyFilter, CopyUsage, Sample, SeriesFilter, StoredSeries};
pub use self::traces::{Trace, TraceEvent, TraceFilter, TraceSpan};
