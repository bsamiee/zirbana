#[cfg(feature = "storage")]
use core::iter;
use std::borrow::Cow;

use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::common;
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, DataPointFlags, Exemplar, Gauge, Metric, NumberDataPoint, Sum, SummaryDataPoint};
use opentelemetry_proto::transform::common::tonic::Attributes;
use serde::Serialize;

use crate::signals::unix_nanos;

// --- [VALUES] --------------------------------------------------------------------------

const POPULATION: [&str; 2] = ["_count", "_sum"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Instrument {
    Counter,
    UpDownCounter,
    Gauge,
    Delta,
}

impl Instrument {
    const fn sum(is_monotonic: bool, temporality: AggregationTemporality) -> Self {
        match (temporality, is_monotonic) {
            (AggregationTemporality::Delta, _) => Self::Delta,
            (AggregationTemporality::Cumulative | AggregationTemporality::Unspecified, true) => Self::Counter,
            (AggregationTemporality::Cumulative | AggregationTemporality::Unspecified, false) => Self::UpDownCounter,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Series {
    pub time: Timestamp,
    pub start: Option<Timestamp>,
    pub name: &'static str,
    pub unit: &'static str,
}

impl Series {
    #[must_use]
    pub fn point(self, value: Value, attributes: impl IntoIterator<Item = KeyValue>) -> NumberDataPoint {
        NumberDataPoint {
            attributes: Attributes::from(attributes).0,
            time_unix_nano: unix_nanos(self.time),
            start_time_unix_nano: self.start.filter(|start| *start <= self.time).map_or_default(unix_nanos),
            value: Some(value),
            ..NumberDataPoint::default()
        }
    }

    #[must_use]
    pub fn metric(self, data_points: Vec<NumberDataPoint>, instrument: Instrument) -> Option<Metric> {
        let sum = |is_monotonic, temporality: AggregationTemporality, points| Data::Sum(Sum { data_points: points, is_monotonic, aggregation_temporality: temporality.into() });
        (!data_points.is_empty()).then(|| Metric {
            name: self.name.to_owned(),
            unit: self.unit.to_owned(),
            data: Some(match instrument {
                Instrument::Counter => sum(true, AggregationTemporality::Cumulative, data_points),
                Instrument::Delta => sum(true, AggregationTemporality::Delta, data_points),
                Instrument::UpDownCounter => sum(false, AggregationTemporality::Cumulative, data_points),
                Instrument::Gauge => Data::Gauge(Gauge { data_points }),
            }),
            ..Metric::default()
        })
    }

    #[must_use]
    pub fn reading(self, value: Value, instrument: Instrument) -> Option<Metric> { self.metric(vec![self.point(value, [])], instrument) }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Point<'metric> {
    pub time_unix_nano: u64,
    pub attributes: &'metric [common::v1::KeyValue],
    pub exemplars: &'metric [Exemplar],
    pub readings: Vec<Reading<'metric>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reading<'metric> {
    pub name: Cow<'metric, str>,
    pub unit: &'metric str,
    pub instrument: Instrument,
    pub quantile: Option<f64>,
    pub value: Option<f64>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::cast_precision_loss, reason = "OTLP numeric points hold a signed integer or a double")]
#[must_use]
pub fn number(value: u64) -> Value { i64::try_from(value).map_or(Value::AsDouble(value as f64), Value::AsInt) }

#[expect(clippy::cast_precision_loss, reason = "A reading compares and averages as a double")]
#[must_use]
pub fn points<'metric>(metric: &'metric Metric) -> Vec<Point<'metric>> {
    macro_rules! read {
        ($held:ident, $point:ident => $exemplars:expr, $readings:expr) => {
            $held
                .data_points
                .iter()
                .map(|$point| Point {
                    time_unix_nano: $point.time_unix_nano,
                    attributes: &$point.attributes,
                    exemplars: $exemplars,
                    readings: $readings
                        .into_iter()
                        .map(|held: Reading<'metric>| Reading { value: held.value.filter(|_| $point.flags & DataPointFlags::NoRecordedValueMask as u32 == 0), ..held })
                        .collect(),
                })
                .collect()
        };
    }
    let reading = |suffix: &str, unit, instrument, quantile, value| Reading {
        name: if suffix.is_empty() { Cow::Borrowed(&*metric.name) } else { Cow::Owned(format!("{}{suffix}", metric.name)) },
        unit,
        instrument,
        quantile,
        value,
    };
    let single = |instrument, point: &NumberDataPoint| {
        let value = point.value.map(|value| match value {
            Value::AsDouble(value) => value,
            Value::AsInt(value) => value as f64,
        });
        [reading("", &metric.unit, instrument, None, value)]
    };
    let population = |instrument, count: u64, sum| {
        let [counted, summed] = POPULATION;
        [reading(counted, "", instrument, None, Some(count as f64)), reading(summed, &metric.unit, instrument, None, sum)]
    };
    let quantiles = |point: &SummaryDataPoint| point.quantile_values.iter().map(|held| reading("", &metric.unit, Instrument::Gauge, Some(held.quantile), Some(held.value))).collect::<Vec<_>>();
    match &metric.data {
        None => Vec::new(),
        Some(Data::Gauge(gauge)) => read!(gauge, point => &point.exemplars, single(Instrument::Gauge, point)),
        Some(Data::Sum(sum)) => read!(sum, point => &point.exemplars, single(Instrument::sum(sum.is_monotonic, sum.aggregation_temporality()), point)),
        Some(Data::Histogram(histogram)) => read!(histogram, point => &point.exemplars, population(Instrument::sum(true, histogram.aggregation_temporality()), point.count, point.sum)),
        Some(Data::ExponentialHistogram(histogram)) => read!(histogram, point => &point.exemplars, population(Instrument::sum(true, histogram.aggregation_temporality()), point.count, point.sum)),
        Some(Data::Summary(summary)) => read!(summary, point => &[], population(Instrument::Counter, point.count, Some(point.sum)).into_iter().chain(quantiles(point))),
    }
}

#[cfg(feature = "storage")]
pub(crate) fn families(reading: &str) -> impl Iterator<Item = &str> { iter::chain([reading], POPULATION.iter().filter_map(|suffix| reading.strip_suffix(suffix))) }
