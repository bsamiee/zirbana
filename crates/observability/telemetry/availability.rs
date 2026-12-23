use core::error::Error;
use core::fmt;
use core::iter::successors;
use core::ops::{Range, RangeInclusive};
use core::time::Duration;
use std::collections::BTreeSet;

use futures::stream::{self, Stream};
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::AnyValue;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs, SeverityNumber};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::SCHEMA_URL;
use opentelemetry_semantic_conventions::attribute::{
    DEPLOYMENT_ENVIRONMENT_NAME, ERROR_TYPE, HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, NETWORK_PEER_ADDRESS, SERVICE_NAME, SERVICE_NAMESPACE, URL_FULL,
};
use reqwest::{Client, ClientBuilder, Method, RequestBuilder, Response, StatusCode};
use serde::{Serialize, Serializer};
use tokio::time::{Instant, sleep};
use url::Position;

use crate::errors::diagnostic;
use crate::otlp::{Batch, unix_nanos};
use crate::records::{scope, string_attribute, timestamp};

const PROBE: &str = "probe.http";
const PROBE_VANTAGE: &str = "probe.vantage";

#[derive(Debug, thiserror::Error)]
pub enum DeclarationError {
    #[error("a probe cadence must be longer than zero")]
    Cadence,
    #[error("the expected HTTP status range is empty")]
    Status,
    #[error("a probe endpoint must use HTTP or HTTPS")]
    Endpoint,
    #[error("build the probe request")]
    Request(#[from] reqwest::Error),
    #[error("an availability target of {0} must lie between zero and one")]
    Target(f64),
    #[error("an objective window must hold between one and {} probe slots", u32::MAX - 1)]
    Window,
    #[error("alert windows {:?} and {:?} must ascend, at least one cadence and at most the objective window long", .0.short, .0.long)]
    AlertWindows(Alert),
    #[error("an alert budget share of {} must be above zero, at most one and below {reach}, the most that {:?} can spend", .alert.budget, .alert.long)]
    Budget { alert: Alert, reach: f64 },
}

// --- [PROBES] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Probe<'name> {
    pub namespace: &'name str,
    pub environment: &'name str,
    pub name: &'name str,
    pub vantage: &'name str,
}

#[derive(Debug, Serialize)]
pub struct Sample<'name> {
    pub probe: Probe<'name>,
    #[serde(serialize_with = "diagnostic")]
    pub method: Method,
    pub endpoint: String,
    pub started: Timestamp,
    pub observed: Timestamp,
    pub elapsed: Duration,
    #[serde(flatten, serialize_with = "outcome")]
    pub response: reqwest::Result<Response>,
    pub failure: Option<String>,
}

impl<'name> Probe<'name> {
    pub fn samples(
        self,
        every: Duration,
        expected: RangeInclusive<StatusCode>,
        mut client: impl FnMut(ClientBuilder) -> ClientBuilder,
        mut request: impl FnMut(Client) -> RequestBuilder,
    ) -> Result<impl Stream<Item = Sample<'name>>, DeclarationError> {
        let cadence = Cadence::new(every)?;
        (!expected.is_empty()).ok_or(DeclarationError::Status)?;
        let mut prepare = move || client(Client::builder()).build().map(&mut request);
        let declared = prepare()?.build()?;
        matches!(declared.url().scheme(), "http" | "https").ok_or(DeclarationError::Endpoint)?;
        let timeout = declared.timeout().map_or(every, |timeout| every.min(*timeout));
        let method = declared.method().clone();
        let endpoint = declared.url()[..Position::AfterPath].to_owned();
        Ok(stream::unfold((None, prepare), move |(last, mut prepare)| {
            let (expected, method, endpoint) = (expected.clone(), method.clone(), endpoint.clone());
            async move {
                let (slot, started) = cadence.enter(last).await;
                let attempt = prepare();
                let clock = Instant::now();
                let response = async {
                    let mut response = attempt?.timeout(timeout).send().await?;
                    while expected.contains(&response.status()) && response.chunk().await?.is_some() {}
                    Ok(response)
                }
                .await
                .map_err(reqwest::Error::without_url);
                let failure = match &response {
                    Ok(response) => (!expected.contains(&response.status())).then(|| response.status().as_str().to_owned()),
                    Err(error) => Some(class(error).to_owned()),
                };
                let sample = Sample { probe: self, method, endpoint, started, observed: Timestamp::now(), elapsed: clock.elapsed(), response, failure };
                Some((sample, (Some(slot), prepare)))
            }
        }))
    }

    pub(super) const fn resource(self) -> [(&'static str, &'name str); 3] { [(SERVICE_NAMESPACE, self.namespace), (DEPLOYMENT_ENVIRONMENT_NAME, self.environment), (SERVICE_NAME, self.name)] }
}

impl fmt::Display for Sample<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.response {
            Ok(response) => write!(out, "{}", response.status()),
            Err(error) => write!(out, "{}", chain(error)),
        }
    }
}

fn outcome<S: Serializer>(response: &reqwest::Result<Response>, serializer: S) -> Result<S::Ok, S::Error> {
    match response {
        Ok(response) => serializer.collect_map([("status", response.status().as_u16())]),
        Err(error) => serializer.collect_map([("error", chain(error).to_string())]),
    }
}

fn chain(error: &reqwest::Error) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        write!(out, "{error}")?;
        successors(error.source(), |cause| (*cause).source()).try_for_each(|cause| write!(out, ": {cause}"))
    })
}

fn class(error: &reqwest::Error) -> &'static str {
    match error {
        _ if error.is_timeout() => "timeout",
        _ if error.is_dns() => "dns",
        _ if error.is_connect() => "connect",
        _ if error.is_redirect() => "redirect",
        _ if error.is_decode() || error.is_body() => "body",
        _ => "request",
    }
}

// --- [EVIDENCE] ------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    pub started: Timestamp,
    pub failure: Option<String>,
}

impl From<&Sample<'_>> for Batch {
    fn from(sample: &Sample<'_>) -> Self {
        let (severity, text) = match sample.failure {
            None => (SeverityNumber::Info, "INFO"),
            Some(_) => (SeverityNumber::Error, "ERROR"),
        };
        let response = sample.response.as_ref().ok();
        let attributes = [
            KeyValue::new(HTTP_REQUEST_METHOD, sample.method.to_string()),
            KeyValue::new(URL_FULL, sample.endpoint.clone()),
            KeyValue::new(PROBE_VANTAGE, sample.probe.vantage.to_owned()),
            KeyValue::new("probe.duration", sample.elapsed.as_secs_f64()),
        ]
        .into_iter()
        .chain(response.map(|response| KeyValue::new(HTTP_RESPONSE_STATUS_CODE, i64::from(response.status().as_u16()))))
        .chain(response.and_then(Response::remote_addr).map(|peer| KeyValue::new(NETWORK_PEER_ADDRESS, peer.ip().to_string())))
        .chain(sample.failure.clone().map(|failure| KeyValue::new(ERROR_TYPE, failure)));
        let record = LogRecord {
            time_unix_nano: unix_nanos(sample.started).unwrap_or_default(),
            observed_time_unix_nano: unix_nanos(sample.observed).unwrap_or_default(),
            severity_number: severity.into(),
            severity_text: text.to_owned(),
            body: Some(AnyValue { value: Some(Value::StringValue(sample.to_string())) }),
            attributes: Attributes::from(attributes).0,
            event_name: PROBE.to_owned(),
            ..LogRecord::default()
        };
        let resource = Attributes::from(sample.probe.resource().map(|(key, value)| KeyValue::new(key, value.to_owned()))).0;
        Self::Logs(ExportLogsServiceRequest {
            resource_logs: vec![ResourceLogs {
                resource: Some(Resource { attributes: resource, ..Resource::default() }),
                scope_logs: vec![ScopeLogs { scope: Some(scope()), log_records: vec![record], schema_url: SCHEMA_URL.to_owned() }],
                schema_url: SCHEMA_URL.to_owned(),
            }],
        })
    }
}

impl Batch {
    pub fn probes(&self, probe: Probe<'_>) -> impl Iterator<Item = Reading> {
        self.logs()
            .filter(move |(resource, log)| {
                log.event_name == PROBE
                    && string_attribute(&log.attributes, PROBE_VANTAGE) == Some(probe.vantage)
                    && probe.resource().into_iter().all(|(key, value)| string_attribute(resource, key) == Some(value))
            })
            .filter_map(|(_, log)| Some(Reading { started: timestamp(log.time_unix_nano)?, failure: string_attribute(&log.attributes, ERROR_TYPE).map(str::to_owned) }))
    }
}

// --- [SLOTS] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Cadence(Duration);

impl Cadence {
    fn new(every: Duration) -> Result<Self, DeclarationError> { (!every.is_zero()).then_some(Self(every)).ok_or(DeclarationError::Cadence) }

    const fn nanos(self) -> i128 { self.0.as_nanos().cast_signed() }

    fn slot(self, time: Timestamp) -> i128 { time.as_nanosecond().div_euclid(self.nanos()) }

    fn slots(self, window: Duration) -> u32 { u32::try_from(window.as_nanos() / self.0.as_nanos()).unwrap_or(u32::MAX) }

    async fn enter(self, last: Option<i128>) -> (i128, Timestamp) {
        loop {
            let now = Timestamp::now();
            match self.slot(now) {
                slot if last == Some(slot) => sleep(Duration::from_nanos_u128((self.nanos() - now.as_nanosecond().rem_euclid(self.nanos())).unsigned_abs())).await,
                slot => break (slot, now),
            }
        }
    }
}

// --- [OBJECTIVES] ----------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Objective {
    target: f64,
    window: Duration,
    cadence: Cadence,
    alerts: Vec<Alert>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Alert {
    pub budget: f64,
    pub long: Duration,
    pub short: Duration,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Report {
    pub target: f64,
    pub window: Duration,
    pub every: Duration,
    pub measured: Availability,
    pub availability: Option<f64>,
    pub met: Option<bool>,
    pub spent: f64,
    pub outages: Vec<Outage>,
    pub alerts: Vec<AlertState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Availability {
    pub expected: u32,
    pub available: u32,
    pub failed: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Outage {
    pub began: Timestamp,
    pub recovered: Option<Timestamp>,
    pub measured: Availability,
    pub causes: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct AlertState {
    pub rule: Alert,
    pub limit: f64,
    pub burn: f64,
    pub long: Availability,
    pub short: Availability,
    pub firing: Option<bool>,
}

impl Objective {
    pub fn new(target: f64, window: Duration, every: Duration, alerts: impl IntoIterator<Item = Alert>) -> Result<Self, DeclarationError> {
        let objective = Self { target, window, cadence: Cadence::new(every)?, alerts: alerts.into_iter().collect() };
        (0.0 < target && target < 1.0).ok_or(DeclarationError::Target(target))?;
        (1..u32::MAX).contains(&objective.cadence.slots(window)).ok_or(DeclarationError::Window)?;
        objective.alerts.iter().try_for_each(|alert| {
            [every, alert.short, alert.long, window].is_sorted().ok_or(DeclarationError::AlertWindows(*alert))?;
            let reach = objective.reach(alert);
            (0.0 < alert.budget && alert.budget <= 1.0 && alert.budget < reach).ok_or(DeclarationError::Budget { alert: *alert, reach })
        })?;
        Ok(objective)
    }

    #[must_use]
    pub fn evidence(&self, through: Timestamp) -> RangeInclusive<Timestamp> { through.saturating_sub(self.window.saturating_add(self.cadence.0)).unwrap_or(Timestamp::MIN)..=through }

    pub fn report(&self, readings: impl IntoIterator<Item = Reading>, through: Timestamp) -> Report {
        let slots = self.cadence.slots(self.window);
        let origin = self.cadence.slot(through) - i128::from(slots);
        let mut readings =
            readings.into_iter().filter_map(|reading| u32::try_from(self.cadence.slot(reading.started) - origin).ok().filter(|slot| *slot < slots).map(|slot| (slot, reading))).collect::<Vec<_>>();
        readings.sort_unstable_by(|(left_slot, left), (right_slot, right)| {
            (left_slot, left.failure.is_none(), left.started, left.failure.as_deref()).cmp(&(right_slot, right.failure.is_none(), right.started, right.failure.as_deref()))
        });
        readings.dedup_by_key(|(slot, _)| *slot);
        let measure = |range: Range<u32>| {
            let edge = |bound| readings.partition_point(|(slot, _)| *slot < bound);
            let within = readings.get(edge(range.start)..edge(range.end)).unwrap_or_default();
            let count = |available| within.iter().map(|(_, reading)| u32::from(reading.failure.is_none() == available)).sum();
            Availability { expected: range.end - range.start, available: count(true), failed: count(false) }
        };
        let recent = |window| measure(slots - self.cadence.slots(window)..slots);
        let outages = readings
            .split_inclusive(|(_, reading)| reading.failure.is_none())
            .filter_map(|run| {
                let (start, first) = run.first().filter(|(_, reading)| reading.failure.is_some())?;
                let recovery = run.last().filter(|(_, reading)| reading.failure.is_none());
                Some(Outage {
                    began: first.started,
                    recovered: recovery.map(|(_, reading)| reading.started),
                    measured: measure(*start..recovery.map_or(slots, |(slot, _)| *slot)),
                    causes: run.iter().filter_map(|(_, reading)| reading.failure.clone()).collect(),
                })
            })
            .collect();
        let alerts = self
            .alerts
            .iter()
            .map(|alert| {
                let (long, short, reach) = (recent(alert.long), recent(alert.short), self.reach(alert));
                let firing = match [long, short].map(|window| window.meets(1.0 - alert.budget / reach)) {
                    [Some(false), Some(false)] => Some(true),
                    [Some(true), _] | [_, Some(true)] => Some(false),
                    _ => None,
                };
                AlertState { rule: *alert, limit: alert.budget / (reach * (1.0 - self.target)), burn: self.burn(long).min(self.burn(short)), long, short, firing }
            })
            .collect();
        let measured = recent(self.window);
        Report {
            target: self.target,
            window: self.window,
            every: self.cadence.0,
            measured,
            availability: measured.ratio(),
            met: measured.meets(self.target),
            spent: self.burn(measured),
            outages,
            alerts,
        }
    }

    fn burn(&self, measured: Availability) -> f64 { f64::from(measured.failed) / (f64::from(measured.expected) * (1.0 - self.target)) }

    fn reach(&self, alert: &Alert) -> f64 { f64::from(self.cadence.slots(alert.long)) / (f64::from(self.cadence.slots(self.window)) * (1.0 - self.target)) }
}

impl Availability {
    fn ratio(self) -> Option<f64> {
        let observed = self.available + self.failed;
        (observed != 0).then(|| f64::from(self.available) / f64::from(observed))
    }

    fn meets(self, floor: f64) -> Option<bool> {
        let [proven, possible] = [self.available, self.expected - self.failed].map(|slots| f64::from(slots) / f64::from(self.expected) >= floor);
        (proven == possible).then_some(proven)
    }
}
