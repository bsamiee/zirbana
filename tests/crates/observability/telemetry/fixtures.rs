use core::num::NonZero;
use core::time::Duration;
use std::io;

use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue};
use opentelemetry_proto::tonic::metrics::v1::{Gauge, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, metric, number_data_point};
use opentelemetry_proto::tonic::resource::v1::Resource;
use tiny_http::Header;
use zirbana_telemetry::storage::Retention;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const DEADLINE: Duration = Duration::from_secs(8);
pub(crate) const PROTOBUF: &str = "application/x-protobuf";
pub(crate) const OPENMETRICS: &str = "application/openmetrics-text; version=1.0.0; charset=utf-8";

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn header(name: &str, value: &str) -> io::Result<Header> {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).map_err(|()| io::Error::other(format!("invalid {name} fixture header: {value}")))
}

pub(crate) fn media(value: &str) -> io::Result<Header> { header("Content-Type", value) }

pub(crate) fn request_header(request: &tiny_http::Request, name: &'static str) -> Option<String> {
    request.headers().iter().find(|header| header.field.equiv(name)).map(|header| header.value.as_str().to_owned())
}

pub(crate) fn attribute(key: &str, value: &str) -> KeyValue { KeyValue { key: key.to_owned(), value: Some(AnyValue { value: Some(Value::StringValue(value.to_owned())) }), ..KeyValue::default() } }

pub(crate) fn gauge(service: &str, points: impl IntoIterator<Item = (u64, i64)>) -> ExportMetricsServiceRequest {
    let data_points = points.into_iter().map(|(time_unix_nano, value)| NumberDataPoint { time_unix_nano, value: Some(number_data_point::Value::AsInt(value)), ..NumberDataPoint::default() }).collect();
    ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            resource: Some(Resource { attributes: vec![attribute("service.name", service)], ..Resource::default() }),
            scope_metrics: vec![ScopeMetrics {
                metrics: vec![Metric { name: "orders.pending".to_owned(), unit: "{order}".to_owned(), data: Some(metric::Data::Gauge(Gauge { data_points })), ..Metric::default() }],
                ..ScopeMetrics::default()
            }],
            ..ResourceMetrics::default()
        }],
    }
}

pub(crate) const fn retention() -> Retention { Retention { age: Duration::from_secs(60), batches: NonZero::<u32>::MAX, bytes: NonZero::<u64>::MAX } }
