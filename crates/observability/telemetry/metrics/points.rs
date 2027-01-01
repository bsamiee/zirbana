use core::iter;
use std::{borrow::Cow, collections::BTreeMap};

use jiff::Timestamp;
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::{
    AggregationTemporality, DataPointFlags, Exemplar, ExponentialHistogramDataPoint, Gauge, HistogramDataPoint, Metric, NumberDataPoint, Sum, SummaryDataPoint, metric::Data, number_data_point::Value,
};

use super::{Instrument, Measurement};
use crate::Histogram;
use crate::signals::{attributes::key_value, unix_nanos};

// --- [VALUES] --------------------------------------------------------------------------

const POPULATION: [&str; 2] = ["_count", "_sum"];

// --- [TYPES] ---------------------------------------------------------------------------

impl Instrument {
    const SUMS: [(Self, AggregationTemporality, bool); 4] = [
        (Self::Counter, AggregationTemporality::Cumulative, true),
        (Self::UpDownCounter, AggregationTemporality::Cumulative, false),
        (Self::Delta, AggregationTemporality::Delta, true),
        (Self::UpDownDelta, AggregationTemporality::Delta, false),
    ];

    pub(crate) fn data(self, data_points: Vec<NumberDataPoint>) -> Data {
        match Self::SUMS.into_iter().find(|(instrument, ..)| *instrument == self) {
            Some((_, temporality, is_monotonic)) => Data::Sum(Sum { data_points, aggregation_temporality: temporality.into(), is_monotonic }),
            None => Data::Gauge(Gauge { data_points }),
        }
    }

    fn sum(is_monotonic: bool, temporality: AggregationTemporality) -> Self {
        Self::SUMS.into_iter().find(|(_, period, rises)| (*period, *rises) == (temporality, is_monotonic)).map_or(Self::Gauge, |(instrument, ..)| instrument)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point<'metric> {
    pub time_unix_nano: u64,
    pub start_time_unix_nano: u64,
    pub attributes: &'metric [KeyValue],
    pub exemplars: &'metric [Exemplar],
    pub(crate) metric: &'metric Metric,
    instrument: Instrument,
    is_recorded: bool,
    data: DataPoint<'metric>,
}

impl<'metric> Point<'metric> {
    #[expect(clippy::cast_precision_loss, reason = "A reading compares and averages as a double")]
    pub fn readings(self) -> impl Iterator<Item = Reading<'metric>> {
        let (metric, unit, [counted, summed]) = (self.metric.name.as_str(), self.metric.unit.as_str(), POPULATION);
        let population = |count: u64, sum| [Some((counted, "", Some(count as f64))), Some((summed, unit, sum))];
        let number = |value| match value {
            Value::AsDouble(number) => number,
            Value::AsInt(count) => count as f64,
        };
        let (whole, quantiles) = match self.data {
            DataPoint::Number(value) => ([Some(("", unit, value.map(number))), None], [].as_slice()),
            DataPoint::Explicit(point) => (population(point.count, point.sum), [].as_slice()),
            DataPoint::Exponential(point) => (population(point.count, point.sum), [].as_slice()),
            DataPoint::Summary(point) => (population(point.count, Some(point.sum)), point.quantile_values.as_slice()),
        };
        let whole = whole.into_iter().flatten().map(move |(suffix, measure, value)| (suffix, measure, self.instrument, None, value));
        let quantiles = quantiles.iter().map(move |share| ("", unit, Instrument::Gauge, Some(share.quantile), Some(share.value)));
        whole.chain(quantiles).map(move |(suffix, measure, instrument, quantile, value)| {
            let name = if suffix.is_empty() { metric.into() } else { format!("{metric}{suffix}").into() };
            Reading { point: self, name, unit: measure, instrument, quantile, value: value.filter(|_| self.is_recorded) }
        })
    }

    pub fn distribution(self) -> Option<Reading<'metric, Histogram>> {
        let histogram = match self.data {
            DataPoint::Explicit(point) => Histogram::explicit(point),
            DataPoint::Exponential(point) => Histogram::exponential(point),
            DataPoint::Number(_) | DataPoint::Summary(_) => return None,
        };
        let value = histogram.filter(|_| self.is_recorded);
        Some(Reading { point: self, name: self.metric.name.as_str().into(), unit: &self.metric.unit, instrument: self.instrument, quantile: None, value })
    }

    fn nth(metric: &'metric Metric, index: usize) -> Option<Self> {
        let series = metric.data.as_ref()?;
        let (instrument, exemplars, data) = match series {
            Data::Gauge(data) => data.data_points.get(index).map(|point| (Instrument::Gauge, point.exemplars.as_slice(), DataPoint::Number(point.value))),
            Data::Sum(data) =>
                data.data_points.get(index).map(|point| (Instrument::sum(data.is_monotonic, data.aggregation_temporality()), point.exemplars.as_slice(), DataPoint::Number(point.value))),
            Data::Histogram(data) => data.data_points.get(index).map(|point| (Instrument::sum(true, data.aggregation_temporality()), point.exemplars.as_slice(), DataPoint::Explicit(point))),
            Data::ExponentialHistogram(data) =>
                data.data_points.get(index).map(|point| (Instrument::sum(true, data.aggregation_temporality()), point.exemplars.as_slice(), DataPoint::Exponential(point))),
            Data::Summary(data) => data.data_points.get(index).map(|point| (Instrument::Counter, [].as_slice(), DataPoint::Summary(point))),
        }?;
        metric_data_points!(series = series => series.data_points.get(index).map(|point| Self {
            time_unix_nano: point.time_unix_nano,
            start_time_unix_nano: point.start_time_unix_nano,
            attributes: &point.attributes,
            exemplars,
            metric,
            instrument,
            is_recorded: point.flags & DataPointFlags::NoRecordedValueMask as u32 == 0,
            data,
        }))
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
enum DataPoint<'metric> {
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

pub fn metrics(time: Timestamp, start: Option<Timestamp>, measurements: impl IntoIterator<Item = Option<Measurement>>) -> Vec<Metric> {
    let mut series = BTreeMap::<_, Vec<_>>::new();
    measurements.into_iter().flatten().for_each(|Measurement { name, unit, instrument, value, attributes, start: own }| {
        let start = own.or(start.filter(|_| !matches!(instrument, Instrument::UpDownCounter | Instrument::Gauge)));
        let point = NumberDataPoint {
            value: value.as_i64().map(Value::AsInt).or_else(|| value.as_f64().map(Value::AsDouble)),
            attributes: attributes.into_iter().map(key_value).collect(),
            time_unix_nano: unix_nanos(time),
            start_time_unix_nano: start.filter(|start| *start <= time).map_or_default(unix_nanos),
            ..NumberDataPoint::default()
        };
        series.entry((name, unit, instrument)).or_default().push(point);
    });
    let metrics =
        series.into_iter().map(|((name, unit, instrument), data_points)| Metric { name: name.into_owned(), unit: unit.into_owned(), data: Some(instrument.data(data_points)), ..Metric::default() });
    metrics.collect()
}

pub fn points(metric: &Metric) -> impl Iterator<Item = Point<'_>> { (0..).map_while(move |index| Point::nth(metric, index)) }
pub fn families(reading: &str) -> impl Iterator<Item = &str> { iter::once(reading).chain(POPULATION.iter().filter_map(|suffix| reading.strip_suffix(suffix))) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use metric_data_points;
