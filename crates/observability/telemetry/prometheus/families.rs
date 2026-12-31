use std::collections::BTreeMap;

use itertools::{Either, Itertools};
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, DataPointFlags, ExponentialHistogram, Histogram, Metric, NumberDataPoint, Summary};
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::attribute::{SERVICE_INSTANCE_ID, SERVICE_NAME};
use prometheus_scraper::borrowed::{self, LabelPair, MetricFamily, MetricValue};
use prometheus_scraper::owned::{MetricType, Number, Timestamp, UnsignedNumber};

use super::exposition::Exposition;
use super::histograms::{self, exemplars};
use super::{FamilyError, SeriesFault, Target};
use crate::metrics::{Instrument, metric_data_points, number};
use crate::signals::text;

// --- [VALUES] --------------------------------------------------------------------------

const UNITS: [&[(&str, &str)]; 4] = [
    &[("days", "d"), ("hours", "h"), ("minutes", "min"), ("seconds", "s"), ("milliseconds", "ms"), ("microseconds", "us"), ("nanoseconds", "ns")],
    &[("bytes", "By"), ("kibibytes", "KiBy"), ("mebibytes", "MiBy"), ("gibibytes", "GiBy"), ("tebibytes", "TiBy")],
    &[("kilobytes", "kBy"), ("megabytes", "MBy"), ("gigabytes", "GBy"), ("terabytes", "TBy")],
    &[("meters", "m"), ("volts", "V"), ("amperes", "A"), ("joules", "J"), ("watts", "W"), ("grams", "g"), ("celsius", "Cel"), ("hertz", "Hz"), ("percent", "%"), ("ratio", "1")],
];

const STALE: u64 = 0x7FF0_0000_0000_0002;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Origin<'scrape> {
    pub(super) identity: BTreeMap<&'scrape str, &'scrape str>,
    pub(super) scope: BTreeMap<&'scrape str, &'scrape str>,
}

impl<'scrape> Origin<'scrape> {
    pub(super) fn split(sample: &'scrape borrowed::Metric<'_>, target: &Target) -> (Self, BTreeMap<&'scrape str, &'scrape str>) {
        let pairs = labels(sample).iter().map(|label| (&*label.name, &*label.value)).filter(|(name, value)| *name != "__name__" && !value.is_empty());
        let (scope, mut labels): (_, BTreeMap<&'scrape str, &'scrape str>) =
            pairs.partition_map(|(name, value)| name.strip_prefix("otel_scope_").map_or(Either::Right((name, value)), |name| Either::Left((name, value))));
        let identity = [("job", SERVICE_NAME, "prometheus.job"), ("instance", SERVICE_INSTANCE_ID, "prometheus.instance")].into_iter().filter_map(|(label, attribute, exposed)| {
            let (value, own) = (labels.remove(label)?, text(&target.resource.attributes, attribute));
            (own != Some(value)).then_some((if target.honor_labels || own.is_none() { attribute } else { exposed }, value))
        });
        let identity = identity.collect();
        (Self { identity, scope }, labels)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

pub(super) const fn conventions(kind: MetricType) -> (&'static str, &'static [&'static str]) {
    match kind {
        MetricType::Counter => ("counter", &["", "_total", "_created"]),
        MetricType::Gauge => ("gauge", &[""]),
        MetricType::GaugeHistogram => ("gaugehistogram", &["_bucket", "_gcount", "_gsum"]),
        MetricType::Histogram | MetricType::NativeHistogram | MetricType::HybridHistogram => ("histogram", &["_bucket", "_count", "_sum", "_created"]),
        MetricType::Info => ("info", &["", "_info"]),
        MetricType::StateSet => ("stateset", &[""]),
        MetricType::Summary => ("summary", &["", "_count", "_sum", "_created"]),
        MetricType::Untyped => ("unknown", &[""]),
    }
}

// --- [FAMILIES]

pub(super) fn is_target(family: &MetricFamily<'_>) -> bool { family.name == "target_info" || (family.name == "target" && family.r#type == MetricType::Info) }

pub(super) fn metrics<'scrape>(family: &'scrape MetricFamily<'_>, exposition: Exposition, received: u64, target: &Target) -> (Vec<(Origin<'scrape>, Metric)>, Vec<FamilyError>) {
    let suffix = match (exposition, family.r#type) {
        (Exposition::OpenMetrics, MetricType::Counter) => "_total",
        (Exposition::OpenMetrics, MetricType::Info) => "_info",
        (Exposition::OpenMetrics | Exposition::Protobuf | Exposition::Text, _) => "",
    };
    let unit = family.unit.as_deref().unwrap_or_default();
    let described = Metric {
        name: format!("{}{suffix}", family.name.strip_suffix(suffix).unwrap_or(&family.name)),
        description: family.help.as_deref().unwrap_or_default().to_owned(),
        unit: UNITS.iter().copied().flatten().find(|(word, _)| *word == unit).map_or(unit, |(_, code)| *code).to_owned(),
        metadata: attributes([("prometheus.type", conventions(family.r#type).0)]),
        data: None,
    };
    let converted = family.metric.iter().map(|sample| {
        let (origin, labelled) = Origin::split(sample, target);
        let is_unique = labels(sample).iter().map(|label| &label.name).all_unique();
        let data = is_unique.ok_or(SeriesFault::Labels).and_then(|()| sample_data(&described.name, sample, received, &labelled));
        data.map(|data| (origin, data)).map_err(|fault| (fault, labels(sample).iter().map(|label| (label.name.to_string(), label.value.to_string())).collect()))
    });
    let (mut points, lost): (Vec<_>, Vec<_>) = converted.partition_result();
    points.sort_by(|(first, one), (second, other)| first.cmp(second).then(matches!(one, Data::ExponentialHistogram(_)).cmp(&matches!(other, Data::ExponentialHistogram(_)))));
    points.dedup_by(|(origin, more), (previous, data)| origin == previous && metric_data_points!(metric = data, next = more => { metric.data_points.append(&mut next.data_points); true }, _ => false));
    let metrics = points.into_iter().map(|(origin, data)| (origin, Metric { data: Some(data), ..described.clone() })).collect();
    let lost = lost.into_iter().into_group_map().into_iter().sorted_by_key(|(fault, _)| *fault);
    (metrics, lost.map(|(source, series)| FamilyError::Series { metric: described.name.clone(), series, source }).collect())
}

// --- [LABELS]

fn labels<'scrape, 'text>(sample: &'scrape borrowed::Metric<'text>) -> &'scrape [LabelPair<'text>] {
    match &sample.value {
        MetricValue::Info(info) => &info.labels,
        _ => &sample.label,
    }
}

pub(super) fn attributes<'label>(labels: impl IntoIterator<Item = (&'label str, &'label str)>) -> Vec<KeyValue> {
    labels.into_iter().map(|(name, value)| (name, opentelemetry::Value::from(value.to_owned()))).collect::<Attributes>().0
}

// --- [POINTS]

fn sample_data(name: &str, sample: &borrowed::Metric<'_>, received: u64, labels: &BTreeMap<&str, &str>) -> Result<Data, SeriesFault> {
    let time = sample.timestamp.as_ref().map_or(Some(received), timestamp_nanos).ok_or(SeriesFault::Time)?;
    let aggregation_temporality = AggregationTemporality::Cumulative.into();
    let point = |value| NumberDataPoint { value: Some(value), ..NumberDataPoint::default() };
    let explicit = |histogram| Ok::<_, SeriesFault>(Data::Histogram(Histogram { data_points: vec![histograms::explicit(histogram, time)?], aggregation_temporality }));
    let exponential =
        |histogram, classic| Ok::<_, SeriesFault>(Data::ExponentialHistogram(ExponentialHistogram { data_points: vec![histograms::exponential(histogram, classic, time)?], aggregation_temporality }));
    let (mut data, measured, created) = match &sample.value {
        MetricValue::Gauge(Number::Int(value)) | MetricValue::Untyped(Number::Int(value)) => (Instrument::Gauge.data(vec![point(Value::AsInt(*value))]), None, None),
        MetricValue::Gauge(Number::Float(value)) | MetricValue::Untyped(Number::Float(value)) => (Instrument::Gauge.data(vec![point(Value::AsDouble(*value))]), Some(*value), None),
        MetricValue::Info(_) => (Instrument::UpDownCounter.data(vec![point(number(1))]), None, None),
        MetricValue::StateSet(set) => {
            let states = set.states.iter().map(|state| NumberDataPoint { attributes: attributes([(name, &*state.name)]), ..point(number(state.enabled.into())) });
            (Instrument::UpDownCounter.data(states.collect()), None, None)
        }
        MetricValue::Counter(counter) => {
            let value = match counter.value {
                UnsignedNumber::Uint(value) => number(value),
                UnsignedNumber::Float(value) if value >= 0.0 || value.to_bits() == STALE => Value::AsDouble(value),
                UnsignedNumber::Float(_) => return Err(SeriesFault::Counter),
            };
            let counted = NumberDataPoint { exemplars: exemplars(&counter.exemplar, time), ..point(value) };
            (Instrument::Counter.data(vec![counted]), Some(counter.value.as_f64()), counter.created_timestamp.as_ref())
        }
        MetricValue::Summary(shares) => (Data::Summary(Summary { data_points: vec![histograms::summary(shares)?] }), shares.sample_sum.map(Number::as_f64), shares.created_timestamp.as_ref()),
        MetricValue::GaugeHistogram(_) => return Err(SeriesFault::GaugeHistogram),
        MetricValue::Histogram(classic) => (explicit(classic)?, classic.sample_sum.map(Number::as_f64), classic.created_timestamp.as_ref()),
        MetricValue::NativeHistogram(native) => (exponential(native, None)?, native.sample_sum.map(Number::as_f64), native.created_timestamp.as_ref()),
        MetricValue::HybridHistogram { classic, native } => {
            let finest = exponential(native, Some(classic)).or_else(|_| explicit(classic))?;
            (finest, native.sample_sum.map(Number::as_f64), native.created_timestamp.as_ref())
        }
    };
    let is_stale = measured.is_some_and(|value| value.to_bits() == STALE);
    metric_data_points!(series = &mut data => series.data_points.iter_mut().for_each(|point| {
        if is_stale {
            *point = <_>::default();
        }
        point.attributes.extend(attributes(labels.iter().map(|(label, value)| (*label, *value))));
        point.time_unix_nano = time;
        point.start_time_unix_nano = created.and_then(timestamp_nanos).filter(|start| *start <= time).unwrap_or_default();
        point.flags = u32::from(is_stale) * DataPointFlags::NoRecordedValueMask as u32;
    }));
    Ok(data)
}

pub(super) fn timestamp_nanos(time: &Timestamp) -> Option<u64> { u64::try_from(i128::from(time.seconds) * 1_000_000_000 + i128::from(time.nanos)).ok() }
