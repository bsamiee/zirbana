use core::num::NonZero;
use std::env;
use std::path::PathBuf;

use jiff::Timestamp;
use opentelemetry_semantic_conventions::attribute::{DEPLOYMENT_ENVIRONMENT_NAME, DEPLOYMENT_ID, SERVICE_INSTANCE_ID, SERVICE_NAMESPACE, SERVICE_VERSION};
use percent_encoding::{CONTROLS, utf8_percent_encode};
use uuid::Uuid;
use zirbana::app::source::{Base, Source};
use zirbana::names::Name;
use zirbana::network::Endpoint;
use zirbana::project::Document;
use zirbana::quantities::Size;
use zirbana::telemetry::{OtlpProtocol, Telemetry};
use zirbana_telemetry::export::{DeliveryError, Destination, Destinations};
use zirbana_telemetry::storage::{Export, ExportFailure};
use zirbana_telemetry::{OtlpExporter, Protocol, Signal, TelemetryStore};

use crate::DeploymentError;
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
pub const RESOURCE_ATTRIBUTES: &str = "OTEL_RESOURCE_ATTRIBUTES";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Instrumentation<'service> {
    pub namespace: &'service str,
    pub environment: &'service str,
    pub service: &'service str,
    pub instance: &'service str,
    pub process: Option<&'service str>,
    pub settings: Option<&'service Telemetry>,
}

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
    let export = store.deliver(&exporter(settings)?, destination).await?;
    export.warnings.iter().for_each(|warning| tracing::warn!(%warning, "OTLP receiver accepted telemetry with a warning"));
    Ok(export)
}

pub fn exporter(settings: Option<&Telemetry>) -> Result<OtlpExporter, DeliveryError> { OtlpExporter::new(&destinations(settings), env::vars_os()) }

fn destinations(settings: Option<&Telemetry>) -> Destinations {
    let destination = |url: &Endpoint, transport: Option<OtlpProtocol>| Destination {
        endpoint: url.as_ref().clone(),
        protocol: transport.map(|value| match value {
            OtlpProtocol::Grpc => Protocol::Grpc,
            OtlpProtocol::HttpProtobuf => Protocol::HttpProtobuf,
            OtlpProtocol::HttpJson => Protocol::HttpJson,
        }),
    };
    let Some(settings) = settings else { return Destinations::default() };
    let signals = [(Signal::Metrics, &settings.metrics), (Signal::Logs, &settings.logs), (Signal::Traces, &settings.traces)]
        .into_iter()
        .filter_map(|(signal, target)| target.as_ref().map(|export| (signal, destination(&export.endpoint, export.protocol))))
        .collect();
    let defaults = Destinations::default();
    let bytes = |stated: Option<Size>, default| stated.map_or(default, |Size(size)| NonZero::<usize>::try_from(size).unwrap_or(NonZero::<usize>::MAX));
    Destinations {
        base: Some(destination(&settings.endpoint, settings.protocol)),
        signals,
        request_bytes: bytes(settings.request, defaults.request_bytes),
        response_bytes: bytes(settings.response, defaults.response_bytes),
        ..defaults
    }
}

// --- [INSTRUMENTATION]

impl Instrumentation<'_> {
    #[must_use]
    pub fn variables(&self, source: &Source) -> Vec<(&'static str, String)> {
        let escaped = const { &CONTROLS.add(b' ').add(b'"').add(b',').add(b';').add(b'=').add(b'%').add(b'\\') };
        let attributes = [(SERVICE_NAMESPACE, self.namespace), (DEPLOYMENT_ENVIRONMENT_NAME, self.environment), (SERVICE_INSTANCE_ID, self.instance)]
            .into_iter()
            .chain(self.process.map(|process| (APPLICATION, process)))
            .map(|(key, value)| format!("{key}={}", utf8_percent_encode(value, escaped)))
            .collect::<Vec<_>>()
            .join(",");
        let runtime = match source {
            Source::Base(Base::Node(_)) => Some(("OTEL_NODE_RESOURCE_DETECTORS", "env,host,os,process".to_owned())),
            Source::Base(Base::Python(_)) => Some(("OTEL_PYTHON_LOG_CORRELATION", "true".to_owned())),
            Source::Base(Base::Rust(_) | Base::Dotnet(_)) | Source::Files(_) | Source::Image(_) => None,
        };
        [("OTEL_SERVICE_NAME", self.service.to_owned()), (RESOURCE_ATTRIBUTES, attributes)].into_iter().chain(runtime).chain(destinations(self.settings).variables()).collect()
    }
}

#[must_use]
pub fn release_attributes(attributes: &str, revision: Uuid) -> String {
    let release = format!("{SERVICE_VERSION}={revision},{DEPLOYMENT_ID}={revision}");
    match attributes {
        "" => release,
        attributes => format!("{attributes},{release}"),
    }
}
