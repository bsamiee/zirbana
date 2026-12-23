use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use futures::TryStreamExt;
use jiff::{SignedDuration, Timestamp};
use opentelemetry::trace::{SpanId, TraceId};
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use opentelemetry_proto::tonic::trace::v1::status::StatusCode;
use opentelemetry_semantic_conventions::attribute::{
    DEPLOYMENT_ENVIRONMENT_NAME, DEPLOYMENT_ID, HOST_NAME, HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, HTTP_ROUTE, MESSAGING_DESTINATION_NAME, MESSAGING_OPERATION_NAME, RPC_METHOD,
    RPC_SYSTEM_NAME, SERVICE_NAME, SERVICE_NAMESPACE, SERVICE_VERSION,
};
use serde::{Deserialize, Serialize};

use crate::errors::HistoryFailure;
use crate::exceptions::{ExceptionGroup, Exceptions};
use crate::history::{History, Query, Recorded};
use crate::otlp::{Batch, Signal};
use crate::records::{Service, first_span, string_attribute, timestamp};

// --- [QUERIES] -------------------------------------------------------------------------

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
    #[serde(skip_serializing_if = "is_default")]
    pub omitted: usize,
    pub records: Vec<T>,
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool { *value == T::default() }

#[derive(Debug, Clone, Copy, Default, Deserialize, strum::Display, strum::EnumString, strum::IntoStaticStr, strum::VariantArray)]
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
    pub async fn read(&self, history: &History, signals: &[Signal], now: Timestamp) -> Result<Page, HistoryFailure> {
        let mut query = self.query(signals, now)?;
        let size = query.limit.get() as usize;
        query.limit = query.limit.saturating_add(1);
        let mut page = query_page(&query, history.read(now, &query).await?);
        page.before = (page.records.len() > size)
            .then(|| {
                page.records.truncate(size);
                page.records.last().map(|record| record.sequence)
            })
            .flatten();
        Ok(page)
    }

    pub async fn services(&self, history: &History, now: Timestamp) -> Result<Page<ServiceLevel>, HistoryFailure> {
        let query = self.window(View::Services, now)?;
        let mut seen = HashSet::new();
        let mut groups = BTreeMap::<_, Distribution>::new();
        history
            .selected(now, &query)
            .try_for_each(|record| {
                record
                    .batch
                    .spans()
                    .filter(|(_, span)| first_span(&mut seen, span))
                    .filter_map(|(resource, span)| {
                        timestamp(span.end_time_unix_nano).filter(|at| query.range.contains(at))?;
                        let endpoint = |key| string_attribute(&span.attributes, key).filter(|value| !value.is_empty());
                        let (kind, route, method) = match span.kind() {
                            SpanKind::Server if endpoint(HTTP_REQUEST_METHOD).is_some() || Batch::attribute(&span.attributes, HTTP_RESPONSE_STATUS_CODE).is_some() =>
                                ("http", endpoint(HTTP_ROUTE), endpoint(HTTP_REQUEST_METHOD)),
                            SpanKind::Server if endpoint(RPC_METHOD).is_some() || endpoint("rpc.service").is_some() =>
                                ("rpc", endpoint("rpc.service").or_else(|| endpoint(RPC_SYSTEM_NAME)).or_else(|| endpoint("rpc.system")), endpoint(RPC_METHOD)),
                            SpanKind::Consumer if endpoint(MESSAGING_DESTINATION_NAME).is_some() || endpoint(MESSAGING_OPERATION_NAME).is_some() =>
                                ("messaging", endpoint(MESSAGING_DESTINATION_NAME), endpoint(MESSAGING_OPERATION_NAME)),
                            _ => return None,
                        };
                        let duration = span.end_time_unix_nano.checked_sub(span.start_time_unix_nano).filter(|_| span.start_time_unix_nano != 0)?;
                        let route = Route { identity: Service::read(resource), kind, endpoint: route.map(str::to_owned), method: method.map(str::to_owned) };
                        let attr = |key| string_attribute(resource, key).map(str::to_owned);
                        Some(((route, attr(DEPLOYMENT_ID), attr(SERVICE_VERSION)), (duration, failed(span))))
                    })
                    .for_each(|(series, (duration, failed))| groups.entry(series).or_default().record(duration, failed));
                core::future::ready(Ok(()))
            })
            .await?;
        let records = groups
            .into_iter()
            .map(|((route, deployment, version), distribution)| {
                let [p50_ns, p95_ns, p99_ns] = distribution.percentiles().unwrap_or_default();
                let Distribution { requests, failed, .. } = distribution;
                ServiceLevel { route, deployment, version, requests, failed, p50_ns, p95_ns, p99_ns, distribution }
            })
            .collect();
        Ok(query_page(&query, records))
    }

    pub async fn incidents(&self, history: &History, now: Timestamp) -> Result<Page<Incident>, HistoryFailure> {
        let query = self.window(View::Incidents, now)?;
        let mut incidents = Incidents { limit: query.limit.get() as usize, ..Incidents::default() };
        history
            .selected(now, &query)
            .try_for_each(|record| {
                incidents.record(&record, &query.range);
                core::future::ready(Ok(()))
            })
            .await?;
        core::mem::take(&mut incidents.groups).groups().for_each(|group| incidents.add(group.last, || Incident::Exception(Box::new(group))));
        let omitted = incidents.count - incidents.latest.len();
        let records = incidents.latest.into_values().rev().collect();
        Ok(Page { omitted, ..query_page(&query, records) })
    }

    fn query(&self, signals: &[Signal], now: Timestamp) -> Result<Query, HistoryFailure> {
        let until = self.until.unwrap_or(now);
        let since = self.since.unwrap_or_else(|| until.saturating_sub(SignedDuration::from_hours(1)).unwrap_or(Timestamp::MIN));
        (since <= until).then_some(()).ok_or(HistoryFailure::Times { since, until })?;
        let trace = self
            .trace
            .as_deref()
            .map(|text| {
                TraceId::from_hex(text)
                    .ok()
                    .filter(|id| text.as_bytes().iter().all(u8::is_ascii_hexdigit) && text.len() == id.to_bytes().len() * 2 && *id != TraceId::INVALID)
                    .ok_or_else(|| HistoryFailure::Trace(text.to_owned()))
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
        Ok(Query { range: since..=until, signals: signals.to_vec(), resource, trace, before: self.before, limit: self.limit.unwrap_or(const { NonZero::new(100).unwrap() }) })
    }

    fn window(&self, view: View, now: Timestamp) -> Result<Query, HistoryFailure> {
        match self.before {
            Some(cursor) => Err(HistoryFailure::Cursor(cursor)),
            None => self.query(view.signals(), now),
        }
    }
}

const fn query_page<T>(query: &Query, records: Vec<T>) -> Page<T> { Page { since: *query.range.start(), until: *query.range.end(), before: None, omitted: 0, records } }

// --- [SERVICE_TIMINGS] -----------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct Route {
    #[serde(flatten)]
    pub identity: Service,
    pub kind: &'static str,
    #[serde(rename = "route")]
    pub endpoint: Option<String>,
    pub method: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ServiceLevel {
    #[serde(flatten)]
    pub route: Route,
    pub deployment: Option<String>,
    pub version: Option<String>,
    pub requests: usize,
    pub failed: usize,
    pub p50_ns: u64,
    pub p95_ns: u64,
    pub p99_ns: u64,
    #[serde(skip)]
    distribution: Distribution,
}

#[derive(Debug, Default)]
struct Distribution {
    requests: usize,
    failed: usize,
    durations: BTreeMap<u64, usize>,
}

impl Distribution {
    fn record(&mut self, elapsed: u64, failed: bool) {
        self.requests += 1;
        self.failed += usize::from(failed);
        *self.durations.entry(elapsed).or_default() += 1;
    }

    fn include(&mut self, sibling: &Self) {
        self.requests += sibling.requests;
        self.failed += sibling.failed;
        sibling.durations.iter().for_each(|(&elapsed, &count)| *self.durations.entry(elapsed).or_default() += count);
    }

    fn percentiles(&self) -> Option<[u64; 3]> {
        (self.requests > 0).then_some(())?;
        let ranks = [50_usize, 95, 99].map(|percent| (self.requests / 100) * percent + ((self.requests % 100) * percent).div_ceil(100));
        let mut seen = 0;
        let mut ordered = self.durations.iter().peekable();
        let [median, p95, p99] = ranks.map(|rank| {
            while let Some((&elapsed, &count)) = ordered.peek().copied() {
                if seen + count >= rank {
                    return Some(elapsed);
                }
                seen += count;
                ordered.next();
            }
            None
        });
        Some([median?, p95?, p99?])
    }

    #[expect(clippy::cast_precision_loss, reason = "Error rates are floating-point ratios")]
    fn error_rate(&self) -> Option<f64> { (self.requests > 0).then_some(self.failed as f64 / self.requests as f64) }
}

#[derive(Debug, Serialize)]
pub struct Comparison {
    pub current: Page<ServiceLevel>,
    pub baseline: Page<ServiceLevel>,
    pub changes: Vec<Change>,
}

#[derive(Debug, Serialize)]
pub struct Change {
    pub route: Route,
    pub current_series: usize,
    pub baseline_series: usize,
    pub current_requests: usize,
    pub baseline_requests: usize,
    pub error_rate_delta: Option<f64>,
    pub p50_delta_ns: Option<i128>,
    pub p95_delta_ns: Option<i128>,
    pub p99_delta_ns: Option<i128>,
}

impl Page<ServiceLevel> {
    #[must_use]
    pub fn compare(self, baseline: Self) -> Comparison {
        let routes = |rows: &[ServiceLevel]| {
            let mut routes = BTreeMap::<_, (usize, Distribution)>::new();
            rows.iter().for_each(|row| {
                let (series, distribution) = routes.entry(row.route.clone()).or_default();
                *series += 1;
                distribution.include(&row.distribution);
            });
            routes
        };
        let current = routes(&self.records);
        let previous = routes(&baseline.records);
        let changes = current
            .keys()
            .chain(previous.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|route| {
                let present = current.get(route);
                let before = previous.get(route);
                let [p50, p95, p99] =
                    present.and_then(|(_, data)| data.percentiles()).zip(before.and_then(|(_, data)| data.percentiles())).map_or([None; 3], |([median, p95, p99], [old_median, old_p95, old_p99])| {
                        [(median, old_median), (p95, old_p95), (p99, old_p99)].map(|(new, old)| Some(i128::from(new) - i128::from(old)))
                    });
                let rate = |group: Option<&(usize, Distribution)>| group.and_then(|(_, data)| data.error_rate());
                Change {
                    route: route.clone(),
                    current_series: present.map_or(0, |group| group.0),
                    baseline_series: before.map_or(0, |group| group.0),
                    current_requests: present.map_or(0, |group| group.1.requests),
                    baseline_requests: before.map_or(0, |group| group.1.requests),
                    error_rate_delta: rate(present).zip(rate(before)).map(|(latest, prior)| latest - prior),
                    p50_delta_ns: p50,
                    p95_delta_ns: p95,
                    p99_delta_ns: p99,
                }
            })
            .collect();
        Comparison { current: self, baseline, changes }
    }
}

// --- [INCIDENTS] -----------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(tag = "evidence", rename_all = "snake_case")]
pub enum Incident {
    Exception(Box<ExceptionGroup>),
    FailedSpan { at: Timestamp, resource: Vec<KeyValue>, span: Box<Span> },
    ErrorLog { at: Timestamp, resource: Vec<KeyValue>, log: Box<LogRecord> },
}

impl fmt::Display for Incident {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exception(group) => write!(out, "{} · {} · {} span events and {} log records", group.last, group.kind(), group.span_events, group.log_records),
            Self::FailedSpan { at, span, .. } => write!(out, "{at} · failed span {}", span.name),
            Self::ErrorLog { at, log, .. } => {
                let severity = Some(log.severity_text.as_str()).filter(|text| !text.is_empty()).unwrap_or_else(|| log.severity_number().as_str_name());
                let detail = Some(log.event_name.as_str())
                    .filter(|text| !text.is_empty())
                    .or_else(|| match log.body.as_ref()?.value.as_ref()? {
                        Value::StringValue(text) if !text.is_empty() => Some(text.as_str()),
                        _ => None,
                    })
                    .unwrap_or("log");
                write!(out, "{at} · {severity} {detail}")
            }
        }
    }
}

#[derive(Default)]
struct Incidents {
    limit: usize,
    count: usize,
    seen: HashSet<(TraceId, SpanId)>,
    groups: Exceptions,
    latest: BTreeMap<(Timestamp, usize), Incident>,
}

impl Incidents {
    fn record(&mut self, record: &Recorded, range: &core::ops::RangeInclusive<Timestamp>) {
        let received = record.received;
        record.batch.logs().for_each(|(resource, log)| {
            let at = Batch::log_time(log, received);
            let grouped = self.groups.record(resource, &log.attributes, &log.trace_id, at, Signal::Logs);
            if !grouped && log.severity_number >= i32::from(SeverityNumber::Error) {
                self.add(at, || Incident::ErrorLog { at, resource: resource.to_vec(), log: Box::new(log.clone()) });
            }
        });
        record.batch.spans().for_each(|(resource, span)| {
            if first_span(&mut self.seen, span) && !self.groups.span(resource, span, range) && failed(span) {
                let at = timestamp(span.end_time_unix_nano).or_else(|| timestamp(span.start_time_unix_nano)).unwrap_or(received);
                range.contains(&at).then(|| self.add(at, || Incident::FailedSpan { at, resource: resource.to_vec(), span: Box::new(span.clone()) }));
            }
        });
    }

    fn add(&mut self, at: Timestamp, incident: impl FnOnce() -> Incident) {
        self.count += 1;
        let key = (at, self.count);
        if self.latest.len() < self.limit || self.latest.first_key_value().is_some_and(|(first, _)| key > *first) {
            self.latest.insert(key, incident());
            (self.latest.len() > self.limit).then(|| self.latest.pop_first());
        }
    }
}

fn failed(span: &Span) -> bool {
    span.status.as_ref().is_some_and(|status| status.code() == StatusCode::Error) || matches!(Batch::attribute(&span.attributes, HTTP_RESPONSE_STATUS_CODE), Some(Value::IntValue(500..=599)))
}
