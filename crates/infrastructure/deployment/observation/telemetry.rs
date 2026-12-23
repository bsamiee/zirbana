use core::num::NonZero;
use std::env;

use opentelemetry_semantic_conventions::attribute::{DEPLOYMENT_ENVIRONMENT_NAME, DEPLOYMENT_ID, SERVICE_INSTANCE_ID, SERVICE_NAMESPACE, SERVICE_VERSION};
use percent_encoding::{CONTROLS, utf8_percent_encode};
use uuid::Uuid;
use zirbana::app::source::{Base, Source};
use zirbana::network::Endpoint;
use zirbana::quantities::Size;
use zirbana::telemetry::{OtlpProtocol, Telemetry};
use zirbana_telemetry::export::{DeliveryError, Destination, Destinations, Protocol};
use zirbana_telemetry::{OtlpExporter, Signal};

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

pub(crate) const APPLICATION: &str = "zirbana.application";
pub(crate) const EXPORT_PREFIX: &str = "OTEL_EXPORTER_OTLP_";
pub const RESOURCE_ATTRIBUTES: &str = "OTEL_RESOURCE_ATTRIBUTES";

// --- [INSTRUMENTATION] ------------------------------------------------------------------

#[derive(Debug)]
pub struct Instrumentation<'service> {
    pub namespace: &'service str,
    pub environment: &'service str,
    pub service: &'service str,
    pub instance: &'service str,
    pub revision: Option<Uuid>,
    pub process: Option<&'service str>,
    pub settings: Option<&'service Telemetry>,
}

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
        let attributes = match self.revision {
            Some(revision) => release_attributes(&attributes, revision),
            None => attributes,
        };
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
