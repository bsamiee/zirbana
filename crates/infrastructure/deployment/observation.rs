use core::fmt::Display;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::env;
use std::path::PathBuf;

use http::{HeaderMap, HeaderName, HeaderValue};
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use secrecy::{ExposeSecret, SecretString};
use strum::VariantArray;
use url::Url;
use zirbana::app::source::{Base, Source};
use zirbana::environment::Environment;
use zirbana::errors::{Site, Subject};
use zirbana::names::{Endpoint, Name, VariableName};
use zirbana::project::Document;
use zirbana::quantities::Size;
use zirbana::reference::LOCAL;
use zirbana::telemetry::Telemetry;
use zirbana_docker::Project;
use zirbana_telemetry::export::{Destination, Destinations};
use zirbana_telemetry::signals::{log_record, resource_attributes, unix_nanos};
use zirbana_telemetry::storage::{Export, ExportFailure};
use zirbana_telemetry::{Batch, OtlpExporter, Protocol, ServiceIdentity, Signal, TelemetryStore};

use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::accounts::credentials::Secret;
use crate::accounts::requirements::unset;
use crate::definition::target::{self, Target};
use crate::errors::both;
use crate::host::ownership::{Component, checkout_name};
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Host, Run};
use crate::observation::metrics::Collection;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod collection;
pub mod cost;
pub mod metrics;
pub mod monitoring;
pub mod release;

// --- [VALUES] --------------------------------------------------------------------------

pub const HISTORY: &str = "ZIRBANA_OBSERVATIONS";
pub(crate) const EXPORT_PREFIX: &str = "OTEL_EXPORTER_OTLP_";
pub(crate) const RESOURCE_ATTRIBUTES: &str = "OTEL_RESOURCE_ATTRIBUTES";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct Recorder<'store> {
    pub(crate) store: &'store TelemetryStore,
    pub(crate) destination: Option<&'store str>,
}

impl Recorder<'_> {
    pub(crate) async fn record(self, batch: &Batch, received: Timestamp) -> Result<(), DeploymentError> { Ok(self.store.record(batch, received, None, self.destination.as_slice()).await.map(drop)?) }

    async fn deliver(self, document: &Document, environment: Option<&Environment>, host: &Host) -> Result<Option<Export>, DeploymentError> {
        let Some(destination) = self.destination else { return Ok(None) };
        let is_shared = environment.and_then(collection::destination).is_some();
        let needs_secrets = !is_shared && settings(document, environment).is_some_and(|telemetry| !telemetry.headers.is_empty());
        let secrets = Secrets::application_if(document, environment, host, needs_secrets).await?;
        let exporter = OtlpExporter::new(&destinations(document, environment, |name| secrets.names.get(name.as_ref()))?, env::vars_os())?;
        let export = self.store.deliver(&exporter, destination, Timestamp::now()).await?;
        export.warnings.iter().for_each(|warning| tracing::warn!(%warning, "OTLP receiver accepted telemetry with a warning"));
        Ok(Some(export))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [HISTORY]

#[must_use]
pub fn history_path(host: &Host, stated: Option<PathBuf>) -> PathBuf {
    let shared = || shared_history(EngineHome::User(&host.home));
    stated.or_else(|| env::var_os(HISTORY).map(PathBuf::from)).map_or_else(shared, |path| host.root.join(path))
}

pub(crate) fn shared_history(home: EngineHome<'_>) -> PathBuf { home.path(Location::Directory(Directory::Store)).join("observations.sqlite3") }

pub async fn import_releases<'document>(
    run: &Run,
    store: &TelemetryStore,
    otlp: bool,
    document: &'document Document,
    environment: &Name,
    host: &Host,
) -> Result<release::Import<'document>, DeploymentError> {
    let named = target::environment(document, environment)?;
    let destination = format!("{}/{environment}", document.backend);
    let recorder = Recorder { store, destination: otlp.then_some(destination.as_str()) };
    run.bounded(async || {
        let imported = release::import(run, recorder, document, named, host).await?;
        Ok(release::Import { exported: recorder.deliver(document, Some(named), host).await?, ..imported })
    })
    .await
}

pub async fn publish(run: &Run, report: &Collection, document: &Document, target: &Target, host: &Host, file: PathBuf, otlp: bool) -> Result<(), DeploymentError> {
    run.bounded(async || {
        let (store, destination) = (TelemetryStore::new(&file), report.subject());
        let recorder = Recorder { store: &store, destination: otlp.then_some(destination.as_str()) };
        let retained = report.retain(recorder, Timestamp::now()).await;
        let exported = async { recorder.deliver(document, target.environment(document)?, host).await?.map_or(Ok(()), |export| delivered(&destination, export)) };
        both(retained, exported.await).map(drop)
    })
    .await
}

fn delivered(destination: &str, Export { failures, refused, pending, .. }: Export) -> Result<(), DeploymentError> {
    let failures = failures.into_iter().map(|ExportFailure { signal, error }| DeploymentError::from(error).during(format!("export {signal} to {destination}")));
    let refused = refused.into_iter().map(|batch| {
        let reason = format!("{destination} refused {} records of {} batch {}: {}", batch.records, batch.signal, batch.sequence, batch.reason);
        DeploymentError::Reported(reason)
    });
    DeploymentError::all(failures.chain(refused))?;
    (pending == 0).ok_or_else(|| DeploymentError::Reported(format!("{pending} telemetry batches still await export to {destination}")))
}

// --- [FAILURES]

fn failure(source: &'static str, at: Timestamp, error: impl Display) -> LogRecord {
    let record = log_record(at, SeverityNumber::Error, "collection.failed", error.to_string(), [KeyValue::new("collection.source", source)]);
    LogRecord { observed_time_unix_nano: unix_nanos(at), ..record }
}

// --- [DESTINATIONS]

pub(crate) fn settings<'document>(document: &'document Document, environment: Option<&'document Environment>) -> Option<&'document Telemetry> {
    environment.and_then(|named| named.telemetry.as_ref()).or(document.telemetry.as_ref())
}

pub(crate) fn destinations<'secret>(document: &Document, environment: Option<&Environment>, secret: impl Fn(&VariableName) -> Option<&'secret SecretString>) -> Result<Destinations, DeploymentError> {
    match (environment.and_then(collection::destination), settings(document, environment)) {
        (Some(receiver), _) => Ok(receiver),
        (None, Some(telemetry)) => external(telemetry, secret),
        (None, None) => Ok(Destinations::default()),
    }
}

fn external<'secret>(telemetry: &Telemetry, secret: impl Fn(&VariableName) -> Option<&'secret SecretString>) -> Result<Destinations, DeploymentError> {
    let destination = |url: &Endpoint, protocol: Option<Protocol>| Destination { endpoint: url.as_ref().clone(), protocol };
    let bytes = |limit: Option<Size>, default| limit.map_or(default, |Size(size)| NonZero::<usize>::try_from(size).unwrap_or(NonZero::<usize>::MAX));
    let defaults = Destinations::default();
    let Telemetry { endpoint, protocol, metrics, logs, traces, headers, request, response } = telemetry;
    let signals = [(Signal::Metrics, metrics), (Signal::Logs, logs), (Signal::Traces, traces)];
    let headers = headers.iter().map(|(header, name)| {
        let unsent = || Site::from(Subject::Backend).refuse(format!("{name} holds text that no `{header}` header carries"));
        let text = secret(name).ok_or_else(|| unset(&Secret::Named(name.clone()), Subject::Backend))?;
        let mut value = HeaderValue::try_from(text.expose_secret()).map_err(|_| unsent())?;
        value.set_sensitive(true);
        Ok::<_, DeploymentError>((HeaderName::try_from(header.as_ref()).map_err(|_| unsent())?, value))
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

pub(crate) fn session_exporter<'name>(declared: Vec<(String, String)>, receiver: Url, variables: impl Iterator<Item = &'name str>) -> Vec<(String, String)> {
    let named = variables.filter_map(|name| name.strip_prefix(EXPORT_PREFIX)?.strip_suffix("ENDPOINT")).collect::<BTreeSet<_>>();
    if !declared.is_empty() || named.contains("") {
        return declared;
    }
    let received = Signal::VARIANTS.iter().copied().filter(|signal| !named.contains(format!("{signal}_").to_ascii_uppercase().as_str())).collect::<BTreeSet<_>>();
    let of_signal = |&signal: &Signal| {
        let mut endpoint = receiver.clone();
        endpoint.set_path(&format!("/v1/{signal}"));
        (signal, Destination { endpoint, protocol: Some(Protocol::default()) })
    };
    let destinations = match named.first() {
        Some(_) => Destinations { signals: received.iter().map(of_signal).collect(), ..Destinations::default() },
        None => Destinations::from(Destination { endpoint: receiver, protocol: None }),
    };
    let delays = [(Signal::Traces, "OTEL_BSP_SCHEDULE_DELAY", "1000"), (Signal::Metrics, "OTEL_METRIC_EXPORT_INTERVAL", "10000")];
    let delays = delays.into_iter().filter(|(signal, ..)| received.contains(signal)).map(|(_, name, millis)| (name.to_owned(), millis.to_owned()));
    destinations.variables().chain(delays).collect()
}

// --- [ORIGINS]

pub(crate) fn origin(project: &Project, environment: Option<&Environment>) -> ServiceIdentity {
    let backend = project.name.split_once('.').map_or(project.name.as_str(), |(backend, _)| backend);
    let (environment, checkout) = environment.map_or_else(|| (LOCAL, Some(checkout_name(project))), |named| (named.id.name().as_ref(), None));
    ServiceIdentity { namespace: Some(backend.to_owned()), environment: Some(environment.to_owned()), checkout: checkout.map(str::to_owned), ..ServiceIdentity::default() }
}

pub(crate) fn workload(machine: &ServiceIdentity, component: Option<&Component>, container: Option<&str>, release: Option<&str>) -> ServiceIdentity {
    let (name, process) = match component {
        Some(Component::Process { process, .. }) => (Some(process.app.name().to_string()), Some(process.process.to_string())),
        Some(Component::Container(id)) => (Some(id.name().to_string()), None),
        Some(Component::Service { instance, .. }) => (Some(instance.to_string()), None),
        Some(ingress @ (Component::Ingress | Component::Tunnel(_))) => (Some(ingress.to_string()), None),
        None => (container.map(str::to_owned), None),
    };
    let [container, release] = [container, release].map(|name| name.map(str::to_owned));
    ServiceIdentity { name, process, container: container.clone(), instance: container, version: release.clone(), deployment: release, ..machine.clone() }
}

pub(crate) fn instrumentation(service: &ServiceIdentity, exporter: &[(String, String)], source: &Source) -> Vec<(String, String)> {
    let runtime = match source {
        Source::Base(Base::Node(_)) => Some(("OTEL_NODE_RESOURCE_DETECTORS", "host,os,process,env".to_owned())),
        Source::Base(Base::Python(_)) => Some(("OTEL_PYTHON_LOG_CORRELATION", "true".to_owned())),
        Source::Base(Base::Rust(_) | Base::Dotnet(_)) | Source::Files(_) | Source::Dockerfile(_) | Source::Image(_) => None,
    };
    let name = service.name.clone().map(|name| ("OTEL_SERVICE_NAME", name));
    let own = name.into_iter().chain([(RESOURCE_ATTRIBUTES, resource_attributes(service.attributes()))]).chain(runtime);
    own.map(|(variable, value)| (variable.to_owned(), value)).chain(exporter.iter().cloned()).collect()
}
