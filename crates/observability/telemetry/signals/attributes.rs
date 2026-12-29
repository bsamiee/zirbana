use core::{fmt, iter};
#[cfg(feature = "storage")]
use std::collections::BTreeMap;

use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::common::v1::{AnyValue, ArrayValue, KeyValue, KeyValueList};
use opentelemetry_semantic_conventions::attribute::{
    CONTAINER_NAME, DEPLOYMENT_ENVIRONMENT_NAME, DEPLOYMENT_ID, HOST_NAME, SERVICE_INSTANCE_ID, SERVICE_NAME, SERVICE_NAMESPACE, SERVICE_VERSION, SESSION_ID,
};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde::{Deserialize, Serialize};

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "storage", derive(sqlx::FromRow), sqlx(default))]
pub struct ServiceIdentity {
    pub namespace: Option<String>,
    pub environment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(rename = "service")]
    #[cfg_attr(feature = "storage", sqlx(rename = "service"))]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deployment: Option<String>,
}

impl ServiceIdentity {
    const KEYS: [&'static str; 11] = [
        SERVICE_NAMESPACE,
        DEPLOYMENT_ENVIRONMENT_NAME,
        "zirbana.checkout",
        SESSION_ID,
        SERVICE_NAME,
        "zirbana.process",
        CONTAINER_NAME,
        SERVICE_INSTANCE_ID,
        HOST_NAME,
        SERVICE_VERSION,
        DEPLOYMENT_ID,
    ];

    #[must_use]
    pub fn new(namespace: &str, environment: &str, name: &str) -> Self {
        let [namespace, environment, name] = [namespace, environment, name].map(|part| Some(part.to_owned()));
        Self { namespace, environment, name, ..Self::default() }
    }

    #[must_use]
    pub fn read(attributes: &[KeyValue]) -> Self { Self::find(|key| text(attributes, key)) }

    pub(crate) fn find<'value>(value: impl Fn(&str) -> Option<&'value str>) -> Self {
        let [namespace, environment, checkout, session, name, process, container, instance, host, version, deployment] = Self::KEYS.map(|key| value(key).map(str::to_owned));
        Self { namespace, environment, checkout, session, name, process, container, instance, host, version, deployment }
    }

    pub fn attributes(&self) -> impl Iterator<Item = opentelemetry::KeyValue> { self.pairs().map(|(key, value)| opentelemetry::KeyValue::new(key, value.to_owned())) }

    pub(crate) fn pairs(&self) -> impl Iterator<Item = (&'static str, &str)> {
        let Self { namespace, environment, checkout, session, name, process, container, instance, host, version, deployment } = self;
        let values = [namespace, environment, checkout, session, name, process, container, instance, host, version, deployment];
        iter::zip(Self::KEYS, values).filter_map(|(key, value)| Some((key, value.as_deref()?)))
    }
}

impl fmt::Display for ServiceIdentity {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut shown = self.pairs().filter(|(key, _)| ![CONTAINER_NAME, SERVICE_VERSION, SESSION_ID].contains(key)).map(|(_, value)| value);
        shown.next().into_iter().try_for_each(|first| out.write_str(first))?;
        shown.try_for_each(|value| write!(out, " {value}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [READING]

pub(crate) fn attribute<'attributes>(attributes: &'attributes [KeyValue], key: &str) -> Option<&'attributes Value> {
    attributes.iter().find(|candidate| candidate.key == key)?.value.as_ref()?.value.as_ref()
}

#[must_use]
pub fn text<'attributes>(attributes: &'attributes [KeyValue], key: &str) -> Option<&'attributes str> {
    match attribute(attributes, key)? {
        Value::StringValue(value) if !value.is_empty() => Some(value),
        _ => None,
    }
}

#[cfg(feature = "storage")]
pub(crate) fn labels(attributes: &[KeyValue]) -> BTreeMap<String, serde_json::Value> {
    attributes.iter().map(|attribute| (attribute.key.clone(), attribute.value.as_ref().map_or_default(json))).collect()
}

#[cfg(feature = "storage")]
pub(crate) fn json(value: &AnyValue) -> serde_json::Value {
    match &value.value {
        None | Some(Value::StringValueStrindex(_)) => serde_json::Value::Null,
        Some(Value::StringValue(text)) => text.as_str().into(),
        Some(Value::BoolValue(flag)) => (*flag).into(),
        Some(Value::IntValue(number)) => (*number).into(),
        Some(Value::DoubleValue(number)) => (*number).into(),
        Some(Value::ArrayValue(array)) => array.values.iter().map(json).collect(),
        Some(Value::KvlistValue(list)) => list.values.iter().map(|entry| (entry.key.clone(), entry.value.as_ref().map_or_default(json))).collect(),
        Some(Value::BytesValue(bytes)) => hex::encode(bytes).into(),
    }
}

// --- [WRITING]

pub(super) fn key_value((key, value): (String, serde_json::Value)) -> KeyValue { KeyValue { key, value: Some(any_value(value)), ..KeyValue::default() } }

fn any_value(value: serde_json::Value) -> AnyValue {
    let value = match value {
        serde_json::Value::Null => None,
        serde_json::Value::Bool(flag) => Some(Value::BoolValue(flag)),
        serde_json::Value::Number(number) => number.as_i64().map(Value::IntValue).or_else(|| number.as_f64().map(Value::DoubleValue)),
        serde_json::Value::String(text) => Some(Value::StringValue(text)),
        serde_json::Value::Array(items) => Some(Value::ArrayValue(ArrayValue { values: items.into_iter().map(any_value).collect() })),
        serde_json::Value::Object(members) => Some(Value::KvlistValue(KeyValueList { values: members.into_iter().map(key_value).collect() })),
    };
    AnyValue { value }
}

pub(crate) const RESERVED: &AsciiSet = &CONTROLS.add(b' ').add(b'"').add(b',').add(b';').add(b'=').add(b'%').add(b'\\');

#[must_use]
pub fn resource_attributes(attributes: impl IntoIterator<Item = opentelemetry::KeyValue>) -> String {
    let pairs = attributes.into_iter().map(|pair| format!("{}={}", utf8_percent_encode(pair.key.as_str(), RESERVED), utf8_percent_encode(&pair.value.as_str(), RESERVED)));
    pairs.collect::<Vec<_>>().join(",")
}
