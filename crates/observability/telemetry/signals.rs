use core::error::Error;
#[cfg(any(feature = "export", feature = "storage"))]
use std::io;

use jiff::Timestamp;
use opentelemetry_proto::tonic::collector::{logs, metrics, trace};
#[cfg(feature = "storage")]
use opentelemetry_proto::tonic::common::v1::AnyValue;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::common::v1::{InstrumentationScope, KeyValue};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs, SeverityNumber};
use opentelemetry_proto::tonic::metrics::v1::{Metric, ResourceMetrics, ScopeMetrics};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span};
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::SCHEMA_URL;
use opentelemetry_semantic_conventions::attribute::{DEPLOYMENT_ENVIRONMENT_NAME, DEPLOYMENT_ID, HOST_NAME, SERVICE_INSTANCE_ID, SERVICE_NAME, SERVICE_NAMESPACE, SERVICE_VERSION};
use percent_encoding::{CONTROLS, utf8_percent_encode};
use prost::Message;
use serde::de::DeserializeOwned;
use serde::ser::Error as _;
use serde::{Deserialize, Serialize};
#[cfg(any(feature = "export", feature = "receive"))]
use strum::VariantArray;

// --- [TYPES] ---------------------------------------------------------------------------

macro_rules! signals {
    ($($module:ident: $signal:ident($request:ident, $service:literal) $groups:ident: $group:ident, $scopes:ident: $scope:ident, $records:ident: $record:ident),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, strum::IntoStaticStr, strum::Display, strum::EnumString, strum::VariantArray)]
        #[serde(rename_all = "snake_case")]
        #[strum(serialize_all = "snake_case")]
        pub enum Signal { $($signal),+ }

        #[cfg(any(feature = "export", feature = "receive"))]
        impl Signal {
            pub(crate) const fn grpc_path(self) -> &'static str { match self { $(Self::$signal => concat!("/opentelemetry.proto.collector.", stringify!($module), ".v1.", $service, "/Export")),+ } }
        }

        #[derive(Debug, Clone, Serialize)]
        #[serde(tag = "signal", content = "data", rename_all = "snake_case")]
        pub enum Batch { $($signal($module::v1::$request)),+ }

        impl Batch {
            #[must_use]
            pub const fn signal(&self) -> Signal { match self { $(Self::$signal(_) => Signal::$signal),+ } }

            pub fn decode(signal: Signal, protocol: Protocol, bytes: &[u8]) -> Result<Self, Box<dyn Error + Send + Sync>> {
                let batch = match (signal, protocol) {
                    $((Signal::$signal, Protocol::Grpc | Protocol::HttpProtobuf) => Self::$signal(Message::decode(bytes)?),
                    (Signal::$signal, Protocol::HttpJson) => Self::$signal(decode_json(bytes)?),)+
                };
                let unread = batch.metrics().find(|(_, metric)| protocol == Protocol::HttpJson && metric.data.is_none());
                let problem = unread.map(|(_, metric)| format!("metric `{}` holds no data that can be read", metric.name));
                problem.map_or(Ok(batch), |stated| Err(stated.into()))
            }

            pub fn encode(&self, protocol: Protocol) -> serde_json::Result<Vec<u8>> {
                match (self, protocol) {
                    $((Self::$signal(request), Protocol::Grpc | Protocol::HttpProtobuf) => Ok(request.encode_to_vec()),
                    (Self::$signal(request), Protocol::HttpJson) => encode_json(request),)+
                }
            }

            $(pub fn $records(&self) -> impl Iterator<Item = (&[KeyValue], &$record)> {
                match self { Self::$signal(request) => request.$groups.as_slice(), _ => &[] }
                    .iter()
                    .flat_map(|group| group.$scopes.iter().flat_map(|scope| &scope.$records).map(move |record| (described(group.resource.as_ref()), record)))
            })+

            #[cfg(feature = "storage")]
            pub(crate) fn rows(&self, received: Timestamp) -> Vec<(&[KeyValue], Vec<crate::storage::RecordRow<'_>>)> {
                match self { $(Self::$signal(request) => request.$groups.iter().map(|group| {
                    let records = group.$scopes.iter().flat_map(|scope| &scope.$records);
                    (described(group.resource.as_ref()), records.flat_map(|record| crate::storage::Record::rows(record, received)).collect())
                }).collect()),+ }
            }

            #[cfg(feature = "storage")]
            pub(crate) fn retain(&mut self, mut held: impl FnMut() -> bool) {
                match self { $(Self::$signal(request) => request.$groups.retain_mut(|group| {
                    group.$scopes.retain_mut(|scope| {
                        scope.$records.retain_mut(|record| crate::storage::Record::retain(record, &mut held));
                        !scope.$records.is_empty()
                    });
                    !group.$scopes.is_empty()
                })),+ }
            }
        }

        $(#[must_use]
        pub fn $groups(attributes: impl IntoIterator<Item = opentelemetry::KeyValue>, $records: Vec<$record>) -> $group {
            $group {
                resource: Some(Resource { attributes: Attributes::from(attributes).0, ..Resource::default() }),
                $scopes: vec![$scope { scope: Some(instrumentation_scope()), $records, schema_url: SCHEMA_URL.to_owned() }],
                schema_url: SCHEMA_URL.to_owned(),
            }
        })+
    };
}

signals!(
    metrics: Metrics(ExportMetricsServiceRequest, "MetricsService") resource_metrics: ResourceMetrics, scope_metrics: ScopeMetrics, metrics: Metric,
    logs: Logs(ExportLogsServiceRequest, "LogsService") resource_logs: ResourceLogs, scope_logs: ScopeLogs, log_records: LogRecord,
    trace: Traces(ExportTraceServiceRequest, "TraceService") resource_spans: ResourceSpans, scope_spans: ScopeSpans, spans: Span,
);

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[cfg_attr(feature = "storage", derive(sqlx::FromRow), sqlx(default))]
pub struct ServiceIdentity {
    pub namespace: Option<String>,
    #[serde(rename = "service")]
    #[cfg_attr(feature = "storage", sqlx(rename = "service"))]
    pub name: Option<String>,
    pub environment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deployment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

impl ServiceIdentity {
    #[must_use]
    pub fn new(namespace: &str, environment: &str, name: &str) -> Self {
        let [namespace, name, environment] = [namespace, name, environment].map(|part| Some(part.to_owned()));
        Self { namespace, name, environment, ..Self::default() }
    }

    pub fn attributes(&self) -> impl Iterator<Item = opentelemetry::KeyValue> {
        let Self { namespace, name, environment, version, deployment, instance, host } = self;
        let stated = [
            (SERVICE_NAMESPACE, namespace),
            (SERVICE_NAME, name),
            (DEPLOYMENT_ENVIRONMENT_NAME, environment),
            (SERVICE_VERSION, version),
            (DEPLOYMENT_ID, deployment),
            (SERVICE_INSTANCE_ID, instance),
            (HOST_NAME, host),
        ];
        stated.into_iter().filter_map(|(key, value)| Some(opentelemetry::KeyValue::new(key, value.clone()?)))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, strum::Display, strum::EnumString, strum::VariantArray)]
#[strum(ascii_case_insensitive)]
pub enum Protocol {
    #[strum(serialize = "grpc")]
    Grpc,
    #[default]
    #[strum(serialize = "http/protobuf")]
    HttpProtobuf,
    #[strum(serialize = "http/json")]
    HttpJson,
}

#[cfg(any(feature = "export", feature = "receive"))]
impl Protocol {
    pub(crate) const fn content_type(self) -> &'static str {
        match self {
            Self::Grpc => "application/grpc",
            Self::HttpProtobuf => "application/x-protobuf",
            Self::HttpJson => "application/json",
        }
    }

    pub(crate) fn from_content_type(value: &str) -> Option<Self> {
        let media = value.split([';', '+']).next()?.trim();
        Self::VARIANTS.iter().copied().find(|protocol| media.eq_ignore_ascii_case(protocol.content_type()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

macro_rules! metric_points {
    ($data:expr, $metric:ident => $points:expr) => {
        match $data {
            opentelemetry_proto::tonic::metrics::v1::metric::Data::Gauge($metric) => $points,
            opentelemetry_proto::tonic::metrics::v1::metric::Data::Sum($metric) => $points,
            opentelemetry_proto::tonic::metrics::v1::metric::Data::Histogram($metric) => $points,
            opentelemetry_proto::tonic::metrics::v1::metric::Data::ExponentialHistogram($metric) => $points,
            opentelemetry_proto::tonic::metrics::v1::metric::Data::Summary($metric) => $points,
        }
    };
}

#[cfg(any(feature = "prometheus", feature = "storage"))]
pub(crate) use metric_points;

impl Batch {
    #[must_use]
    pub fn is_empty(&self) -> bool { self.record_count() == 0 }

    #[must_use]
    pub fn record_count(&self) -> usize {
        match self {
            Self::Metrics(_) => self.metrics().filter_map(|(_, metric)| metric.data.as_ref()).map(|data| metric_points!(data, series => series.data_points.len())).sum(),
            Self::Logs(_) => self.log_records().count(),
            Self::Traces(_) => self.spans().count(),
        }
    }
}

pub(crate) fn instrumentation_scope() -> InstrumentationScope {
    InstrumentationScope { name: env!("CARGO_PKG_NAME").to_owned(), version: env!("CARGO_PKG_VERSION").to_owned(), ..InstrumentationScope::default() }
}

#[must_use]
pub fn resource_attributes(attributes: impl IntoIterator<Item = opentelemetry::KeyValue>) -> String {
    let reserved = const { &CONTROLS.add(b' ').add(b'"').add(b',').add(b';').add(b'=').add(b'%').add(b'\\') };
    let pairs = attributes.into_iter().map(|pair| format!("{}={}", utf8_percent_encode(pair.key.as_str(), reserved), utf8_percent_encode(&pair.value.as_str(), reserved)));
    pairs.collect::<Vec<_>>().join(",")
}

#[must_use]
pub fn log_record(at: Timestamp, severity: SeverityNumber, event: &str, body: String, attributes: impl IntoIterator<Item = opentelemetry::KeyValue>) -> LogRecord {
    LogRecord {
        time_unix_nano: unix_nanos(at),
        severity_number: severity.into(),
        severity_text: severity.as_str_name().trim_start_matches("SEVERITY_NUMBER_").to_owned(),
        event_name: event.to_owned(),
        body: Some(opentelemetry::Value::from(body).into()),
        attributes: Attributes::from(attributes).0,
        ..LogRecord::default()
    }
}

fn described(resource: Option<&Resource>) -> &[KeyValue] { resource.map_or(&[], |resource| &resource.attributes) }

pub(crate) fn decode_json<T: DeserializeOwned>(text: &[u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    let has_spelled = str::from_utf8(text).is_ok_and(|text| text.contains("\"NaN\"") || text.contains("Infinity\""));
    let numbered = has_spelled.then(|| read_json(text).ok().and_then(|message| from_proto_json(message, "").deserialized().ok())).flatten();
    numbered.map_or_else(|| read_json(text), Ok)
}

pub(crate) fn read_json<T: DeserializeOwned>(text: &[u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    let mut json = serde_json::Deserializer::from_slice(text);
    serde_path_to_error::deserialize(&mut json).and_then(|value| json.end().map(|()| value).map_err(|source| serde_path_to_error::Error::new(serde_path_to_error::Track::new().path(), source)))
}

fn encode_json(message: &impl Serialize) -> serde_json::Result<Vec<u8>> {
    let message = ciborium::Value::serialized(message).map_err(serde_json::Error::custom)?;
    serde_json::to_vec(&proto_json(message))
}

fn proto_json(message: ciborium::Value) -> serde_json::Value {
    match message {
        ciborium::Value::Map(members) => members.into_iter().filter(|(_, member)| !member.is_null()).filter_map(|(name, member)| Some((name.into_text().ok()?, proto_json(member)))).collect(),
        ciborium::Value::Array(items) => items.into_iter().map(proto_json).collect(),
        ciborium::Value::Text(text) => text.into(),
        ciborium::Value::Bool(flag) => flag.into(),
        ciborium::Value::Integer(number) => serde_json::Number::from_i128(number.into()).into(),
        ciborium::Value::Float(number) => serde_json::Number::from_f64(number).map_or_else(|| spelled(number).into(), Into::into),
        _ => serde_json::Value::Null,
    }
}

fn from_proto_json(message: ciborium::Value, name: &str) -> ciborium::Value {
    match message {
        ciborium::Value::Map(members) => members.into_iter().map(|(key, member)| (key.clone(), from_proto_json(member, key.as_text().unwrap_or_default()))).collect::<Vec<_>>().into(),
        ciborium::Value::Array(items) => items.into_iter().map(|item| from_proto_json(item, name)).collect::<Vec<_>>().into(),
        scalar if matches!(name, "asDouble" | "doubleValue" | "explicitBounds" | "max" | "min" | "quantile" | "sum" | "value" | "zeroThreshold") => {
            let number = match &scalar {
                ciborium::Value::Text(text) => [f64::NAN, f64::INFINITY, f64::NEG_INFINITY].into_iter().find(|number| spelled(*number) == text),
                ciborium::Value::Integer(whole) => i128::from(*whole).to_string().parse().ok(),
                _ => None,
            };
            number.map_or(scalar, Into::into)
        }
        other => other,
    }
}

const fn spelled(number: f64) -> &'static str {
    match number {
        f64::INFINITY => "Infinity",
        f64::NEG_INFINITY => "-Infinity",
        _ => "NaN",
    }
}

#[cfg(any(feature = "export", feature = "storage"))]
pub(crate) fn read(mut source: impl io::Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    source.read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub(crate) fn attribute<'attributes>(attributes: &'attributes [KeyValue], key: &str) -> Option<&'attributes Value> {
    attributes.iter().find(|candidate| candidate.key == key)?.value.as_ref()?.value.as_ref()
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

#[must_use]
pub fn text<'attributes>(attributes: &'attributes [KeyValue], key: &str) -> Option<&'attributes str> {
    match attribute(attributes, key)? {
        Value::StringValue(value) if !value.is_empty() => Some(value),
        _ => None,
    }
}

#[must_use]
pub fn unix_nanos(time: Timestamp) -> u64 { u64::try_from(time.as_nanosecond()).unwrap_or_default() }

#[must_use]
pub fn timestamp(nanos: u64) -> Option<Timestamp> { (nanos != 0).then(|| Timestamp::from_nanosecond(nanos.into()).ok()).flatten() }

#[must_use]
pub fn severity(log: &LogRecord) -> Option<&str> {
    let number = || log.severity_number().as_str_name().strip_prefix("SEVERITY_NUMBER_").filter(|name| *name != "UNSPECIFIED");
    Some(log.severity_text.as_str()).filter(|name| !name.is_empty()).or_else(number)
}

#[must_use]
pub fn record_time(log: &LogRecord, received: Timestamp) -> Timestamp { timestamp(log.time_unix_nano).or_else(|| timestamp(log.observed_time_unix_nano)).unwrap_or(received) }
