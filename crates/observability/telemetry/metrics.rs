#[cfg(feature = "storage")]
use core::iter;
use std::borrow::Cow;
use std::collections::BTreeMap;

use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::common;
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::metrics::v1::summary_data_point::ValueAtQuantile;
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, DataPointFlags, Exemplar, Gauge, Metric, NumberDataPoint, Sum};
use opentelemetry_proto::transform::common::tonic::Attributes;
use serde::Serialize;

use crate::signals::unix_nanos;

// --- [VALUES] --------------------------------------------------------------------------

const POPULATION: [&str; 2] = ["_count", "_sum"];

const SUMS: [(Instrument, AggregationTemporality, bool); 4] = [
    (Instrument::Counter, AggregationTemporality::Cumulative, true),
    (Instrument::UpDownCounter, AggregationTemporality::Cumulative, false),
    (Instrument::Delta, AggregationTemporality::Delta, true),
    (Instrument::UpDownDelta, AggregationTemporality::Delta, false),
];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Instrument {
    Counter,
    UpDownCounter,
    Gauge,
    Delta,
    UpDownDelta,
}

impl Instrument {
    fn sum(is_monotonic: bool, temporality: AggregationTemporality) -> Self {
        SUMS.into_iter().find(|(_, held, rises)| (*held, *rises) == (temporality, is_monotonic)).map_or(Self::Gauge, |(instrument, ..)| instrument)
    }

    fn data(self, data_points: Vec<NumberDataPoint>) -> Data {
        match SUMS.into_iter().find(|(instrument, ..)| *instrument == self) {
            Some((_, temporality, is_monotonic)) => Data::Sum(Sum { data_points, aggregation_temporality: temporality.into(), is_monotonic }),
            None => Data::Gauge(Gauge { data_points }),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Series {
    pub time: Timestamp,
    pub start: Option<Timestamp>,
    pub name: &'static str,
    pub unit: &'static str,
    pub instrument: Instrument,
}

impl Series {
    #[must_use]
    pub fn point(self, value: Value, attributes: impl IntoIterator<Item = KeyValue>) -> (Self, NumberDataPoint) {
        let point = NumberDataPoint {
            attributes: Attributes::from(attributes).0,
            time_unix_nano: unix_nanos(self.time),
            start_time_unix_nano: self.start.filter(|start| *start <= self.time).map_or_default(unix_nanos),
            value: Some(value),
            ..NumberDataPoint::default()
        };
        (self, point)
    }

    pub fn states<'state>(self, key: &'static str, known: &[&'state str], held: impl IntoIterator<Item = &'state str>) -> impl Iterator<Item = (Self, NumberDataPoint)> {
        let mut counts = known.iter().map(|state| (*state, 0)).collect::<BTreeMap<_, u64>>();
        held.into_iter().for_each(|state| *counts.entry(state).or_default() += 1);
        counts.into_iter().map(move |(state, count)| self.point(number(count), [KeyValue::new(key, state.to_owned())]))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point<'metric> {
    pub time_unix_nano: u64,
    pub start_time_unix_nano: u64,
    pub attributes: &'metric [common::v1::KeyValue],
    pub exemplars: &'metric [Exemplar],
    metric: &'metric Metric,
    instrument: Instrument,
    is_recorded: bool,
    count: Option<u64>,
    total: Option<Value>,
    quantiles: &'metric [ValueAtQuantile],
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reading<'metric> {
    pub point: Point<'metric>,
    pub name: Cow<'metric, str>,
    pub unit: &'metric str,
    pub instrument: Instrument,
    pub quantile: Option<f64>,
    pub value: Option<f64>,
}

impl<'metric> Point<'metric> {
    fn nth(metric: &'metric Metric, index: usize) -> Option<Self> {
        macro_rules! read {
            ($held:ident, $instrument:expr, $point:ident => $exemplars:expr, $count:expr, $total:expr, $quantiles:expr) => {
                $held.data_points.get(index).map(|$point| Self {
                    time_unix_nano: $point.time_unix_nano,
                    start_time_unix_nano: $point.start_time_unix_nano,
                    attributes: &$point.attributes,
                    exemplars: $exemplars,
                    metric,
                    instrument: $instrument,
                    is_recorded: $point.flags & DataPointFlags::NoRecordedValueMask as u32 == 0,
                    count: $count,
                    total: $total,
                    quantiles: $quantiles,
                })
            };
        }
        match metric.data.as_ref()? {
            Data::Gauge(held) => read!(held, Instrument::Gauge, point => &point.exemplars, None, point.value, &[]),
            Data::Sum(held) => read!(held, Instrument::sum(held.is_monotonic, held.aggregation_temporality()), point => &point.exemplars, None, point.value, &[]),
            Data::Histogram(held) => read!(held, Instrument::sum(true, held.aggregation_temporality()), point => &point.exemplars, Some(point.count), point.sum.map(Value::AsDouble), &[]),
            Data::ExponentialHistogram(held) => read!(held, Instrument::sum(true, held.aggregation_temporality()), point => &point.exemplars, Some(point.count), point.sum.map(Value::AsDouble), &[]),
            Data::Summary(held) => read!(held, Instrument::Counter, point => &[], Some(point.count), Some(Value::AsDouble(point.sum)), &point.quantile_values),
        }
    }

    #[expect(clippy::cast_precision_loss, reason = "A reading compares and averages as a double")]
    pub fn readings(self) -> impl Iterator<Item = Reading<'metric>> {
        let (metric, whole_unit) = (self.metric.name.as_str(), self.metric.unit.as_str());
        let reading = move |name, unit, instrument, quantile, value: Option<Value>| {
            let value = value.filter(|_| self.is_recorded).map(|value| match value {
                Value::AsDouble(value) => value,
                Value::AsInt(value) => value as f64,
            });
            Reading { point: self, name, unit, instrument, quantile, value }
        };
        let whole = self.count.map_or_else(
            || [Some(reading(Cow::Borrowed(metric), whole_unit, self.instrument, None, self.total)), None],
            |count| {
                let [counted, summed] = POPULATION.map(|suffix| Cow::<str>::Owned(format!("{metric}{suffix}")));
                [(counted, "", Some(number(count))), (summed, whole_unit, self.total)].map(|(name, unit, value)| Some(reading(name, unit, self.instrument, None, value)))
            },
        );
        let quantiles = self.quantiles.iter().map(move |held| reading(Cow::Borrowed(metric), whole_unit, Instrument::Gauge, Some(held.quantile), Some(Value::AsDouble(held.value))));
        whole.into_iter().flatten().chain(quantiles)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::cast_precision_loss, reason = "OTLP numeric points hold a signed integer or a double")]
#[must_use]
pub fn number(value: u64) -> Value { i64::try_from(value).map_or(Value::AsDouble(value as f64), Value::AsInt) }

#[must_use]
pub fn metrics(points: impl IntoIterator<Item = (Series, NumberDataPoint)>) -> Vec<Metric> {
    let mut grouped = Vec::<(Series, Vec<NumberDataPoint>)>::new();
    for (series, point) in points {
        match grouped.iter_mut().find(|(held, _)| (held.name, held.unit, held.instrument) == (series.name, series.unit, series.instrument)) {
            Some((_, held)) => held.push(point),
            None => grouped.push((series, vec![point])),
        }
    }
    grouped.into_iter().map(|(Series { name, unit, instrument, .. }, held)| Metric { name: name.to_owned(), unit: unit.to_owned(), data: Some(instrument.data(held)), ..Metric::default() }).collect()
}

pub fn points(metric: &Metric) -> impl Iterator<Item = Point<'_>> { (0..).map_while(move |index| Point::nth(metric, index)) }

#[cfg(feature = "storage")]
pub(crate) fn families(reading: &str) -> impl Iterator<Item = &str> { iter::once(reading).chain(POPULATION.iter().filter_map(|suffix| reading.strip_suffix(suffix))) }
