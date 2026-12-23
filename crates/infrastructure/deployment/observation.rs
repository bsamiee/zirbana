use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use jiff::Timestamp;
use url::Url;
use zirbana::host::paths::{Directory, EngineHome, Location};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana_monitoring::objectives::AlertRule;
use zirbana_monitoring::objectives::ObjectiveError;
use zirbana_monitoring::probes::ProbeError;
use zirbana_monitoring::{MonitoringStore, ServiceLevelObjective};
use zirbana_telemetry::TelemetryStore;
use zirbana_telemetry::export::{Delivery, DeliveryError};
use zirbana_telemetry::storage::{Retention, StoreError};

use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::metrics::{Collection, CollectionError};
use crate::plan::Target;
use crate::requests::ProbeArguments;

pub mod availability;
pub mod cost;
pub mod queries;
pub mod release;
pub mod telemetry;

pub const HISTORY: &str = "ZIRBANA_OBSERVATIONS";

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    #[error(transparent)]
    Telemetry(#[from] StoreError),
    #[error(transparent)]
    Monitoring(#[from] zirbana_monitoring::storage::StoreError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("a named environment is required for deployment observation")]
    Environment,
    #[error(transparent)]
    Probe(#[from] ProbeError),
    #[error(transparent)]
    Objective(#[from] ObjectiveError),
    #[error("objective end {through} is later than its evaluation at {evaluated_at}")]
    Period { through: Timestamp, evaluated_at: Timestamp },
    #[error("the endpoint did not meet its HTTP availability expectation")]
    ProbeUnavailable,
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error("encode objective notification")]
    NotificationPayload(#[from] serde_json::Error),
    #[error("the availability webhook returned HTTP {0}")]
    Webhook(reqwest::StatusCode),
    #[error(transparent)]
    Export(#[from] DeliveryError),
    #[error("some release batches failed to reach observation history or the collector")]
    PartialRelease,
}

#[must_use]
pub fn history_file(home: &Path) -> PathBuf { EngineHome::User(home).path(Location::Directory(Directory::Store)).join("observations.sqlite3") }

pub async fn open(path: &Path, retention: Retention) -> Result<TelemetryStore, Failure> {
    if let Some(directory) = path.parent().filter(|directory| !directory.as_os_str().is_empty()) {
        fs_err::tokio::create_dir_all(directory).await?;
    }
    Ok(TelemetryStore::open(path, retention).await?)
}

pub async fn open_read_only(path: &Path) -> Result<TelemetryStore, Failure> { Ok(TelemetryStore::open_read_only(path).await?) }

pub async fn open_checks(history: &Path) -> Result<MonitoringStore, Failure> { Ok(MonitoringStore::open(&checks_file(history)).await?) }

pub async fn open_checks_read_only(history: &Path) -> Result<MonitoringStore, Failure> { Ok(MonitoringStore::open_read_only(&checks_file(history)).await?) }

fn checks_file(history: &Path) -> PathBuf { history.with_extension("checks.sqlite3") }

#[must_use]
pub const fn retention() -> Retention { const { Retention { age: Duration::from_hours(168), batches: NonZero::new(20_000).unwrap(), bytes: NonZero::new(512 * 1024 * 1024).unwrap() } } }

// --- [REPORTS]

#[must_use]
pub fn history_path(host: &Host, stated: Option<PathBuf>) -> PathBuf {
    stated.or_else(|| std::env::var_os(HISTORY).map(PathBuf::from)).map_or_else(|| history_file(&host.home), |path| host.root.join(path))
}

pub async fn objective<'identity>(
    checks: &MonitoringStore,
    identity: &'identity ProbeArguments,
    target: f64,
    window: zirbana::quantities::Duration,
    until: Option<Timestamp>,
    rules: &[AlertRule],
) -> Result<availability::Report<'identity>, Failure> {
    let objective = ServiceLevelObjective::new(target, window.into(), identity.every.into(), rules.iter().copied())?;
    let now = Timestamp::now();
    availability::objective(checks, identity.identity(), &objective, until.unwrap_or(now), now).await
}

pub async fn notify(checks: &MonitoringStore, endpoint: Url, timeout: Duration, rules: Vec<AlertRule>, report: &availability::Report<'_>) -> Result<(), DeploymentError> {
    let outcomes = futures::future::join_all(rules.into_iter().map(|rule| availability::notify(checks, endpoint.clone(), timeout, rule, report))).await;
    DeploymentError::all(outcomes.into_iter().filter_map(Result::err).map(DeploymentError::from))
}

pub async fn import_releases<'document>(
    run: &mut Run,
    history: &TelemetryStore,
    otlp: bool,
    document: &'document Document,
    environment: &Name,
    host: &Host,
) -> Result<release::Import<'document>, DeploymentError> {
    let target = Target::Named(environment.clone());
    let fallback = target.environment(document)?.and_then(|named| named.telemetry.as_ref()).or(document.telemetry.as_ref());
    let exporter = otlp.then(|| telemetry::exporter(fallback)).transpose().map_err(Failure::from)?;
    run.bounded(async || release::import(history, exporter.as_ref(), document, &target, host).await).await
}

pub async fn publish(run: &mut Run, report: &Collection, document: &Document, target: &Target, retained: Option<(PathBuf, Retention)>, otlp: bool) -> Result<(), DeploymentError> {
    if retained.is_none() && !otlp {
        return Ok(());
    }
    let batch = report.batch();
    let received = Timestamp::now();
    run.bounded(async || {
        let storing = OptionFuture::from(retained.map(async |(file, limits)| open(&file, limits).await?.record(&batch, received, None).await.map(drop).map_err(Failure::from)));
        let exporting = OptionFuture::from(otlp.then(async || {
            let settings = target.environment(document)?.and_then(|environment| environment.telemetry.as_ref()).or(document.telemetry.as_ref());
            match telemetry::exporter(settings).map_err(CollectionError::from)?.send(&batch).await.map_err(CollectionError::from)? {
                Delivery::Accepted { warning } => {
                    warning.into_iter().for_each(|warning| tracing::warn!(%warning, "OTLP receiver accepted metrics with a warning"));
                    Ok(())
                }
                Delivery::Rejected { records, reason } => Err(DeploymentError::from(CollectionError::Rejected { points: records, message: reason })),
            }
        }));
        let (stored, exported) = tokio::join!(storing, exporting);
        DeploymentError::all(stored.and_then(Result::err).map(DeploymentError::from).into_iter().chain(exported.and_then(Result::err)))
    })
    .await
}
