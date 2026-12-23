mod sqlite;

use core::num::NonZero;
use core::ops::RangeInclusive;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::PathBuf;

use futures::TryStreamExt;
use jiff::{SignedDuration, Timestamp};
use opentelemetry::trace::TraceId;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_semantic_conventions::attribute::{DEPLOYMENT_ENVIRONMENT_NAME, DEPLOYMENT_ID, HOST_NAME, SERVICE_NAME, SERVICE_NAMESPACE};
use serde::{Deserialize, Serialize};

pub use self::sqlite::TelemetryStore;
use crate::exceptions::{ErrorEvent, ErrorEvents};
use crate::logs::record_time;
use crate::resources::attribute;
use crate::signals::{Batch, Signal, metrics_data, timestamp};

// --- [TYPES] ---------------------------------------------------------------------------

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
    pub(crate) signals: Vec<Signal>,
    pub(crate) resource: BTreeMap<String, Value>,
    pub(crate) trace: Option<TraceId>,
    pub(crate) before: Option<i64>,
    pub(crate) limit: NonZero<u32>,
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
    #[error("decode the stored timestamp")]
    Time(#[from] jiff::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

impl TelemetryStore {
    pub async fn batches(&self, query: &Query, signals: &[Signal], now: Timestamp) -> Result<Page, StoreError> {
        let mut selection = query.selection(signals, now)?;
        let size = selection.limit.get() as usize;
        selection.limit = selection.limit.saturating_add(1);
        let mut page = selection.page(self.read(now, &selection).await?);
        page.before = (page.records.len() > size)
            .then(|| {
                page.records.truncate(size);
                page.records.last().map(|record| record.sequence)
            })
            .flatten();
        Ok(page)
    }

    pub async fn errors(&self, query: &Query, now: Timestamp) -> Result<Page<ErrorEvent>, StoreError> {
        let selection = query.window(QueryKind::Errors, now)?;
        let mut events = ErrorEvents::new(selection.range.clone(), selection.limit.get() as usize);
        self.selected(now, &selection)
            .try_for_each(|record| {
                events.record(record.received, &record.batch);
                core::future::ready(Ok(()))
            })
            .await?;
        let (records, omitted) = events.finish();
        Ok(Page { omitted, ..selection.page(records) })
    }
}

impl Query {
    pub(crate) fn window(&self, kind: QueryKind, now: Timestamp) -> Result<Selection, StoreError> {
        match self.before {
            Some(cursor) => Err(StoreError::Cursor(cursor)),
            None => self.selection(kind.signals(), now),
        }
    }

    fn selection(&self, signals: &[Signal], now: Timestamp) -> Result<Selection, StoreError> {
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
            (SERVICE_NAMESPACE, self.namespace.as_ref()),
            (DEPLOYMENT_ENVIRONMENT_NAME, self.environment.as_ref()),
            (SERVICE_NAME, self.service.as_ref()),
            (HOST_NAME, self.host.as_ref()),
            (DEPLOYMENT_ID, self.deployment.as_ref()),
        ]
        .into_iter()
        .filter_map(|(key, value)| Some((key.to_owned(), Value::StringValue(value?.clone()))))
        .collect();
        Ok(Selection { range: since..=until, signals: signals.to_vec(), resource, trace, before: self.before, limit: self.limit.unwrap_or(const { NonZero::new(100).unwrap() }) })
    }
}

impl Selection {
    pub(crate) const fn page<T>(&self, records: Vec<T>) -> Page<T> { Page { since: *self.range.start(), until: *self.range.end(), before: None, omitted: 0, records } }
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool { *value == T::default() }

// --- [SELECTION]

impl Batch {
    pub(crate) fn time_range(&self, received: Timestamp) -> Option<[Timestamp; 2]> {
        let widen = |[first, last]: [Timestamp; 2], [start, end]: [Timestamp; 2]| [first.min(start), last.max(end)];
        self.metric_data()
            .filter_map(|data| metrics_data!(data, series => series.data_points.iter().map(|point| point_time_range(point.time_unix_nano, point.time_unix_nano, received)).reduce(widen)))
            .chain(self.logs().map(|(_, log)| [record_time(log, received); 2]))
            .chain(self.spans().map(|(_, span)| point_time_range(span.start_time_unix_nano, span.end_time_unix_nano, received)))
            .reduce(widen)
    }

    pub(crate) fn retain_selected(&mut self, selection: &Selection, received: Timestamp) -> bool {
        let within = |[start, end]: [Timestamp; 2]| start <= *selection.range.end() && end >= *selection.range.start();
        let dated = |nanos| within(point_time_range(nanos, nanos, received));
        let traced = |trace: &[u8]| selection.trace.is_none_or(|id| trace == id.to_bytes());
        let described = |resource: Option<&Resource>| selection.resource.iter().all(|(name, value)| resource.and_then(|resource| attribute(&resource.attributes, name)) == Some(value));
        match self {
            Self::Metrics(request) => retain_matching(&mut request.resource_metrics, |group| {
                described(group.resource.as_ref())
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
                described(group.resource.as_ref())
                    && retain_matching(&mut group.scope_logs, |scope| retain_matching(&mut scope.log_records, |log| within([record_time(log, received); 2]) && traced(&log.trace_id)))
            }),
            Self::Traces(request) => retain_matching(&mut request.resource_spans, |group| {
                described(group.resource.as_ref())
                    && retain_matching(&mut group.scope_spans, |scope| {
                        retain_matching(&mut scope.spans, |span| within(point_time_range(span.start_time_unix_nano, span.end_time_unix_nano, received)) && traced(&span.trace_id))
                    })
            }),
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
