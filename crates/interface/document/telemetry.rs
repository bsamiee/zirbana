use core::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use strum::VariantArray;
use url::Url;

use crate::contract::Role;
use crate::error::{Refusal, Rule};
use crate::measure::{Duration, Size};
use crate::names::Name;

// --- [MODELS] --------------------------------------------------------------------------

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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::AsRef, derive_more::Display)]
#[serde(try_from = "Url")]
pub struct Endpoint(Url);

impl TryFrom<Url> for Endpoint {
    type Error = Refusal;

    fn try_from(url: Url) -> Result<Self, Refusal> {
        match url.scheme() {
            "http" | "https" if url.has_host() => Ok(Self(url)),
            _ => Err(Refusal::Value { rule: Rule::Collector, found: url.into() }),
        }
    }
}

impl FromStr for Endpoint {
    type Err = Refusal;

    fn from_str(text: &str) -> Result<Self, Refusal> { Url::parse(text).map_err(|reason| Refusal::Value { rule: Rule::Uri(reason), found: text.to_owned() }).and_then(Self::try_from) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "otlp", module: "zirbana", positional: vec!["endpoint"] })]
pub struct Exporter {
    #[schemars(description = "Exact endpoint for this signal, including its complete path for OTLP over HTTP.")]
    pub endpoint: Endpoint,
    #[schemars(description = "Transport for this signal. Inherits the collector protocol when omitted.")]
    pub protocol: Option<OtlpProtocol> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "telemetry", module: "zirbana", positional: vec!["endpoint"] })]
pub struct Telemetry {
    #[schemars(description = "Collector base URL. HTTP exporters append the path for each signal.")]
    pub endpoint: Endpoint,
    #[schemars(description = "Export transport. Defaults to OTLP over HTTP with binary protobuf.")]
    pub protocol: Option<OtlpProtocol> = None,
    pub metrics: Option<Exporter> = None,
    pub logs: Option<Exporter> = None,
    pub traces: Option<Exporter> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "An application or service endpoint that publishes Prometheus metrics in this environment.")]
#[schemars(transform = Role::Builder { name: "scrape", module: "zirbana", positional: vec!["endpoint", "service"] })]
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
