use core::num::NonZero;
use core::ops::Bound::{Excluded, Included, Unbounded};
use core::ops::RangeInclusive;
use core::time::Duration;
use std::collections::BTreeMap;
use std::time::Instant;

use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs, SeverityNumber};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::attribute::{DEPLOYMENT_ENVIRONMENT_NAME, ERROR_TYPE, HTTP_RESPONSE_STATUS_CODE, HTTP_ROUTE, SERVICE_NAME, SERVICE_NAMESPACE, URL_FULL};
use reqwest::{Client, StatusCode, Url};
use serde::{Serialize, Serializer};
use thiserror::Error;

use crate::error::diagnostic;
use crate::otlp::{Batch, unix_nanos};
use crate::records::{scope, string_attribute, timestamp};

const PROBE: &str = "http.probe";
const PROBE_VANTAGE: &str = "probe.vantage";
const PROBE_SCHEDULED: &str = "probe.scheduled_time";
const PROBE_AVAILABLE: &str = "probe.available";
const PROBE_DURATION: &str = "probe.duration";

#[derive(Debug, Clone)]
pub struct Probe {
    pub name: String,
    pub endpoint: Url,
    pub vantage: String,
    pub timeout: Duration,
    expected: RangeInclusive<StatusCode>,
}

#[derive(Debug, Clone, Copy, Error)]
#[error("the expected HTTP status range is reversed")]
pub struct ProbeError;

#[derive(Debug, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Response {
    Http {
        #[serde(serialize_with = "status_number")]
        status: StatusCode,
        available: bool,
    },
    Unavailable {
        #[serde(rename = "reason", serialize_with = "diagnostic")]
        error: reqwest::Error,
    },
}

#[derive(Debug, Serialize)]
pub struct Sample {
    pub scheduled: Timestamp,
    pub observed: Timestamp,
    pub elapsed: Duration,
    pub response: Response,
}

fn status_number<S: Serializer>(status: &StatusCode, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_u16(status.as_u16()) }

impl Sample {
    #[must_use]
    pub const fn available(&self) -> bool { matches!(self.response, Response::Http { available: true, .. }) }
}

impl Probe {
    pub fn new(name: String, vantage: String, endpoint: Url, timeout: Duration, expected: RangeInclusive<StatusCode>) -> Result<Self, ProbeError> {
        (!expected.is_empty()).then_some(Self { name, endpoint, vantage, timeout, expected }).ok_or(ProbeError)
    }

    pub async fn run(&self, client: &Client, scheduled: Timestamp) -> Sample {
        let started = Instant::now();
        let response = match client.get(self.endpoint.clone()).timeout(self.timeout).send().await {
            Ok(response) => Response::Http { status: response.status(), available: self.expected.contains(&response.status()) },
            Err(error) => Response::Unavailable { error: error.without_url() },
        };
        Sample { scheduled, observed: Timestamp::now(), elapsed: started.elapsed(), response }
    }

    #[must_use]
    pub fn batch(&self, sample: &Sample, namespace: &str, environment: &str) -> Option<Batch> {
        let observed = unix_nanos(sample.observed)?;
        let outcome = match &sample.response {
            Response::Http { status, .. } => KeyValue::new(HTTP_RESPONSE_STATUS_CODE, i64::from(status.as_u16())),
            Response::Unavailable { error } => KeyValue::new(ERROR_TYPE, error.to_string()),
        };
        let available = sample.available();
        let severity = if available { SeverityNumber::Info } else { SeverityNumber::Warn };
        let attributes = Attributes::from([
            KeyValue::new(URL_FULL, format!("{}{}", self.endpoint.origin().ascii_serialization(), self.endpoint.path())),
            KeyValue::new(HTTP_ROUTE, self.name.clone()),
            KeyValue::new(PROBE_VANTAGE, self.vantage.clone()),
            KeyValue::new(PROBE_SCHEDULED, sample.scheduled.to_string()),
            KeyValue::new(PROBE_AVAILABLE, available),
            KeyValue::new(PROBE_DURATION, sample.elapsed.as_secs_f64()),
            outcome,
        ])
        .0;
        let record = LogRecord { time_unix_nano: observed, observed_time_unix_nano: observed, severity_number: severity.into(), attributes, event_name: PROBE.to_owned(), ..LogRecord::default() };
        Some(Batch::Logs(ExportLogsServiceRequest {
            resource_logs: vec![ResourceLogs {
                resource: Some(Resource {
                    attributes: Attributes::from([
                        KeyValue::new(SERVICE_NAMESPACE, namespace.to_owned()),
                        KeyValue::new(DEPLOYMENT_ENVIRONMENT_NAME, environment.to_owned()),
                        KeyValue::new(SERVICE_NAME, self.name.clone()),
                    ])
                    .0,
                    ..Resource::default()
                }),
                scope_logs: vec![ScopeLogs { scope: Some(scope()), log_records: vec![record], ..ScopeLogs::default() }],
                ..ResourceLogs::default()
            }],
        }))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    pub scheduled: Timestamp,
    pub observed: Timestamp,
    pub available: bool,
}

impl Reading {
    pub(super) fn first(self, other: Self) -> Self { core::cmp::min_by_key(self, other, |read| (read.observed, read.available)) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ProbeKey<'a> {
    pub namespace: &'a str,
    pub environment: &'a str,
    pub name: &'a str,
    pub vantage: &'a str,
}

impl Batch {
    pub fn probes<'a>(&'a self, key: ProbeKey<'a>) -> impl Iterator<Item = Reading> {
        use opentelemetry_proto::tonic::common::v1::any_value::Value;

        self.logs()
            .filter(move |(attrs, _)| {
                [(SERVICE_NAMESPACE, key.namespace), (DEPLOYMENT_ENVIRONMENT_NAME, key.environment), (SERVICE_NAME, key.name)]
                    .into_iter()
                    .all(|(label, expected)| string_attribute(attrs, label) == Some(expected))
            })
            .filter_map(move |(_, log)| {
                let text = |key| string_attribute(&log.attributes, key);
                match (log.event_name.as_str(), text(HTTP_ROUTE), text(PROBE_VANTAGE), Self::attribute(&log.attributes, PROBE_AVAILABLE)) {
                    (PROBE, Some(name), Some(from), Some(Value::BoolValue(available))) if name == key.name && from == key.vantage =>
                        Some(Reading { available: *available, scheduled: text(PROBE_SCHEDULED)?.parse().ok()?, observed: timestamp(log.time_unix_nano)? }),
                    _ => None,
                }
            })
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Objective {
    target: f64,
    window: Duration,
    cadence: NonZero<i128>,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Alert {
    budget: f64,
    long: Duration,
    short: Duration,
}

#[derive(Debug, Clone, Copy, Error)]
pub enum ObjectiveError {
    #[error("availability objective must be strictly between zero and one")]
    Target,
    #[error("a probe cadence must be positive, with at least one probe in the objective window")]
    Window,
    #[error("alert budget share must be positive and at most one")]
    Budget,
    #[error("alert windows must be positive with the short window within the long one")]
    AlertWindows,
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Serialize)]
pub struct Availability {
    pub expected: u128,
    pub available: usize,
    pub failed: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub enum AlertState {
    Unknown { short: Availability, long: Availability },
    Clear { short: Availability, long: Availability },
    Firing { short: Availability, long: Availability },
}

impl Objective {
    pub fn new(target: f64, window: Duration, cadence: Duration) -> Result<Self, ObjectiveError> {
        let target = (0.0 < target && target < 1.0).then_some(target).ok_or(ObjectiveError::Target)?;
        let cadence = cadence_nanos(cadence).filter(|cadence| cadence.get().unsigned_abs() <= window.as_nanos()).ok_or(ObjectiveError::Window)?;
        Ok(Self { target, window, cadence })
    }

    #[must_use]
    pub const fn target(self) -> f64 { self.target }

    #[must_use]
    pub const fn window(self) -> Duration { self.window }

    #[must_use]
    pub const fn cadence(self) -> Duration { Duration::from_nanos_u128(self.cadence.get().unsigned_abs()) }

    pub fn report(self, reads: impl IntoIterator<Item = Reading>, until: Timestamp, alert: Option<Alert>) -> (Availability, Option<AlertState>) {
        let readings = readings(reads, self.cadence, until);
        let evaluate = |window| self.evaluate(&readings, until, window);
        (evaluate(self.window), alert.map(|rule| self.alert(rule, evaluate(rule.short), evaluate(rule.long))))
    }

    fn alert(self, rule: Alert, short: Availability, long: Availability) -> AlertState {
        let threshold = rule.budget * (1.0 - self.target) * (self.window.as_secs_f64() / rule.long.as_secs_f64());
        let rates = short.error_rate().zip(long.error_rate());
        match rates {
            None => AlertState::Unknown { short, long },
            Some((fast, slow)) if fast > threshold && slow > threshold => AlertState::Firing { short, long },
            Some(_) => AlertState::Clear { short, long },
        }
    }

    fn evaluate(self, reads: &BTreeMap<Timestamp, Reading>, until: Timestamp, window: Duration) -> Availability {
        let step = self.cadence.get();
        let upper = until.as_nanosecond().div_euclid(step) * step;
        let start = upper.saturating_sub(i128::try_from(window.as_nanos()).unwrap_or(i128::MAX));
        let expected = window.as_nanos() / step.unsigned_abs();
        let lower = Timestamp::from_nanosecond(start).map_or(Unbounded, Included);
        let upper = match Timestamp::from_nanosecond(upper) {
            Ok(upper) => Excluded(upper),
            Err(_) => return Availability { expected, ..Availability::default() },
        };
        let (available, failed) =
            reads.range((lower, upper)).map(|(_, read)| (usize::from(read.available), usize::from(!read.available))).fold((0, 0), |(available, failed), (yes, no)| (available + yes, failed + no));
        Availability { expected, available, failed }
    }
}

impl Alert {
    pub fn new(budget: f64, long: Duration, short: Duration) -> Result<Self, ObjectiveError> {
        let budget = (0.0 < budget && budget <= 1.0).then_some(budget).ok_or(ObjectiveError::Budget)?;
        (!short.is_zero() && short <= long).then_some(Self { budget, long, short }).ok_or(ObjectiveError::AlertWindows)
    }

    #[must_use]
    pub const fn long_window(self) -> Duration { self.long }
}

impl Availability {
    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "Availability rates are reported as ratios over counted probes")]
    pub fn error_rate(self) -> Option<f64> {
        let measured = self.available.checked_add(self.failed)?;
        (self.expected != 0 && measured as u128 == self.expected).then(|| self.failed as f64 / measured as f64)
    }
}

fn readings(reads: impl IntoIterator<Item = Reading>, cadence: NonZero<i128>, until: Timestamp) -> BTreeMap<Timestamp, Reading> {
    reads
        .into_iter()
        .filter(|read| {
            let scheduled = read.scheduled.as_nanosecond();
            let observed = read.observed.as_nanosecond();
            read.observed <= until && observed >= scheduled && (observed - scheduled) < cadence.get() && scheduled.rem_euclid(cadence.get()) == 0
        })
        .fold(BTreeMap::new(), |mut reads, read| {
            reads.entry(read.scheduled).and_modify(|existing: &mut Reading| *existing = existing.first(read)).or_insert(read);
            reads
        })
}

fn cadence_nanos(cadence: Duration) -> Option<NonZero<i128>> { NonZero::new(i128::try_from(cadence.as_nanos()).ok()?) }

#[must_use]
pub fn slot(now: Timestamp, cadence: Duration) -> Option<Timestamp> {
    let cadence = cadence_nanos(cadence)?.get();
    let now = now.as_nanosecond();
    Timestamp::from_nanosecond(now.div_euclid(cadence) * cadence).ok()
}
