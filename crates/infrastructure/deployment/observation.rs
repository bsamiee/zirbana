use core::num::NonZero;
use std::env;
use std::path::PathBuf;

use futures::future::OptionFuture;
use http::{HeaderMap, HeaderName, HeaderValue};
use jiff::Timestamp;
use opentelemetry::KeyValue;
use secrecy::ExposeSecret;
use zirbana::app::App;
use zirbana::app::source::{Base, Source};
use zirbana::environment::Environment;
use zirbana::errors::{Site, Subject};
use zirbana::names::{Endpoint, Name, VariableName};
use zirbana::project::Document;
use zirbana::quantities::Size;
use zirbana::reference::{LOCAL, ProcessReference};
use zirbana::telemetry::Telemetry;
use zirbana_telemetry::export::{Destination, Destinations};
use zirbana_telemetry::signals::resource_attributes;
use zirbana_telemetry::storage::{Export, ExportFailure};
use zirbana_telemetry::{OtlpExporter, Protocol, ServiceIdentity, Signal, TelemetryStore};

use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::accounts::credentials::Secret;
use crate::accounts::requirements::unset;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Host, Run};
use crate::metrics::Collection;
use crate::plan::Target;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod collection;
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
        let exported = OptionFuture::from(otlp.then(|| deliver(store, document, Some(named), host, &destination))).await.transpose()?;
        Ok(release::Import { exported, ..imported })
    })
    .await
}

pub async fn publish(run: &Run, report: &Collection, document: &Document, target: &Target, host: &Host, file: PathBuf, otlp: bool) -> Result<(), DeploymentError> {
    run.bounded(async || {
        let store = TelemetryStore::new(&file);
        let destination = report.subject();
        let received = Timestamp::now();
        let outgoing = otlp.then_some(destination.as_str());
        let retained = report.retain(&store, received, outgoing.as_slice()).await;
        let exported = async {
            let Export { failures, refused, pending, .. } = deliver(&store, document, target.environment(document)?, host, &destination).await?;
            let failures = failures.into_iter().map(|ExportFailure { signal, error }| DeploymentError::from(error).during(format!("export {signal} to {destination}"))).chain(
                refused.into_iter().map(|batch| DeploymentError::Reported(format!("{destination} refused {} records of {} batch {}: {}", batch.records, batch.signal, batch.sequence, batch.reason))),
            );
            DeploymentError::all(failures)?;
            (pending == 0).then_some(()).ok_or_else(|| DeploymentError::Reported(format!("{pending} telemetry batches still await export to {destination}")))
        };
        let exported = OptionFuture::from(otlp.then_some(exported)).await.transpose();
        crate::errors::both(retained, exported).map(drop)
    })
    .await
}

pub(crate) fn settings<'document>(document: &'document Document, environment: Option<&'document Environment>) -> Option<&'document Telemetry> {
    environment.and_then(|named| named.telemetry.as_ref()).or(document.telemetry.as_ref())
}

async fn deliver(store: &TelemetryStore, document: &Document, environment: Option<&Environment>, host: &Host, destination: &str) -> Result<Export, DeploymentError> {
    let options = match (environment.and_then(collection::destination), settings(document, environment)) {
        (Some(receiver), _) => receiver,
        (None, Some(stated)) => {
            let held = Secrets::application_if(document, environment, host, !stated.headers.is_empty()).await?;
            resolve(stated, |secret| held.names.get(secret.as_ref()).map(|value| value.expose_secret().to_owned()))?
        }
        (None, None) => Destinations::default(),
    };
    let exporter = OtlpExporter::new(&options, env::vars_os())?;
    let export = store.deliver(&exporter, destination, Timestamp::now()).await?;
    export.warnings.iter().for_each(|warning| tracing::warn!(%warning, "OTLP receiver accepted telemetry with a warning"));
    Ok(export)
}

pub(crate) fn destinations(document: &Document, environment: Option<&Environment>, secret: impl Fn(&VariableName) -> Option<String>) -> Result<Destinations, DeploymentError> {
    settings(document, environment).map(|stated| resolve(stated, secret)).transpose().map(Option::unwrap_or_default)
}

fn resolve(stated: &Telemetry, secret: impl Fn(&VariableName) -> Option<String>) -> Result<Destinations, DeploymentError> {
    let destination = |url: &Endpoint, protocol: Option<Protocol>| Destination { endpoint: url.as_ref().clone(), protocol };
    let bytes = |limit: Option<Size>, default| limit.map_or(default, |Size(size)| NonZero::<usize>::try_from(size).unwrap_or(NonZero::<usize>::MAX));
    let defaults = Destinations::default();
    let Telemetry { endpoint, protocol, metrics, logs, traces, headers, request, response } = stated;
    let signals = [(Signal::Metrics, metrics), (Signal::Logs, logs), (Signal::Traces, traces)];
    let headers = headers.iter().map(|(name, held)| {
        let unsent = || Site::from(Subject::Backend).refuse(format!("{held} holds text that no `{name}` header carries"));
        let mut value = HeaderValue::try_from(secret(held).ok_or_else(|| unset(&Secret::Named(held.clone()), Subject::Backend))?).map_err(|_| unsent())?;
        value.set_sensitive(true);
        Ok::<_, DeploymentError>((HeaderName::try_from(name.as_ref()).map_err(|_| unsent())?, value))
    });
    Ok(Destinations {
        base: Some(destination(endpoint, *protocol)),
        signals: signals.into_iter().filter_map(|(signal, target)| target.as_ref().map(|export| (signal, destination(&export.endpoint, export.protocol)))).collect(),
        headers: headers.collect::<Result<HeaderMap, _>>()?,
        request_bytes: bytes(*request, defaults.request_bytes),
        response_bytes: bytes(*response, defaults.response_bytes),
        ..defaults
    })
}

pub(crate) fn identity(document: &Document, environment: Option<&Environment>, app: &App) -> ServiceIdentity {
    ServiceIdentity::new(document.backend.as_ref(), environment.map_or(LOCAL, |named| named.id.name().as_ref()), app.id.name().as_ref())
}

pub(crate) fn workload(machine: &ServiceIdentity, process: Option<&ProcessReference>, labelled: Option<&str>, native: Option<&str>, release: Option<&str>) -> ServiceIdentity {
    let workload = labelled.map(|name| name.strip_prefix("container:").unwrap_or(name));
    let name = process.map(|process| process.app.name().as_ref()).or(workload).or(native);
    let deployment = release.map(str::to_owned);
    ServiceIdentity { name: name.map(str::to_owned), instance: labelled.or(native).map(str::to_owned), version: deployment.clone(), deployment, ..machine.clone() }
}

#[must_use]
pub fn instrumentation(service: &ServiceIdentity, process: Option<&str>, destinations: &Destinations, source: &Source) -> Vec<(String, String)> {
    let runtime = match source {
        Source::Base(Base::Node(_)) => Some(("OTEL_NODE_RESOURCE_DETECTORS", "host,os,process,env".to_owned())),
        Source::Base(Base::Python(_)) => Some(("OTEL_PYTHON_LOG_CORRELATION", "true".to_owned())),
        Source::Base(Base::Rust(_) | Base::Dotnet(_)) | Source::Files(_) | Source::Dockerfile(_) | Source::Image(_) => None,
    };
    let name = service.name.clone().map(|name| ("OTEL_SERVICE_NAME", name));
    let attributes = resource_attributes(service.attributes().chain(process.map(|process| KeyValue::new(APPLICATION, process.to_owned()))));
    let own = name.into_iter().chain([(RESOURCE_ATTRIBUTES, attributes)]).chain(runtime);
    own.map(|(variable, value)| (variable.to_owned(), value)).chain(destinations.variables()).collect()
}
