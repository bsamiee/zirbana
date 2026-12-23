use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::common::v1::{InstrumentationScope, KeyValue};
use opentelemetry_proto::tonic::metrics::v1::{Metric, ResourceMetrics, ScopeMetrics};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_semantic_conventions::SCHEMA_URL;
use opentelemetry_semantic_conventions::attribute::{DEPLOYMENT_ENVIRONMENT_NAME, SERVICE_NAME, SERVICE_NAMESPACE};
use serde::Serialize;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[cfg_attr(feature = "storage", derive(sqlx::FromRow))]
pub struct ServiceIdentity {
    pub namespace: Option<String>,
    #[serde(rename = "service")]
    #[cfg_attr(feature = "storage", sqlx(rename = "service"))]
    pub name: Option<String>,
    pub environment: Option<String>,
}

impl ServiceIdentity {
    #[must_use]
    pub fn from_resource(resource: &[KeyValue]) -> Self {
        let read = |key| string_attribute(resource, key).map(str::to_owned);
        Self { namespace: read(SERVICE_NAMESPACE), name: read(SERVICE_NAME), environment: read(DEPLOYMENT_ENVIRONMENT_NAME) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn attribute<'attributes>(attributes: &'attributes [KeyValue], key: &str) -> Option<&'attributes Value> { attributes.iter().find(|candidate| candidate.key == key)?.value.as_ref()?.value.as_ref() }

#[must_use]
pub fn string_attribute<'attributes>(attributes: &'attributes [KeyValue], key: &str) -> Option<&'attributes str> {
    match attribute(attributes, key)? {
        Value::StringValue(value) => Some(value),
        _ => None,
    }
}

#[must_use]
pub fn instrumentation_scope() -> InstrumentationScope {
    InstrumentationScope { name: env!("CARGO_PKG_NAME").to_owned(), version: env!("CARGO_PKG_VERSION").to_owned(), ..InstrumentationScope::default() }
}

#[must_use]
pub fn resource_metrics(resource: Resource, metrics: Vec<Metric>) -> ResourceMetrics {
    ResourceMetrics {
        resource: Some(resource),
        schema_url: SCHEMA_URL.to_owned(),
        scope_metrics: vec![ScopeMetrics { scope: Some(instrumentation_scope()), schema_url: SCHEMA_URL.to_owned(), metrics }],
    }
}
