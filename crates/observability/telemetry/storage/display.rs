use core::fmt;
use std::collections::BTreeMap;

use jiff::SignedDuration;
use jiff::fmt::friendly::{Direction, SpanPrinter};
use opentelemetry_proto::tonic::logs::v1::SeverityNumber;
use opentelemetry_semantic_conventions::attribute::{DEPLOYMENT_ENVIRONMENT_NAME, DEPLOYMENT_ID, HOST_NAME, HTTP_ROUTE, SERVER_ADDRESS, SERVICE_INSTANCE_ID, SERVICE_NAME, SERVICE_NAMESPACE};
use serde_json::Value;

use super::errors::is_failed;
use super::records::{hex_identifier, labels};
use super::{ErrorGroup, Latency, LatencyChange, Page, QueueStatus, RouteStatistics, StoredBatch, StoredSeries};
use crate::metrics::{Point, points};
use crate::signals::{json, record_time, severity, timestamp};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

impl<T: fmt::Display> fmt::Display for Page<T> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Records from {} to {}: {}", self.since, self.until, self.records.len())?;
        self.records.iter().try_for_each(|record| writeln!(out, "  {record}"))?;
        self.omitted.iter().try_for_each(|omitted| writeln!(out, "Records left out: {omitted}"))?;
        self.before.iter().try_for_each(|before| writeln!(out, "Earlier records lie before sequence {before}"))
    }
}

impl fmt::Display for StoredBatch {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let logs = self.batch.log_records().map(|(resource, log)| {
            let body = log.body.as_ref().map_or_default(|body| json(body).to_string());
            let said = joined(" ", [body, labelled(&labels(&log.attributes))]);
            let line = joined(" · ", [severity(log).unwrap_or_default().to_owned(), log.event_name.clone(), said, named("trace", hex_identifier::<16>(&log.trace_id))]);
            (record_time(log, self.received), resource, line)
        });
        let spans = self.batch.spans().map(|(resource, span)| {
            let (start, end) = (timestamp(span.start_time_unix_nano), timestamp(span.end_time_unix_nano));
            let took = start.zip(end).filter(|(begun, ended)| begun <= ended).map_or_default(|(begun, ended)| elapsed(ended.duration_since(begun).as_nanos(), Direction::Auto));
            let failed = if is_failed(span) { "failed".to_owned() } else { String::new() };
            let message = span.status.as_ref().filter(|status| !status.message.is_empty()).map_or_default(|status| Value::from(status.message.as_str()).to_string());
            (start.or(end).unwrap_or(self.received), resource, joined(" · ", [span.name.clone(), took, failed, message, named("trace", hex_identifier::<16>(&span.trace_id))]))
        });
        let readings = self.batch.metrics().flat_map(|(resource, metric)| points(metric).flat_map(Point::readings).map(move |reading| (resource, reading)));
        let readings = readings.map(|(resource, reading)| {
            let line = joined(" · ", [joined(" ", [reading.name.to_string(), labelled(&reading.labels())]), measured(reading.value, reading.unit)]);
            (timestamp(reading.point.time_unix_nano).unwrap_or(self.received), resource, line)
        });
        write!(out, "{} · {} · {}", self.sequence, self.received, self.batch.signal())?;
        logs.chain(spans).chain(readings).try_for_each(|(at, resource, line)| write!(out, "\n    {}", joined(" · ", [at.to_string(), origin(&labels(resource)), line])))
    }
}

impl fmt::Display for ErrorGroup {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let severity = self.severity.and_then(|number| SeverityNumber::try_from(number).ok()).filter(|number| *number != SeverityNumber::Unspecified);
        let kind = self.exception.kind.as_deref().or_else(|| severity?.as_str_name().strip_prefix("SEVERITY_NUMBER_")).unwrap_or("failed");
        let occurrences = self.exception.kind.as_ref().map_or_default(|_| format!("{} span events and {} log records", self.span_events, self.log_records));
        let first = Some(self.first).filter(|first| *first < self.last);
        let parts = [
            self.last.to_string(),
            kind.to_owned(),
            self.name.clone().unwrap_or_default(),
            self.exception.message.as_deref().map_or_default(|message| Value::from(message).to_string()),
            occurrences,
            origin(&self.resource),
            named("first", first),
            named("deployment", self.first_deployment.as_ref().filter(|_| first.is_some())),
            named("trace", self.latest_trace.as_ref()),
        ];
        out.write_str(&joined(" · ", parts))
    }
}

impl fmt::Display for StoredSeries {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let endpoint = [SERVER_ADDRESS, HTTP_ROUTE].map(|attribute| self.resource.get(attribute).and_then(Value::as_str).unwrap_or_default()).concat();
        out.write_str(&joined(" · ", [joined(" ", [self.name.clone(), labelled(&self.attributes)]), origin(&self.resource), endpoint]))?;
        self.samples.iter().try_for_each(|sample| {
            let rate = sample.rate.map(|rate| format!("{} per second", measured(Some(format!("{rate:.5e}").parse().unwrap_or(rate)), &self.unit)));
            write!(out, "\n    {}", joined(" · ", [format!("{} (age {:#})", sample.at, sample.age), measured(sample.value, &self.unit), rate.unwrap_or_default()]))
        })
    }
}

impl fmt::Display for QueueStatus {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&joined(" · ", [
            format!("{} {}", self.destination, self.signal),
            format!("{} pending ({} bytes), {} dropped, {} refused", self.pending, self.bytes, self.dropped, self.refused),
            named("oldest", self.oldest),
            named("attempted", self.attempted),
            named("available", self.available),
            self.failure.clone().unwrap_or_default(),
        ]))
    }
}

impl fmt::Display for RouteStatistics {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let service = &self.service;
        let route = [&service.namespace, &service.environment, &service.name].into_iter().flatten().chain([&self.kind]).chain(&self.method).chain(&self.route);
        let change = self.change.map(|LatencyChange { p50_ns, p95_ns, p99_ns, error_rate }| {
            format!("change {}, error rate {:+.2} percentage points", percentiles([p50_ns, p95_ns, p99_ns], Direction::ForceSign), 100.0 * error_rate)
        });
        let parts = [
            joined(" ", route.cloned()),
            named("deployment", service.deployment.as_ref()),
            named("version", service.version.as_ref()),
            self.latency.map_or_else(|| "no measured requests".to_owned(), timing),
            named("baseline", self.baseline.map(timing)),
            change.unwrap_or_default(),
        ];
        out.write_str(&joined(" · ", parts))
    }
}

// --- [PARTS]

fn joined(separator: &str, parts: impl IntoIterator<Item = String>) -> String { parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(separator) }

fn named(name: &str, value: Option<impl fmt::Display>) -> String { value.map_or_default(|value| format!("{name} {value}")) }

fn labelled(labels: &BTreeMap<String, Value>) -> String { joined(" ", labels.iter().map(|(key, value)| format!("{key}={value}"))) }

fn origin(resource: &BTreeMap<String, Value>) -> String {
    joined(
        " ",
        [SERVICE_NAMESPACE, DEPLOYMENT_ENVIRONMENT_NAME, SERVICE_NAME, SERVICE_INSTANCE_ID, HOST_NAME, DEPLOYMENT_ID].into_iter().filter_map(|key| resource.get(key)?.as_str()).map(str::to_owned),
    )
}

fn measured(value: Option<f64>, unit: &str) -> String {
    match (value, unit) {
        (None, _) => "no value".to_owned(),
        (Some(value), "" | "1") => value.to_string(),
        (Some(value), unit) => format!("{value} {}", unit.replace(['{', '}'], "")),
    }
}

fn timing(Latency { requests, failed, p50_ns, p95_ns, p99_ns }: Latency) -> String { format!("{failed} of {requests} requests failed · {}", percentiles([p50_ns, p95_ns, p99_ns], Direction::Auto)) }

fn percentiles(nanos: [impl Into<i128>; 3], direction: Direction) -> String {
    let [p50, p95, p99] = nanos.map(|held| elapsed(held.into(), direction));
    format!("p50 {p50}, p95 {p95}, p99 {p99}")
}

fn elapsed(nanos: i128, direction: Direction) -> String {
    let unit = 10_i128.pow(nanos.unsigned_abs().checked_ilog10().unwrap_or_default().saturating_sub(2));
    SpanPrinter::new().direction(direction).duration_to_string(&SignedDuration::from_nanos_i128((nanos + nanos.signum() * unit / 2) / unit * unit))
}
