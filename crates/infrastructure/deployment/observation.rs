use std::path::PathBuf;

use jiff::Timestamp;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana_monitoring::InvalidSetting;
use zirbana_monitoring::alerts::AlertIdentity;
use zirbana_monitoring::storage::WebhookError;
use zirbana_telemetry::TelemetryStore;
use zirbana_telemetry::export::DeliveryError;
use zirbana_telemetry::storage::{Export, ExportFailure, RefusedBatch, StoreError};

use crate::DeploymentError;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Host, Run};
use crate::metrics::Collection;
use crate::plan::Target;

pub mod cost;
pub mod queries;
pub mod release;
pub mod telemetry;

pub const HISTORY: &str = "ZIRBANA_OBSERVATIONS";

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("a named environment is required for deployment observation")]
    Environment,
    #[error(transparent)]
    Setting(#[from] InvalidSetting),
    #[error("the endpoint did not answer as the probe expects")]
    ProbeUnavailable,
    #[error("deliver the {} alert", alert.rule)]
    Notification { alert: AlertIdentity, source: WebhookError },
    #[error(transparent)]
    Export(#[from] DeliveryError),
    #[error("the collector refused {} records of {}: {}", _0.records, _0.signal, _0.reason)]
    Refused(RefusedBatch),
    #[error("{0} batches expired before the collector accepted them")]
    Lost(u64),
    #[error("the collector has yet to accept every batch")]
    PartialExport,
}

#[must_use]
pub fn history_path(host: &Host, stated: Option<PathBuf>) -> PathBuf {
    let shared = || EngineHome::User(&host.home).path(Location::Directory(Directory::Store)).join("observations.sqlite3");
    stated.or_else(|| std::env::var_os(HISTORY).map(PathBuf::from)).map_or_else(shared, |path| host.root.join(path))
}

pub async fn import_releases<'document>(
    run: &mut Run,
    store: &TelemetryStore,
    otlp: bool,
    document: &'document Document,
    environment: &Name,
    host: &Host,
) -> Result<release::Import<'document>, DeploymentError> {
    let target = Target::Named(environment.clone());
    let destination = format!("{}/{environment}", document.backend);
    run.bounded(async || {
        let imported = release::import(store, otlp.then_some(destination.as_str()), document, &target, host).await?;
        let exported = if otlp { Some(deliver(store, document, &target, &destination).await?) } else { None };
        Ok(release::Import { exported, ..imported })
    })
    .await
}

pub async fn publish(run: &mut Run, report: &Collection, document: &Document, target: &Target, file: PathBuf, otlp: bool) -> Result<(), DeploymentError> {
    run.bounded(async || {
        let store = TelemetryStore::open(&file).await?;
        let destination = report.subject();
        store.record(&report.batch(), Timestamp::now(), None, otlp.then_some(destination.as_str()).as_slice()).await?;
        if otlp {
            let Export { failures, refused, lost, .. } = deliver(&store, document, target, &destination).await?;
            let failures = failures.into_iter().map(|ExportFailure { error, .. }| error.into()).chain(refused.into_iter().map(Failure::Refused)).chain((lost > 0).then_some(Failure::Lost(lost)));
            DeploymentError::all(failures.map(DeploymentError::from))?;
        }
        Ok(())
    })
    .await
}

async fn deliver(store: &TelemetryStore, document: &Document, target: &Target, destination: &str) -> Result<Export, DeploymentError> {
    let settings = target.environment(document)?.and_then(|environment| environment.telemetry.as_ref()).or(document.telemetry.as_ref());
    let export = store.deliver(&telemetry::exporter(settings)?, destination).await?;
    export.warnings.iter().for_each(|warning| tracing::warn!(%warning, "OTLP receiver accepted telemetry with a warning"));
    Ok(export)
}
