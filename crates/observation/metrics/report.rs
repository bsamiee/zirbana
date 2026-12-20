use core::num::NonZero;
use std::collections::HashSet;

use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry::trace::{SpanId, TraceId};
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use opentelemetry_proto::tonic::trace::v1::status::StatusCode;
use opentelemetry_semantic_conventions::attribute::{
    DEPLOYMENT_ENVIRONMENT_NAME, DEPLOYMENT_ID, HOST_NAME, HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, HTTP_ROUTE, SERVICE_NAME, SERVICE_NAMESPACE, SERVICE_VERSION,
};
use serde::{Deserialize, Serialize};

use crate::error::HistoryError;
use crate::history::{History, Query, Recorded};
use crate::exceptions::{ExceptionGroup, exceptions};
use crate::otlp::{Batch, Signal};
use crate::records::{string_attribute, timestamp};

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Filter {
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

#[derive(Debug, Serialize)]
pub struct Page<T = Recorded> {
    pub since: Timestamp,
    pub until: Timestamp,
    pub before: Option<i64>,
    pub records: Vec<T>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, strum::Display, strum::EnumString)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum View {
    #[default]
    All,
    Logs,
    Metrics,
    Traces,
    Incidents,
    Services,
}

impl View {
    #[must_use]
    pub const fn signals(self) -> &'static [Signal] {
        match self {
            Self::All => &[],
            Self::Logs => &[Signal::Logs],
            Self::Metrics => &[Signal::Metrics],
            Self::Traces | Self::Services => &[Signal::Traces],
            Self::Incidents => &[Signal::Logs, Signal::Traces],
        }
    }
}

impl Filter {
    pub async fn read(&self, history: &History, signals: &[Signal], now: Timestamp) -> Result<Page, HistoryError> {
        let mut query = self.query(signals, now)?;
        let size = query.limit.get() as usize;
        query.limit = query.limit.saturating_add(1);
        let mut records = history.read(now, &query).await?;
        let before = (records.len() > size)
            .then(|| {
                records.truncate(size);
                records.last().map(|record| record.sequence)
            })
            .flatten();
        Ok(Page { since: *query.range.start(), until: *query.range.end(), before, records })
    }

    fn query(&self, signals: &[Signal], now: Timestamp) -> Result<Query, HistoryError> {
        let until = self.until.unwrap_or(now);
        let since = self.since.unwrap_or_else(|| until.saturating_sub(jiff::SignedDuration::from_hours(1)).unwrap_or(Timestamp::MIN));
        (since <= until).then_some(()).ok_or(HistoryError::Times { since, until })?;
        let trace = self
            .trace
            .as_deref()
            .map(|text| {
                TraceId::from_hex(text).ok().filter(|id| text.len() == id.to_bytes().len() * 2 && !text.starts_with('+') && *id != TraceId::INVALID).ok_or_else(|| HistoryError::Trace(text.to_owned()))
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
        .filter_map(|(key, value)| value.map(|value| (key.to_owned(), Value::StringValue(value.clone()))))
        .collect();
        Ok(Query { range: since..=until, signals: signals.to_vec(), resource, trace, before: self.before, limit: self.limit.unwrap_or(const { NonZero::<u32>::new(100).unwrap() }) })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct Route<'a> {
    pub namespace: Option<&'a str>,
    pub service: Option<&'a str>,
    pub environment: Option<&'a str>,
    pub route: Option<&'a str>,
    pub method: Option<&'a str>,
}

#[derive(Debug, Serialize)]
pub struct ServiceLevel<'a> {
    #[serde(flatten)]
    pub route: Route<'a>,
    pub deployment: Option<&'a str>,
    pub version: Option<&'a str>,
    pub requests: usize,
    pub failed: usize,
    pub p50_ns: u64,
    pub p95_ns: u64,
    pub p99_ns: u64,
}

#[derive(Debug, Serialize)]
pub struct Comparison<'a> {
    pub current: Page<ServiceLevel<'a>>,
    pub baseline: Page<ServiceLevel<'a>>,
    pub changes: Vec<Change<'a>>,
}

#[derive(Debug, Serialize)]
pub struct Change<'a> {
    pub route: Route<'a>,
    pub current_series: usize,
    pub baseline_series: usize,
    pub p95_delta_ns: Option<i128>,
}

impl<'a> Page<ServiceLevel<'a>> {
    #[must_use]
    pub fn compare(self, baseline: Self) -> Comparison<'a> {
        let mut current_routes = self.records.iter().map(|row| (row.route, row.p95_ns)).into_group_map();
        let mut baseline_routes = baseline.records.iter().map(|row| (row.route, row.p95_ns)).into_group_map();
        let routes = current_routes.keys().chain(baseline_routes.keys()).copied().unique().sorted_unstable().collect::<Vec<_>>();
        let changes = routes
            .into_iter()
            .map(|route| {
                let current = current_routes.remove(&route).unwrap_or_default();
                let baseline = baseline_routes.remove(&route).unwrap_or_default();
                let p95_delta_ns = match (current.as_slice(), baseline.as_slice()) {
                    ([current], [baseline]) => Some(i128::from(*current) - i128::from(*baseline)),
                    _ => None,
                };
                Change { route, current_series: current.len(), baseline_series: baseline.len(), p95_delta_ns }
            })
            .collect();
        Comparison { current: self, baseline, changes }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "evidence", rename_all = "snake_case")]
pub enum Incident<'a> {
    Exception(ExceptionGroup<'a>),
    FailedSpan { at: Timestamp, resource: &'a [KeyValue], span: &'a Span },
    ErrorLog { at: Timestamp, resource: &'a [KeyValue], log: &'a LogRecord },
}

impl Page {
    pub fn services(&self) -> Page<ServiceLevel<'_>> {
        let groups = self.spans()
            .filter_map(|(_, attributes, span)| {
                let method = string_attribute(&span.attributes, HTTP_REQUEST_METHOD);
                (span.kind() == SpanKind::Server && (method.is_some() || Batch::attribute(&span.attributes, HTTP_RESPONSE_STATUS_CODE).is_some())).then_some(())?;
                let duration = span.end_time_unix_nano.checked_sub(span.start_time_unix_nano)?;
                let route = Route {
                    namespace: string_attribute(attributes, SERVICE_NAMESPACE),
                    service: string_attribute(attributes, SERVICE_NAME),
                    environment: string_attribute(attributes, DEPLOYMENT_ENVIRONMENT_NAME),
                    route: string_attribute(&span.attributes, HTTP_ROUTE),
                    method,
                };
                Some(((route, string_attribute(attributes, DEPLOYMENT_ID), string_attribute(attributes, SERVICE_VERSION)), (duration, failed(span))))
            })
            .into_group_map().into_iter().sorted_unstable_by_key(|(key, _)| *key);
        self.project(groups.map(|((route, deployment, version), mut samples)| {
            samples.sort_unstable_by_key(|sample| sample.0);
            let requests = samples.len();
            let percentile = |percent: usize| samples[requests.saturating_mul(percent).div_ceil(100) - 1].0;
            ServiceLevel { route, deployment, version, requests, failed: samples.iter().filter(|sample| sample.1).count(), p50_ns: percentile(50), p95_ns: percentile(95), p99_ns: percentile(99) }
        }))
    }

    pub fn incidents(&self) -> Page<Incident<'_>> {
        let range = self.since..=self.until;
        let exceptions = exceptions(self.records.iter().map(|record| (record.received, &record.batch)), range).into_iter().map(|group| (group.last, Incident::Exception(group)));
        let spans = self.spans().filter(|(_, _, span)| failed(span)).map(|(at, resource, span)| (at, Incident::FailedSpan { at, resource, span }));
        let logs = self.records.iter().flat_map(|record| {
            record.batch.logs().filter(|(_, log)| log.severity_number >= i32::from(SeverityNumber::Error)).map(move |(resource, log)| {
                let at = Batch::log_time(log, record.received);
                (at, Incident::ErrorLog { at, resource, log })
            })
        });
        self.project(exceptions.chain(spans).chain(logs).sorted_by(|left, right| right.0.cmp(&left.0)).map(|(_, incident)| incident))
    }

    fn project<T>(&self, records: impl IntoIterator<Item = T>) -> Page<T> { Page { since: self.since, until: self.until, before: self.before, records: records.into_iter().collect() } }

    fn spans(&self) -> impl Iterator<Item = (Timestamp, &[KeyValue], &Span)> {
        let mut seen = HashSet::new();
        self.records.iter().flat_map(|record| record.batch.spans()).filter_map(move |(resource, span)| {
            let at = timestamp(span.end_time_unix_nano).filter(|at| (self.since..=self.until).contains(at))?;
            let trace = span.trace_id.as_slice().try_into().ok().map(TraceId::from_bytes).filter(|trace| *trace != TraceId::INVALID);
            let subspan = span.span_id.as_slice().try_into().ok().map(SpanId::from_bytes).filter(|span| *span != SpanId::INVALID);
            trace.zip(subspan).is_none_or(|identity| seen.insert(identity)).then_some((at, resource, span))
        })
    }
}

fn failed(span: &Span) -> bool {
    span.status.as_ref().is_some_and(|status| status.code() == StatusCode::Error) || matches!(Batch::attribute(&span.attributes, HTTP_RESPONSE_STATUS_CODE), Some(Value::IntValue(500..=599)))
}
