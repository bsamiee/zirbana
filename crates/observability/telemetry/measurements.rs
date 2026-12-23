#[cfg(any(feature = "docker", feature = "postgres"))]
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, Gauge, Metric, NumberDataPoint, Sum};
use opentelemetry_proto::transform::common::tonic::Attributes;

#[cfg(any(feature = "docker", feature = "postgres"))]
use crate::otlp::unix_nanos;

#[derive(Clone, Copy)]
pub(crate) struct Series {
    pub time: u64,
    pub start: u64,
    pub name: &'static str,
    pub unit: &'static str,
}

impl Series {
    #[cfg(any(feature = "docker", feature = "postgres"))]
    pub(crate) fn since(self, start: Option<Timestamp>) -> Self { Self { start: start.and_then(unix_nanos).filter(|at| *at < self.time).unwrap_or_default(), ..self } }

    pub(crate) fn metric(self, data_points: Vec<NumberDataPoint>, monotonic: Option<bool>) -> Option<Metric> {
        (!data_points.is_empty()).then(|| Metric {
            name: self.name.to_owned(),
            unit: self.unit.to_owned(),
            data: Some(match monotonic {
                Some(is_monotonic) => Data::Sum(Sum { data_points, is_monotonic, aggregation_temporality: AggregationTemporality::Cumulative.into() }),
                None => Data::Gauge(Gauge { data_points }),
            }),
            ..Metric::default()
        })
    }

    pub(crate) fn reading(self, value: Value, kind: Option<bool>) -> Option<Metric> { self.metric(vec![self.point(value, [])], kind) }

    #[cfg(feature = "docker")]
    pub(crate) fn directions(self, subject: &'static str, direction: &'static str, readings: impl Iterator<Item = (String, [(&'static str, Option<u64>); 2])>) -> Option<Metric> {
        self.metric(
            readings
                .flat_map(|(name, counts)| {
                    counts.into_iter().filter_map(move |(label, value)| Some(self.point(number(value?), [KeyValue::new(subject, name.clone()), KeyValue::new(direction, label)])))
                })
                .collect(),
            Some(true),
        )
    }

    pub(crate) fn point(self, value: Value, attributes: impl IntoIterator<Item = KeyValue>) -> NumberDataPoint {
        NumberDataPoint { attributes: Attributes::from(attributes).0, time_unix_nano: self.time, start_time_unix_nano: self.start, value: Some(value), ..NumberDataPoint::default() }
    }
}

#[expect(clippy::cast_precision_loss, reason = "OTLP numeric points hold a signed integer or a double")]
pub(crate) fn number(value: u64) -> Value { i64::try_from(value).map_or(Value::AsDouble(value as f64), Value::AsInt) }
