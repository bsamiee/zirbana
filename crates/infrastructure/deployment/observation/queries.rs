use core::fmt;
use std::path::Path;

use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use zirbana_telemetry::metrics::{Reading, points};
use zirbana_telemetry::signals::{record_time, timestamp};
use zirbana_telemetry::storage::{Latency, Page, Query, QueryKind, QueryResult, Sample};
use zirbana_telemetry::{Batch, TelemetryStore};

use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct QueryReport(QueryResult);

impl fmt::Display for QueryReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            QueryResult::Comparison(page) => table(out, page, |out, row| {
                let latency = |side: Option<Latency>| {
                    fmt::from_fn(move |text| match side {
                        Some(side) => write!(text, "{} of {} requests failed · {}", side.failed, side.requests, percentiles(side)),
                        None => text.write_str("no requests"),
                    })
                };
                write!(
                    out,
                    "  {} {} {} · {}, baseline {}",
                    row.route.identity.name.as_deref().unwrap_or_default(),
                    row.route.method.as_deref().unwrap_or_default(),
                    row.route.endpoint.as_deref().unwrap_or_default(),
                    latency(row.current),
                    latency(row.baseline),
                )?;
                row.change.iter().try_for_each(|change| {
                    write!(
                        out,
                        " · p50 change {}, p95 change {}, p99 change {} · error rate change {:+.2} points",
                        elapsed(change.p50_ns),
                        elapsed(change.p95_ns),
                        elapsed(change.p99_ns),
                        100.0 * change.error_rate
                    )
                })?;
                writeln!(out)
            }),
            QueryResult::Services(page) => table(out, page, |out, row| {
                writeln!(
                    out,
                    "  {} {} {} · {} of {} requests failed · {}",
                    row.route.identity.name.as_deref().unwrap_or_default(),
                    row.route.method.as_deref().unwrap_or_default(),
                    row.route.endpoint.as_deref().unwrap_or_default(),
                    row.latency.failed,
                    row.latency.requests,
                    percentiles(row.latency),
                )
            }),
            QueryResult::Errors(page) => table(out, page, |out, row| writeln!(out, "  {row}")),
            QueryResult::Series(page) => table(out, page, |out, row| {
                let service = row.resource.get("service.name").and_then(serde_json::Value::as_str).unwrap_or_default();
                writeln!(out, "  {service} {row}")?;
                row.samples.iter().try_for_each(|Sample { at, value, rate }| {
                    write!(out, "    {at} · {} {}", number(*value), row.unit)?;
                    rate.iter().try_for_each(|rate| write!(out, " · {rate:.3} per second"))?;
                    writeln!(out)
                })
            }),
            QueryResult::Batches(page) => table(out, page, |out, row| {
                writeln!(out, "  {} · {} · {}", row.sequence, row.received, row.batch.signal())?;
                match &row.batch {
                    Batch::Logs(_) => row.batch.log_records().try_for_each(|(_, log)| {
                        let body = serde_json::to_string(&log.body).map_err(|_| fmt::Error)?;
                        writeln!(out, "    {} · {} · {body}", record_time(log, row.received), log.severity_text)
                    }),
                    Batch::Traces(_) => row.batch.spans().try_for_each(|(_, span)| {
                        let began = timestamp(span.start_time_unix_nano).unwrap_or(row.received);
                        writeln!(out, "    {began} · {} · {}", span.name, elapsed(span.end_time_unix_nano.saturating_sub(span.start_time_unix_nano)))
                    }),
                    Batch::Metrics(_) => row.batch.metrics().try_for_each(|(_, metric)| {
                        points(metric).into_iter().try_for_each(|point| {
                            let at = timestamp(point.time_unix_nano).unwrap_or(row.received);
                            point.readings.iter().try_for_each(|Reading { name, unit, value, .. }| writeln!(out, "    {at} · {name} · {} {unit}", number(*value)))
                        })
                    }),
                }
            }),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn search(file: &Path, kind: QueryKind, query: &Query, now: Timestamp) -> Result<QueryReport, DeploymentError> {
    let kind = match (kind, &query.baseline) {
        (QueryKind::All, Some(_)) => QueryKind::Services,
        _ => kind,
    };
    let store = TelemetryStore::open_read_only(file).await?;
    Ok(QueryReport(store.search(kind, query, now).await?))
}

fn number(value: Option<f64>) -> impl fmt::Display {
    fmt::from_fn(move |out| match value {
        Some(value) => write!(out, "{value}"),
        None => out.write_str("no value"),
    })
}

fn elapsed(nanos: impl Into<i128>) -> impl fmt::Display {
    let duration = SignedDuration::from_nanos_i128(nanos.into());
    fmt::from_fn(move |out| write!(out, "{duration:#}"))
}

fn percentiles(latency: Latency) -> impl fmt::Display { fmt::from_fn(move |out| write!(out, "p50 {}, p95 {}, p99 {}", elapsed(latency.p50_ns), elapsed(latency.p95_ns), elapsed(latency.p99_ns))) }

fn table<T>(out: &mut fmt::Formatter<'_>, page: &Page<T>, row: impl Fn(&mut fmt::Formatter<'_>, &T) -> fmt::Result) -> fmt::Result {
    writeln!(out, "{} records from {} to {}", page.records.len(), page.since, page.until)?;
    page.records.iter().try_for_each(|record| row(out, record))?;
    page.omitted.iter().try_for_each(|omitted| writeln!(out, "{omitted} additional records omitted"))?;
    page.before.map_or(Ok(()), |before| writeln!(out, "Earlier records: --before {before}"))
}
