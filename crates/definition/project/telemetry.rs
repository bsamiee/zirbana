use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use strum::VariantArray;

use crate::names::Name;
use crate::network::Endpoint;
use crate::quantities::{Duration, Size};
use crate::schema::Annotation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "telemetry", module: "zirbana", positional: vec!["endpoint"] })]
pub struct Telemetry {
    #[schemars(description = "Collector base URL. HTTP exporters append the path for each signal.")]
    pub endpoint: Endpoint,
    #[schemars(description = "Export transport. Defaults to OTLP over HTTP with binary protobuf.")]
    pub protocol: Option<OtlpProtocol> = None,
    pub metrics: Option<Exporter> = None,
    pub logs: Option<Exporter> = None,
    pub traces: Option<Exporter> = None,
    #[schemars(description = "Largest batch the engine sends in one request: 64 MiB unless stated.")]
    pub request: Option<Size> = None,
    #[schemars(description = "Largest reply the engine reads: 4 MiB unless stated.")]
    pub response: Option<Size> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "otlp", module: "zirbana", positional: vec!["endpoint"] })]
pub struct Exporter {
    #[schemars(description = "Exact endpoint for this signal, including its complete path for OTLP over HTTP.")]
    pub endpoint: Endpoint,
    #[schemars(description = "Transport for this signal. Inherits the collector protocol when omitted.")]
    pub protocol: Option<OtlpProtocol> = None,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, strum::AsRefStr, strum::Display, strum::EnumString, strum::VariantArray)]
#[strum(serialize_all = "lowercase")]
#[schemars(with = "String", extend("enum" = Self::VARIANTS.iter().map(Self::as_ref).collect::<Vec<_>>()))]
pub enum OtlpProtocol {
    Grpc,
    #[strum(serialize = "http/protobuf")]
    #[default]
    HttpProtobuf,
    #[strum(serialize = "http/json")]
    HttpJson,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "An application or service endpoint that publishes Prometheus metrics in this environment.")]
#[schemars(transform = Annotation::Builder { name: "scrape", module: "zirbana", positional: vec!["endpoint", "service"] })]
#[serde(deny_unknown_fields)]
pub struct Scrape {
    #[schemars(description = "Exact HTTP or HTTPS metrics endpoint, including its path.")]
    pub endpoint: Endpoint,
    #[schemars(description = "Name identifying the service in the captured metrics.")]
    pub service: Name,
    #[schemars(description = "Time allowed for one scrape before recording the endpoint as unavailable.")]
    pub timeout: Option<Duration> = None,
    #[schemars(description = "Maximum response size to ingest from this endpoint.")]
    pub maximum: Option<Size> = None,
}
