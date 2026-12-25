use core::num::NonZero;
use std::env;
use std::path::PathBuf;

use futures::future::OptionFuture;
use http::{HeaderMap, HeaderName, HeaderValue};
use jiff::Timestamp;
use opentelemetry::KeyValue;
use zirbana::app::App;
use zirbana::app::source::{Base, Source};
use zirbana::environment::Environment;
use zirbana::errors::{Site, Subject};
use zirbana::names::{Endpoint, Name, VariableName};
use zirbana::project::Document;
use zirbana::quantities::Size;
use zirbana::reference::LOCAL;
use zirbana::telemetry::Telemetry;
use zirbana_telemetry::export::{Destination, Destinations};
use zirbana_telemetry::signals::resource_attributes;
use zirbana_telemetry::storage::{Export, ExportFailure};
use zirbana_telemetry::{OtlpExporter, Protocol, ServiceIdentity, Signal, TelemetryStore};

use crate::DeploymentError;
use crate::accounts::credentials::Secret;
use crate::accounts::requirements::unset;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Host, Run};
use crate::metrics::Collection;
use crate::plan::Target;

// --- [MODULES] -------------------------------------------------------------------------

pub mod cost;
pub mod release;

// --- [VALUES] --------------------------------------------------------------------------

pub const HISTORY: &str = "ZIRBANA_OBSERVATIONS";
pub(crate) const APPLICATION: &str = "zirbana.application";
pub(crate) const EXPORT_PREFIX: &str = "OTEL_EXPORTER_OTLP_";
pub(crate) const RESOURCE_ATTRIBUTES: &str = "OTEL_RESOURCE_ATTRIBUTES";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn history_path(host: &Host, stated: Option<PathBuf>) -> PathBuf {
    let shared = || EngineHome::User(&host.home).path(Location::Directory(Directory::Store)).join("observations.sqlite3");
    stated.or_else(|| env::var_os(HISTORY).map(PathBuf::from)).map_or_else(shared, |path| host.root.join(path))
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
        let exported = OptionFuture::from(otlp.then(|| deliver(store, document, Some(named), &destination))).await.transpose()?;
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
            let Export { failures, refused, .. } = deliver(&store, document, target.environment(document)?, &destination).await?;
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

pub(crate) fn settings<'document>(document: &'document Document, environment: Option<&'document Environment>) -> Option<&'document Telemetry> {
    environment.and_then(|named| named.telemetry.as_ref()).or(document.telemetry.as_ref())
}

async fn deliver(store: &TelemetryStore, document: &Document, environment: Option<&Environment>, destination: &str) -> Result<Export, DeploymentError> {
    let exporter = OtlpExporter::new(&destinations(document, environment, |secret| env::var(secret.as_ref()).ok())?, env::vars_os())?;
    let export = store.deliver(&exporter, destination, Timestamp::now()).await?;
    export.warnings.iter().for_each(|warning| tracing::warn!(%warning, "OTLP receiver accepted telemetry with a warning"));
    Ok(export)
}

pub(crate) fn destinations(document: &Document, environment: Option<&Environment>, secret: impl Fn(&VariableName) -> Option<String>) -> Result<Destinations, DeploymentError> {
    let destination = |url: &Endpoint, protocol: Option<Protocol>| Destination { endpoint: url.as_ref().clone(), protocol };
    let bytes = |limit: Option<Size>, default| limit.map_or(default, |Size(size)| NonZero::<usize>::try_from(size).unwrap_or(NonZero::<usize>::MAX));
    let defaults = Destinations::default();
    let stated = settings(document, environment).map(|Telemetry { endpoint, protocol, metrics, logs, traces, headers, request, response }| {
        let signals = [(Signal::Metrics, metrics), (Signal::Logs, logs), (Signal::Traces, traces)];
        let headers = headers.iter().map(|(name, held)| {
            let unsent = || Site::from(Subject::Backend).refuse(format!("{held} holds text that no `{name}` header carries"));
            let mut value = HeaderValue::try_from(secret(held).ok_or_else(|| unset(&Secret::Named(held.clone()), Subject::Backend))?).map_err(|_| unsent())?;
            value.set_sensitive(true);
            Ok::<_, DeploymentError>((HeaderName::try_from(name.as_ref()).map_err(|_| unsent())?, value))
        });
        Ok::<_, DeploymentError>(Destinations {
            base: Some(destination(endpoint, *protocol)),
            signals: signals.into_iter().filter_map(|(signal, target)| target.as_ref().map(|export| (signal, destination(&export.endpoint, export.protocol)))).collect(),
            headers: headers.collect::<Result<HeaderMap, _>>()?,
            request_bytes: bytes(*request, defaults.request_bytes),
            response_bytes: bytes(*response, defaults.response_bytes),
            ..defaults
        })
    });
    Ok(stated.transpose()?.unwrap_or_default())
}

pub(crate) fn identity(document: &Document, environment: Option<&Environment>, app: &App) -> ServiceIdentity {
    ServiceIdentity::new(document.backend.as_ref(), environment.map_or(LOCAL, |named| named.id.name().as_ref()), app.id.name().as_ref())
}

#[must_use]
pub fn instrumentation(service: &ServiceIdentity, process: Option<&str>, destinations: &Destinations, source: &Source) -> Vec<(String, String)> {
    let runtime = match source {
        Source::Base(Base::Node(_)) => Some(("OTEL_NODE_RESOURCE_DETECTORS", "host,os,process,env".to_owned())),
        Source::Base(Base::Python(_)) => Some(("OTEL_PYTHON_LOG_CORRELATION", "true".to_owned())),
        Source::Base(Base::Rust(_) | Base::Dotnet(_)) | Source::Files(_) | Source::Image(_) => None,
    };
    let name = service.name.clone().map(|name| ("OTEL_SERVICE_NAME", name));
    let attributes = resource_attributes(service.attributes().chain(process.map(|process| KeyValue::new(APPLICATION, process.to_owned()))));
    let own = name.into_iter().chain([(RESOURCE_ATTRIBUTES, attributes)]).chain(runtime);
    own.map(|(variable, value)| (variable.to_owned(), value)).chain(destinations.variables()).collect()
}
