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
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde::{Deserialize, Serialize};

use crate::Protocol;
#[cfg(feature = "storage")]
use crate::metrics::metric_data_points;
use crate::metrics::points;

// --- [TYPES] ---------------------------------------------------------------------------

macro_rules! signals {
    ($($module:ident: $signal:ident($request:ident, $service:literal) $groups:ident: $group:ident, $scopes:ident: $scope:ident, $records:ident: $record:ident if $kept:expr),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, strum::IntoStaticStr, strum::Display, strum::EnumString, strum::VariantArray)]
        #[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "TelemetrySignal"))]
        #[serde(rename_all = "snake_case")]
        #[strum(serialize_all = "snake_case")]
        pub enum Signal { $($signal),+ }

        #[cfg(feature = "export")]
        impl Signal {
            pub(crate) const fn grpc_path(self) -> &'static str { match self { $(Self::$signal => concat!("/opentelemetry.proto.collector.", stringify!($module), ".v1.", $service, "/Export")),+ } }
        }

        #[derive(Debug, Clone, Serialize, Deserialize)]
        #[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
        #[serde(tag = "signal", content = "data", rename_all = "snake_case")]
        pub enum Batch { $($signal(#[cfg_attr(feature = "schema", schemars(with = "serde_json::Value"))] $module::v1::$request)),+ }

        impl Batch {
            #[must_use]
            pub const fn signal(&self) -> Signal { match self { $(Self::$signal(_) => Signal::$signal),+ } }

            pub fn decode(signal: Signal, protocol: Protocol, bytes: &[u8]) -> Result<Self, Box<dyn Error + Send + Sync>> {
                let batch = match signal { $(Signal::$signal => Self::$signal(protocol.decode(bytes)?)),+ };
                match (protocol == Protocol::HttpJson).then(|| batch.metrics().find(|(_, metric)| metric.data.is_none())).flatten() {
                    Some((_, metric)) => Err(format!("metric `{}` holds no data that can be read", metric.name).into()),
                    None => Ok(batch),
                }
            }

            pub fn encode(&self, protocol: Protocol) -> serde_json::Result<Vec<u8>> { match self { $(Self::$signal(request) => protocol.encode(request)),+ } }

            $(pub fn $records(&self) -> impl Iterator<Item = (&[KeyValue], &$record)> {
                match self { Self::$signal(request) => request.$groups.as_slice(), _ => &[] }
                    .iter()
                    .flat_map(|group| group.$scopes.iter().flat_map(|scope| &scope.$records).map(move |record| (described(group.resource.as_ref()), record)))
            })+

            #[cfg(feature = "storage")]
            pub(crate) fn retain(&mut self, mut held: impl FnMut() -> bool) {
                match self { $(Self::$signal(request) => request.$groups.retain_mut(|group| {
                    let is_kept: fn(&mut $record, &mut dyn FnMut() -> bool) -> bool = $kept;
                    group.$scopes.retain_mut(|scope| {
                        scope.$records.retain_mut(|record| is_kept(record, &mut held));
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
    metrics: Metrics(ExportMetricsServiceRequest, "MetricsService") resource_metrics: ResourceMetrics, scope_metrics: ScopeMetrics, metrics: Metric if |metric, held| {
        metric.data.as_mut().is_some_and(|data| metric_data_points!(series = data => {
            series.data_points.retain(|_| held());
            !series.data_points.is_empty()
        }))
    },
    logs: Logs(ExportLogsServiceRequest, "LogsService") resource_logs: ResourceLogs, scope_logs: ScopeLogs, log_records: LogRecord if |_, held| held(),
    trace: Traces(ExportTraceServiceRequest, "TraceService") resource_spans: ResourceSpans, scope_spans: ScopeSpans, spans: Span if |_, held| held(),
);

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Batch {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Metrics(_) => self.metrics().all(|(_, metric)| points(metric).next().is_none()),
            Self::Logs(_) => self.log_records().next().is_none(),
            Self::Traces(_) => self.spans().next().is_none(),
        }
    }

    #[must_use]
    pub fn record_count(&self) -> usize {
        match self {
            Self::Metrics(_) => self.metrics().flat_map(|(_, metric)| points(metric)).count(),
            Self::Logs(_) => self.log_records().count(),
            Self::Traces(_) => self.spans().count(),
        }
    }
}

pub(crate) fn instrumentation_scope() -> InstrumentationScope {
    InstrumentationScope { name: env!("CARGO_PKG_NAME").to_owned(), version: env!("CARGO_PKG_VERSION").to_owned(), ..InstrumentationScope::default() }
}

pub(crate) const RESERVED: &AsciiSet = &CONTROLS.add(b' ').add(b'"').add(b',').add(b';').add(b'=').add(b'%').add(b'\\');

#[must_use]
pub fn resource_attributes(attributes: impl IntoIterator<Item = opentelemetry::KeyValue>) -> String {
    let pairs = attributes.into_iter().map(|pair| format!("{}={}", utf8_percent_encode(pair.key.as_str(), RESERVED), utf8_percent_encode(&pair.value.as_str(), RESERVED)));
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

#[cfg(any(feature = "export", feature = "storage"))]
pub(crate) fn read(mut source: impl io::Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    source.read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(any(feature = "export", feature = "prometheus"))]
pub(crate) fn excerpt(text: &str) -> Option<String> {
    let text = text.trim();
    let (kept, _) = text.split_at(text.floor_char_boundary(4096));
    (!kept.is_empty()).then(|| kept.to_owned())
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
