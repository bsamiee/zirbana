use core::fmt;
use std::path::Path;

use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use zirbana_telemetry::Batch;
use zirbana_telemetry::exceptions::ErrorEvent;
use zirbana_telemetry::latency::RouteStatistics;
use zirbana_telemetry::logs::record_time;
use zirbana_telemetry::releases::ReleaseComparison;
use zirbana_telemetry::signals::timestamp;
use zirbana_telemetry::storage::{Page, Query, QueryKind, StoredBatch};

use super::{Failure, open_read_only};
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum QueryReport {
    Comparison(ReleaseComparison),
    Services(Page<RouteStatistics>),
    Errors(Page<ErrorEvent>),
    Signals(Page<StoredBatch>),
}

impl fmt::Display for QueryReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Comparison(report) => {
                writeln!(out, "{} routes compared", report.changes.len())?;
                report.changes.iter().try_for_each(|change| {
                    let route = change.route.endpoint.as_deref().unwrap_or_default();
                    match change.p95_delta_ns {
                        Some(delta) => writeln!(out, "  {route} · {:+#} p95 change", SignedDuration::from_nanos_i128(delta)),
                        None => writeln!(out, "  {route} · p95 change unavailable"),
                    }
                })
            }
            Self::Services(page) => table(out, page, |out, row| {
                writeln!(
                    out,
                    "  {} {} {} · {} requests, {} failed, {} p95",
                    row.route.identity.name.as_deref().unwrap_or_default(),
                    row.route.method.as_deref().unwrap_or_default(),
                    row.route.endpoint.as_deref().unwrap_or_default(),
                    row.requests,
                    row.failed,
                    elapsed(core::time::Duration::from_nanos(row.p95_ns)),
                )
            }),
            Self::Errors(page) => table(out, page, |out, row| writeln!(out, "  {row}")),
            Self::Signals(page) => table(out, page, |out, row| {
                writeln!(out, "  {} · {} · {}", row.sequence, row.received, row.batch.signal())?;
                match &row.batch {
                    Batch::Logs(_) => row.batch.logs().try_for_each(|(_, log)| {
                        let body = serde_json::to_string(&log.body).map_err(|_| fmt::Error)?;
                        writeln!(out, "    {} · {} · {body}", record_time(log, row.received), log.severity_text)
                    }),
                    Batch::Traces(_) => row.batch.spans().try_for_each(|(_, span)| {
                        let began = timestamp(span.start_time_unix_nano).unwrap_or(row.received);
                        let duration = core::time::Duration::from_nanos(span.end_time_unix_nano.saturating_sub(span.start_time_unix_nano));
                        writeln!(out, "    {began} · {} · {}", span.name, elapsed(duration))
                    }),
                    Batch::Metrics(request) => request
                        .resource_metrics
                        .iter()
                        .flat_map(|resource| &resource.scope_metrics)
                        .flat_map(|scope| &scope.metrics)
                        .try_for_each(|metric| writeln!(out, "    {} · {}", metric.name, metric.unit)),
                }
            }),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn search(file: &Path, kind: QueryKind, query: Query, baseline: Option<String>, now: Timestamp) -> Result<QueryReport, DeploymentError> {
    let history = open_read_only(file).await?;
    match (baseline, kind) {
        (Some(deployment), _) => {
            let earlier = Query { deployment: Some(deployment), ..query.clone() };
            match tokio::join!(history.latencies(&query, now), history.latencies(&earlier, now)) {
                (Ok(current), Ok(before)) => Ok(QueryReport::Comparison(current.compare(before))),
                (current, before) =>
                    Err(DeploymentError::all([current.err(), before.err()].into_iter().flatten().map(|error| Failure::from(error).into())).err().unwrap_or(DeploymentError::Unresolved("comparisons"))),
            }
        }
        (None, QueryKind::Services) => Ok(QueryReport::Services(history.latencies(&query, now).await.map_err(Failure::from)?)),
        (None, QueryKind::Errors) => Ok(QueryReport::Errors(history.errors(&query, now).await.map_err(Failure::from)?)),
        (None, QueryKind::All | QueryKind::Logs | QueryKind::Metrics | QueryKind::Traces) => Ok(QueryReport::Signals(history.batches(&query, kind.signals(), now).await.map_err(Failure::from)?)),
    }
}

fn elapsed(duration: core::time::Duration) -> impl fmt::Display { fmt::from_fn(move |out| write!(out, "{:#}", SignedDuration::try_from(duration).map_err(|_| fmt::Error)?)) }

fn table<T>(out: &mut fmt::Formatter<'_>, page: &Page<T>, row: impl Fn(&mut fmt::Formatter<'_>, &T) -> fmt::Result) -> fmt::Result {
    writeln!(out, "{} records from {} to {}", page.records.len(), page.since, page.until)?;
    page.records.iter().try_for_each(|record| row(out, record))?;
    (page.omitted > 0).then(|| writeln!(out, "{} additional records omitted", page.omitted)).transpose()?;
    page.before.map_or(Ok(()), |before| writeln!(out, "Earlier records: --before {before}"))
}
