use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use strum::VariantArray;
use url::Url;

use crate::contract::Role;
use crate::error::Rule;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, strum::AsRefStr, strum::Display, strum::EnumString, strum::VariantArray)]
#[strum(serialize_all = "lowercase")]
#[schemars(with = "String", extend("enum" = Self::VARIANTS.iter().map(Self::as_ref).collect::<Vec<_>>()))]
pub enum OtlpProtocol {
    Grpc,
    #[strum(serialize = "http/protobuf")]
    HttpProtobuf,
    #[strum(serialize = "http/json")]
    HttpJson,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::AsRef, derive_more::Display)]
#[serde(try_from = "Url")]
#[schemars(with = "String")]
pub struct Endpoint(Url);

impl TryFrom<Url> for Endpoint {
    type Error = Rule;

    fn try_from(url: Url) -> Result<Self, Rule> { (matches!(url.scheme(), "http" | "https") && url.has_host()).then_some(Self(url)).ok_or(Rule::Collector) }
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
