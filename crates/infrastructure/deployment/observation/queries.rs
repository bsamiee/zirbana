use core::fmt;
use std::path::Path;

use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use zirbana_telemetry::Batch;
use zirbana_telemetry::signals::{record_time, timestamp};
use zirbana_telemetry::storage::{Latency, Page, Query, QueryKind, QueryResult};

use super::{Failure, open_read_only};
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
                    Batch::Metrics(_) => row.batch.metrics().try_for_each(|(_, metric)| writeln!(out, "    {} · {}", metric.name, metric.unit)),
                }
            }),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn search(file: &Path, kind: QueryKind, query: Query, baseline: Option<String>, now: Timestamp) -> Result<QueryReport, DeploymentError> {
    let kind = match (kind, &baseline) {
        (QueryKind::All, Some(_)) => QueryKind::Services,
        _ => kind,
    };
    Ok(QueryReport(open_read_only(file).await?.search(kind, &query, baseline, now).await.map_err(Failure::from)?))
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
