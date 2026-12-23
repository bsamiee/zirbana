#[cfg(feature = "prometheus")]
pub mod prometheus;

use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, Gauge, Metric, NumberDataPoint, Sum};
use opentelemetry_proto::transform::common::tonic::Attributes;

use crate::signals::unix_nanos;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Instrument {
    Counter,
    UpDownCounter,
    Gauge,
}

#[derive(Debug, Clone, Copy)]
pub struct Series {
    pub time: u64,
    pub start: u64,
    pub name: &'static str,
    pub unit: &'static str,
}

impl Series {
    #[must_use]
    pub fn since(self, start: Option<Timestamp>) -> Self { Self { start: start.and_then(unix_nanos).filter(|at| *at < self.time).unwrap_or_default(), ..self } }

    #[must_use]
    pub fn point(self, value: Value, attributes: impl IntoIterator<Item = KeyValue>) -> NumberDataPoint {
        NumberDataPoint { attributes: Attributes::from(attributes).0, time_unix_nano: self.time, start_time_unix_nano: self.start, value: Some(value), ..NumberDataPoint::default() }
    }

    #[must_use]
    pub fn metric(self, data_points: Vec<NumberDataPoint>, instrument: Instrument) -> Option<Metric> {
        let sum = |is_monotonic, points| Data::Sum(Sum { data_points: points, is_monotonic, aggregation_temporality: AggregationTemporality::Cumulative.into() });
        (!data_points.is_empty()).then(|| Metric {
            name: self.name.to_owned(),
            unit: self.unit.to_owned(),
            data: Some(match instrument {
                Instrument::Counter => sum(true, data_points),
                Instrument::UpDownCounter => sum(false, data_points),
                Instrument::Gauge => Data::Gauge(Gauge { data_points }),
            }),
            ..Metric::default()
        })
    }

    #[must_use]
    pub fn reading(self, value: Value, instrument: Instrument) -> Option<Metric> { self.metric(vec![self.point(value, [])], instrument) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::cast_precision_loss, reason = "OTLP numeric points hold a signed integer or a double")]
#[must_use]
pub fn number(value: u64) -> Value { i64::try_from(value).map_or(Value::AsDouble(value as f64), Value::AsInt) }
