use core::iter;
use std::{borrow::Cow, collections::BTreeMap};

use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::{
    AggregationTemporality, DataPointFlags, Exemplar, ExponentialHistogramDataPoint, Gauge, HistogramDataPoint, Metric, NumberDataPoint, Sum, SummaryDataPoint, metric::Data, number_data_point::Value,
};
use opentelemetry_proto::{tonic::common, transform::common::tonic::Attributes};
use serde::{Deserialize, Serialize};

use crate::{Histogram, signals::unix_nanos};

// --- [VALUES] --------------------------------------------------------------------------

const POPULATION: [&str; 2] = ["_count", "_sum"];

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, strum::IntoStaticStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum Instrument {
    Counter,
    UpDownCounter,
    Gauge,
    Delta,
    UpDownDelta,
}

impl Instrument {
    const SUMS: [(Self, AggregationTemporality, bool); 4] = [
        (Self::Counter, AggregationTemporality::Cumulative, true),
        (Self::UpDownCounter, AggregationTemporality::Cumulative, false),
        (Self::Delta, AggregationTemporality::Delta, true),
        (Self::UpDownDelta, AggregationTemporality::Delta, false),
    ];

    pub(crate) fn data(self, data_points: Vec<NumberDataPoint>) -> Data {
        match self.temporality() {
            Some((temporality, is_monotonic)) => Data::Sum(Sum { data_points, aggregation_temporality: temporality.into(), is_monotonic }),
            None => Data::Gauge(Gauge { data_points }),
        }
    }

    fn sum(is_monotonic: bool, temporality: AggregationTemporality) -> Self {
        Self::SUMS.into_iter().find(|(_, period, rises)| (*period, *rises) == (temporality, is_monotonic)).map_or(Self::Gauge, |(instrument, ..)| instrument)
    }

    fn temporality(self) -> Option<(AggregationTemporality, bool)> {
        Self::SUMS.into_iter().find(|(instrument, ..)| *instrument == self).map(|(_, temporality, is_monotonic)| (temporality, is_monotonic))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Series {
    pub name: Cow<'static, str>,
    pub unit: Cow<'static, str>,
    pub instrument: Instrument,
}

#[derive(Debug, Clone, Copy)]
pub struct Observation {
    pub time: Timestamp,
    pub start: Option<Timestamp>,
}

impl Observation {
    pub fn points<Name: Into<Cow<'static, str>>>(
        self,
        attributes: impl IntoIterator<Item = KeyValue>,
        readings: impl IntoIterator<Item = (Name, Name, Instrument, Option<Value>)>,
    ) -> impl Iterator<Item = (Series, NumberDataPoint)> {
        let attributes = Attributes::from(attributes).0;
        readings.into_iter().filter_map(move |(name, unit, instrument, value)| {
            let is_counted = instrument.temporality().is_some_and(|sum| sum != (AggregationTemporality::Cumulative, false));
            let start = self.start.filter(|start| is_counted && *start <= self.time);
            let point = NumberDataPoint {
                value: Some(value?),
                attributes: attributes.clone(),
                time_unix_nano: unix_nanos(self.time),
                start_time_unix_nano: start.map_or_default(unix_nanos),
                ..NumberDataPoint::default()
            };
            Some((Series { name: name.into(), unit: unit.into(), instrument }, point))
        })
    }

    pub fn states<'state>(
        self,
        name: &'static str,
        unit: &'static str,
        key: &'static str,
        known: &[&'state str],
        current: impl IntoIterator<Item = &'state str>,
    ) -> impl Iterator<Item = (Series, NumberDataPoint)> {
        let mut counts = known.iter().map(|state| (*state, 0)).collect::<BTreeMap<_, u64>>();
        current.into_iter().for_each(|state| *counts.entry(state).or_default() += 1);
        counts.into_iter().flat_map(move |(state, count)| self.points([KeyValue::new(key, state.to_owned())], [(name, unit, Instrument::UpDownCounter, Some(number(count)))]))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point<'metric> {
    pub time_unix_nano: u64,
    pub start_time_unix_nano: u64,
    pub attributes: &'metric [common::v1::KeyValue],
    pub exemplars: &'metric [Exemplar],
    pub(crate) metric: &'metric Metric,
    instrument: Instrument,
    is_recorded: bool,
    measurement: Measurement<'metric>,
}

impl<'metric> Point<'metric> {
    #[expect(clippy::cast_precision_loss, reason = "A reading compares and averages as a double")]
    pub fn readings(self) -> impl Iterator<Item = Reading<'metric>> {
        let (metric, unit, [counted, summed]) = (self.metric.name.as_str(), self.metric.unit.as_str(), POPULATION);
        let population = |count, sum: Option<f64>| [Some((counted, "", Some(number(count)))), Some((summed, unit, sum.map(Value::AsDouble)))];
        let (whole, quantiles) = match self.measurement {
            Measurement::Number(value) => ([Some(("", unit, value)), None], [].as_slice()),
            Measurement::Explicit(point) => (population(point.count, point.sum), [].as_slice()),
            Measurement::Exponential(point) => (population(point.count, point.sum), [].as_slice()),
            Measurement::Summary(point) => (population(point.count, Some(point.sum)), point.quantile_values.as_slice()),
        };
        let whole = whole.into_iter().flatten().map(move |(suffix, measure, value)| (suffix, measure, self.instrument, None, value));
        let quantiles = quantiles.iter().map(move |share| ("", unit, Instrument::Gauge, Some(share.quantile), Some(Value::AsDouble(share.value))));
        whole.chain(quantiles).map(move |(suffix, measure, instrument, quantile, value)| {
            let name = if suffix.is_empty() { metric.into() } else { format!("{metric}{suffix}").into() };
            let value = value.filter(|_| self.is_recorded).map(|value| match value {
                Value::AsDouble(value) => value,
                Value::AsInt(value) => value as f64,
            });
            Reading { point: self, name, unit: measure, instrument, quantile, value }
        })
    }

    pub fn distribution(self) -> Option<Reading<'metric, Histogram>> {
        let histogram = match self.measurement {
            Measurement::Explicit(point) => Histogram::explicit(point),
            Measurement::Exponential(point) => Histogram::exponential(point),
            Measurement::Number(_) | Measurement::Summary(_) => return None,
        };
        let value = histogram.filter(|_| self.is_recorded);
        Some(Reading { point: self, name: self.metric.name.as_str().into(), unit: &self.metric.unit, instrument: self.instrument, quantile: None, value })
    }

    fn nth(metric: &'metric Metric, index: usize) -> Option<Self> {
        macro_rules! read {
            ($data:ident, $instrument:expr, $point:ident => $exemplars:expr, $measurement:expr) => {
                $data.data_points.get(index).map(|$point| Self {
                    time_unix_nano: $point.time_unix_nano,
                    start_time_unix_nano: $point.start_time_unix_nano,
                    attributes: &$point.attributes,
                    exemplars: $exemplars,
                    metric,
                    instrument: $instrument,
                    is_recorded: $point.flags & DataPointFlags::NoRecordedValueMask as u32 == 0,
                    measurement: $measurement,
                })
            };
        }
        match metric.data.as_ref()? {
            Data::Gauge(data) => read!(data, Instrument::Gauge, point => &point.exemplars, Measurement::Number(point.value)),
            Data::Sum(data) => read!(data, Instrument::sum(data.is_monotonic, data.aggregation_temporality()), point => &point.exemplars, Measurement::Number(point.value)),
            Data::Histogram(data) => read!(data, Instrument::sum(true, data.aggregation_temporality()), point => &point.exemplars, Measurement::Explicit(point)),
            Data::ExponentialHistogram(data) => read!(data, Instrument::sum(true, data.aggregation_temporality()), point => &point.exemplars, Measurement::Exponential(point)),
            Data::Summary(data) => read!(data, Instrument::Counter, point => &[], Measurement::Summary(point)),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reading<'metric, V = f64> {
    pub point: Point<'metric>,
    pub name: Cow<'metric, str>,
    pub unit: &'metric str,
    pub instrument: Instrument,
    pub quantile: Option<f64>,
    pub value: Option<V>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Measurement<'metric> {
    Number(Option<Value>),
    Explicit(&'metric HistogramDataPoint),
    Exponential(&'metric ExponentialHistogramDataPoint),
    Summary(&'metric SummaryDataPoint),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

macro_rules! metric_data_points {
    ($($metric:ident = $data:expr),+ => $points:expr $(, _ => $apart:expr)?) => {
        match ($($data,)+) {
            ($(opentelemetry_proto::tonic::metrics::v1::metric::Data::Gauge($metric),)+) => $points,
            ($(opentelemetry_proto::tonic::metrics::v1::metric::Data::Sum($metric),)+) => $points,
            ($(opentelemetry_proto::tonic::metrics::v1::metric::Data::Histogram($metric),)+) => $points,
            ($(opentelemetry_proto::tonic::metrics::v1::metric::Data::ExponentialHistogram($metric),)+) => $points,
            ($(opentelemetry_proto::tonic::metrics::v1::metric::Data::Summary($metric),)+) => $points,
            $(_ => $apart,)?
        }
    };
}

#[expect(clippy::cast_precision_loss, reason = "OTLP numeric points hold a signed integer or a double")]
pub fn number(value: u64) -> Value { i64::try_from(value).map_or(Value::AsDouble(value as f64), Value::AsInt) }

pub fn metrics(points: impl IntoIterator<Item = (Series, NumberDataPoint)>) -> Vec<Metric> {
    let mut grouped = BTreeMap::<_, Vec<_>>::new();
    points.into_iter().for_each(|(series, point)| grouped.entry(series).or_default().push(point));
    grouped
        .into_iter()
        .map(|(Series { name, unit, instrument }, data_points)| Metric { name: name.into_owned(), unit: unit.into_owned(), data: Some(instrument.data(data_points)), ..Metric::default() })
        .collect()
}

pub fn points(metric: &Metric) -> impl Iterator<Item = Point<'_>> { (0..).map_while(move |index| Point::nth(metric, index)) }
pub fn families(reading: &str) -> impl Iterator<Item = &str> { iter::once(reading).chain(POPULATION.iter().filter_map(|suffix| reading.strip_suffix(suffix))) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use metric_data_points;
