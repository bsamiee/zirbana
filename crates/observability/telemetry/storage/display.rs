use core::fmt;

use jiff::SignedDuration;
use jiff::fmt::friendly::{Direction, SpanPrinter};
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_semantic_conventions::attribute::{DEPLOYMENT_ENVIRONMENT_NAME, HOST_NAME, SERVICE_INSTANCE_ID, SERVICE_NAME};
use serde_json::Value;

use super::errors::is_failed;
use super::{ErrorGroup, Latency, LatencyChange, Page, QueryResult, RouteStatistics, Sample, StoredBatch, StoredSeries};
use crate::metrics::{Point, Reading, points};
use crate::signals::{Batch, json, record_time, text, timestamp};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PAGES]

impl fmt::Display for QueryResult {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Batches(page) => write!(out, "{page}"),
            Self::Errors(page) => write!(out, "{page}"),
            Self::Series(page) => write!(out, "{page}"),
            Self::Services(page) => write!(out, "{page}"),
        }
    }
}

impl fmt::Display for Page<StoredBatch> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.table(out, |out, row| {
            writeln!(out, "  {} · {} · {}", row.sequence, row.received, row.batch.signal())?;
            match &row.batch {
                Batch::Logs(_) => row.batch.log_records().try_for_each(|(resource, log)| writeln!(out, "    {}{}{}", record_time(log, row.received), part(described(resource)), line(log))),
                Batch::Traces(_) => row.batch.spans().try_for_each(|(resource, span)| {
                    let at = timestamp(span.start_time_unix_nano).or_else(|| timestamp(span.end_time_unix_nano)).unwrap_or(row.received);
                    writeln!(out, "    {at}{}{}", part(described(resource)), operation(span))
                }),
                Batch::Metrics(_) => row.batch.metrics().try_for_each(|(resource, metric)| {
                    points(metric).try_for_each(|point| {
                        let at = timestamp(point.time_unix_nano).unwrap_or(row.received);
                        readings(point).try_for_each(|reading| writeln!(out, "    {at}{} · {reading}", part(described(resource))))
                    })
                }),
            }
        })
    }
}

impl fmt::Display for Page<ErrorGroup> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.table(out, |out, row| {
            let first = (row.first < row.last).then(|| fmt::from_fn(|text| write!(text, "first {}{}", row.first, part(row.first_deployment.as_ref().map(|name| format!("deployment {name}"))))));
            let trace = row.latest_trace.as_ref().map(|trace| format!("trace {trace}"));
            let message = row.exception.message.as_deref().map(Value::from);
            writeln!(out, "  {row}{}{}{}{}", part(message), part(origin(|key| row.resource.get(key)?.as_str())), part(first), part(trace))
        })
    }
}

impl fmt::Display for Page<StoredSeries> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.table(out, |out, row| {
            writeln!(out, "  {row}{}", part(origin(|key| row.resource.get(key)?.as_str())))?;
            row.samples.iter().try_for_each(|Sample { at, value, rate }| {
                let rate = rate.map(|rate| format!("{} per second", measured(Some(significant(rate)), &row.unit)));
                writeln!(out, "    {at} · {}{}", measured(*value, &row.unit), part(rate))
            })
        })
    }
}

impl fmt::Display for Page<RouteStatistics> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.table(out, |out, row| {
            let latency = |side: Option<Latency>| {
                fmt::from_fn(move |text| match side {
                    Some(Latency { requests, failed, p50_ns, p95_ns, p99_ns }) => {
                        let [p50, p95, p99] = [p50_ns, p95_ns, p99_ns].map(|nanos| elapsed(nanos.into(), Direction::Auto));
                        write!(text, "{failed} of {requests} requests failed · p50 {p50}, p95 {p95}, p99 {p99}")
                    }
                    None => text.write_str("no requests"),
                })
            };
            let names = [&row.service.namespace, &row.service.environment, &row.service.name].map(Option::as_ref).into_iter().chain([Some(&row.kind), row.method.as_ref(), row.route.as_ref()]);
            write!(out, " ")?;
            names.flatten().try_for_each(|name| write!(out, " {name}"))?;
            let [deployment, version] = [("deployment", &row.service.deployment), ("version", &row.service.version)].map(|(label, name)| part(name.as_ref().map(|name| format!("{label} {name}"))));
            write!(out, "{deployment}{version} · {}", latency(row.latency))?;
            (row.baseline.is_some() || row.latency.is_none()).then(|| write!(out, " · baseline {}", latency(row.baseline))).transpose()?;
            row.change.iter().try_for_each(|LatencyChange { p50_ns, p95_ns, p99_ns, error_rate }| {
                let [p50, p95, p99] = [p50_ns, p95_ns, p99_ns].map(|nanos| elapsed((*nanos).into(), Direction::ForceSign));
                write!(out, " · change p50 {p50}, p95 {p95}, p99 {p99}, error rate {:+.2} percentage points", 100.0 * error_rate)
            })?;
            writeln!(out)
        })
    }
}

impl<T> Page<T> {
    fn table(&self, out: &mut fmt::Formatter<'_>, row: impl Fn(&mut fmt::Formatter<'_>, &T) -> fmt::Result) -> fmt::Result {
        writeln!(out, "Records from {} to {}: {}", self.since, self.until, self.records.len())?;
        self.records.iter().try_for_each(|record| row(out, record))?;
        self.omitted.iter().try_for_each(|omitted| writeln!(out, "Records left out: {omitted}"))?;
        self.before.iter().try_for_each(|before| writeln!(out, "Earlier records lie before sequence {before}"))
    }
}

// --- [RECORDS]

fn line(log: &LogRecord) -> impl fmt::Display {
    let number = Some(log.severity_number()).filter(|number| *number != SeverityNumber::Unspecified);
    let severity = stated(&log.severity_text).or_else(|| number?.as_str_name().strip_prefix("SEVERITY_NUMBER_"));
    let body = log.body.as_ref().map(json);
    fmt::from_fn(move |out| write!(out, "{}{}{}{}{}", part(severity), part(stated(&log.event_name)), part(body.as_ref()), labelled(&log.attributes), part(trace(&log.trace_id))))
}

fn operation(span: &Span) -> impl fmt::Display {
    let took = timestamp(span.start_time_unix_nano).zip(timestamp(span.end_time_unix_nano)).filter(|(start, end)| start <= end);
    let took = took.map(|(start, end)| elapsed(end.duration_since(start).as_nanos(), Direction::Auto));
    let message = span.status.as_ref().and_then(|status| stated(&status.message)).map(Value::from);
    fmt::from_fn(move |out| write!(out, " · {}{}{}{}{}", span.name, part(took.as_ref()), part(is_failed(span).then_some("failed")), part(message.as_ref()), part(trace(&span.trace_id))))
}

fn readings(point: Point<'_>) -> impl Iterator<Item = impl fmt::Display> {
    point.readings().map(move |Reading { name, unit, quantile, value, .. }| {
        let quantile = quantile.map_or_default(|quantile| format!(" quantile={quantile}"));
        fmt::from_fn(move |out| write!(out, "{name}{}{quantile} · {}", labelled(point.attributes), measured(value, unit)))
    })
}

// --- [VALUES]

fn origin<'text>(read: impl Fn(&str) -> Option<&'text str>) -> Option<String> {
    let names = [DEPLOYMENT_ENVIRONMENT_NAME, SERVICE_NAME, SERVICE_INSTANCE_ID, HOST_NAME].into_iter().filter_map(read).collect::<Vec<_>>().join(" ");
    (!names.is_empty()).then_some(names)
}

fn described(resource: &[KeyValue]) -> Option<String> { origin(|key| text(resource, key)) }

fn labelled(attributes: &[KeyValue]) -> impl fmt::Display { fmt::from_fn(move |out| attributes.iter().try_for_each(|held| write!(out, " {}={}", held.key, held.value.as_ref().map_or_default(json)))) }

fn trace(id: &[u8]) -> Option<String> { id.iter().any(|byte| *byte != 0).then(|| format!("trace {}", hex::encode(id))) }

fn stated(name: &str) -> Option<&str> { Some(name).filter(|name| !name.is_empty()) }

fn part(held: Option<impl fmt::Display>) -> impl fmt::Display { fmt::from_fn(move |out| held.iter().try_for_each(|held| write!(out, " · {held}"))) }

fn measured(value: Option<f64>, unit: &str) -> impl fmt::Display {
    fmt::from_fn(move |out| match (value, unit) {
        (None, _) => out.write_str("no value"),
        (Some(value), "" | "1") => write!(out, "{value}"),
        (Some(value), unit) => write!(out, "{value} {}", unit.replace(['{', '}'], "")),
    })
}

fn significant(value: f64) -> f64 { format!("{value:.5e}").parse().unwrap_or(value) }

fn elapsed(nanos: i128, direction: Direction) -> String {
    let unit = 10_i128.pow(nanos.unsigned_abs().checked_ilog10().unwrap_or_default().saturating_sub(2));
    SpanPrinter::new().direction(direction).duration_to_string(&SignedDuration::from_nanos_i128((nanos + nanos.signum() * unit / 2) / unit * unit))
}
