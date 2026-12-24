use std::path::PathBuf;

use jiff::Timestamp;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::telemetry::Telemetry;
use zirbana_telemetry::TelemetryStore;
use zirbana_telemetry::storage::{Export, ExportFailure};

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

#[must_use]
pub fn history_path(host: &Host, stated: Option<PathBuf>) -> PathBuf {
    let shared = || EngineHome::User(&host.home).path(Location::Directory(Directory::Store)).join("observations.sqlite3");
    stated.or_else(|| std::env::var_os(HISTORY).map(PathBuf::from)).map_or_else(shared, |path| host.root.join(path))
}

pub async fn import_releases<'document>(
    run: &Run,
    store: &TelemetryStore,
    otlp: bool,
    document: &'document Document,
    environment: &Name,
    host: &Host,
) -> Result<release::Import<'document>, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let destination = format!("{}/{environment}", document.backend);
    run.bounded(async || {
        let imported = release::import(run, store, otlp.then_some(destination.as_str()), document, named, host).await?;
        let exported = if otlp { Some(deliver(store, named.telemetry.as_ref().or(document.telemetry.as_ref()), &destination).await?) } else { None };
        Ok(release::Import { exported, ..imported })
    })
    .await
}

pub async fn publish(run: &Run, report: &Collection, document: &Document, target: &Target, file: PathBuf, otlp: bool) -> Result<(), DeploymentError> {
    run.bounded(async || {
        let store = TelemetryStore::new(&file);
        let destination = report.subject();
        store.record(&report.batch(), Timestamp::now(), None, otlp.then_some(destination.as_str()).as_slice()).await?;
        if otlp {
            let Export { failures, refused, .. } =
                deliver(&store, target.environment(document)?.and_then(|environment| environment.telemetry.as_ref()).or(document.telemetry.as_ref()), &destination).await?;
            let failures = failures
                .into_iter()
                .map(|ExportFailure { error, .. }| error.into())
                .chain(refused.into_iter().map(|batch| DeploymentError::Reported(format!("the collector refused {} records of {}: {}", batch.records, batch.signal, batch.reason))));
            DeploymentError::all(failures)?;
        }
        Ok(())
    })
    .await
}

async fn deliver(store: &TelemetryStore, settings: Option<&Telemetry>, destination: &str) -> Result<Export, DeploymentError> {
    let export = store.deliver(&telemetry::exporter(settings)?, destination).await?;
    export.warnings.iter().for_each(|warning| tracing::warn!(%warning, "OTLP receiver accepted telemetry with a warning"));
    Ok(export)
}
