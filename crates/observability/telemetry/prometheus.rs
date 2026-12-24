use core::error::Error;
use core::num::NonZero;
use core::ops::Range;
use core::time::Duration;
use std::collections::BTreeMap;

use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::common;
use opentelemetry_proto::tonic::common::v1::InstrumentationScope;
use opentelemetry_proto::tonic::metrics::v1::{
    AggregationTemporality, DataPointFlags, Exemplar, ExponentialHistogram, ExponentialHistogramDataPoint, Gauge, Histogram, HistogramDataPoint, Metric, NumberDataPoint, ResourceMetrics,
    ScopeMetrics, Sum, Summary, SummaryDataPoint, exemplar, exponential_histogram_data_point, metric, number_data_point, summary_data_point,
};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::transform::common::tonic::Attributes;
use prometheus_scraper::borrowed::MetricFamily;
use prometheus_scraper::owned::{self, BucketCount, BucketSpan, LabelPair, MetricType, MetricValue, NativeCounts, Number, UnsignedNumber};
use prometheus_scraper::{Format, TextFormat, parse_payload};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderValue};
use reqwest::{Client, StatusCode, Url};

use crate::metrics::number;
use crate::signals::{Batch, instrumentation_scope, unix_nanos};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum ScrapeError {
    #[error("request Prometheus exposition")]
    Http(#[from] reqwest::Error),
    #[error("Prometheus endpoint returned HTTP {0}")]
    Status(StatusCode),
    #[error("Prometheus scrape exceeded its deadline")]
    Deadline(#[from] tokio::time::error::Elapsed),
    #[error("Prometheus exposition exceeded {0} bytes")]
    Size(u64),
    #[error("decode Prometheus exposition")]
    Exposition(#[source] Box<dyn Error + Send + Sync>),
}

#[derive(Default)]
struct Points {
    gauge: Vec<NumberDataPoint>,
    counter: Vec<NumberDataPoint>,
    states: Vec<NumberDataPoint>,
    histogram: Vec<HistogramDataPoint>,
    exponential_histogram: Vec<ExponentialHistogramDataPoint>,
    summary: Vec<SummaryDataPoint>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn scrape(client: &Client, endpoint: &Url, timeout: Duration, max_bytes: NonZero<u64>, resource: Resource) -> Result<Batch, ScrapeError> {
    tokio::time::timeout(timeout, async {
        let received = unix_nanos(Timestamp::now());
        let mut response = client
            .get(endpoint.clone())
            .header(
                ACCEPT,
                "application/vnd.google.protobuf;proto=io.prometheus.client.MetricFamily;encoding=delimited,application/openmetrics-text;version=1.0.0;q=0.9,text/plain;version=0.0.4;q=0.8",
            )
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        let status = response.status();
        status.is_success().ok_or(ScrapeError::Status(status))?;
        let format = response.headers().get(CONTENT_TYPE).map(exposition_format).transpose()?;
        response.content_length().is_none_or(|bytes| bytes <= max_bytes.get()).ok_or(ScrapeError::Size(max_bytes.get()))?;
        let limit = usize::try_from(max_bytes.get()).unwrap_or(usize::MAX);
        let mut exposition = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(reqwest::Error::without_url)? {
            (chunk.len() <= limit - exposition.len()).ok_or(ScrapeError::Size(max_bytes.get()))?;
            exposition.extend_from_slice(&chunk);
        }
        let scope_metrics = tokio::task::spawn_blocking(move || {
            let format = format.unwrap_or_else(|| {
                let last = exposition.trim_ascii_end().rsplit(|&byte| byte == b'\n').next().unwrap_or_default().trim_ascii();
                Format::Text(match last {
                    b"# EOF" => TextFormat::OpenMetrics,
                    _ => TextFormat::Prometheus,
                })
            });
            convert(&exposition, format, received)
        })
        .await
        .map_err(|source| ScrapeError::Exposition(source.into()))??;
        Ok(Batch::Metrics(ExportMetricsServiceRequest { resource_metrics: vec![ResourceMetrics { resource: Some(resource), scope_metrics, ..ResourceMetrics::default() }] }))
    })
    .await?
}

fn exposition_format(header: &HeaderValue) -> Result<Format, ScrapeError> {
    match header.to_str().unwrap_or_default().split(';').next().unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "application/openmetrics-text" => Ok(Format::Text(TextFormat::OpenMetrics)),
        "text/plain" => Ok(Format::Text(TextFormat::Prometheus)),
        "application/vnd.google.protobuf" => Ok(Format::Protobuf),
        _ => Err(ScrapeError::Exposition(format!("unsupported content type {header:?}").into())),
    }
}

fn convert(exposition: &[u8], format: Format, received: u64) -> Result<Vec<ScopeMetrics>, ScrapeError> {
    let mut scopes = BTreeMap::<_, Vec<Metric>>::new();
    for family in parse_payload(exposition, format) {
        let owned::MetricFamily { name, help, unit, r#type, metric } = family.map(MetricFamily::into_owned).map_err(|source| ScrapeError::Exposition(source.into()))?;
        let mut groups = BTreeMap::<_, Points>::new();
        for mut sample in metric {
            let labels = match &mut sample.value {
                MetricValue::Info(info) => &mut info.labels,
                _ => &mut sample.label,
            };
            let scope = labels.extract_if(.., |label| label.name.starts_with("otel_scope_")).map(|label| (label.name, label.value)).collect::<BTreeMap<_, _>>();
            groups.entry(scope).or_default().add(sample, &name, received).map_err(|held| ScrapeError::Exposition(format!("metric {name} holds {held}").into()))?;
        }
        let described = Metric {
            name,
            description: help.unwrap_or_default(),
            unit: unit.as_deref().map_or_default(unit_name).to_owned(),
            metadata: Attributes::from([KeyValue::new("prometheus.type", type_name(r#type))]).0,
            data: None,
        };
        for (scope, points) in groups {
            scopes.entry(scope).or_default().extend(points.data().map(|data| Metric { data: Some(data), ..described.clone() }));
        }
    }
    Ok(scopes.into_iter().filter(|(_, metrics)| !metrics.is_empty()).map(|(scope, metrics)| scope_metrics(scope, metrics)).collect())
}

fn scope_metrics(mut labels: BTreeMap<String, String>, metrics: Vec<Metric>) -> ScopeMetrics {
    let is_stated = !labels.is_empty();
    let [name, version, schema_url] = ["otel_scope_name", "otel_scope_version", "otel_scope_schema_url"].map(|label| labels.remove(label).unwrap_or_default());
    let attributes = Attributes::from(labels.into_iter().filter_map(|(label, value)| Some(KeyValue::new(label.strip_prefix("otel_scope_")?.to_owned(), value)))).0;
    let scope = if is_stated { InstrumentationScope { name, version, attributes, ..InstrumentationScope::default() } } else { instrumentation_scope() };
    ScopeMetrics { scope: Some(scope), metrics, schema_url }
}

// --- [POINTS]

impl Points {
    fn add(&mut self, sample: owned::Metric, name: &str, received: u64) -> Result<(), &'static str> {
        let time = sample.timestamp.as_ref().map(nanos).transpose()?.unwrap_or(received);
        let labels = attributes(sample.label);
        let point = |value, attributes| {
            let missing = matches!(value, number_data_point::Value::AsDouble(value) if is_stale(value));
            NumberDataPoint { attributes, time_unix_nano: time, flags: recorded_flags(missing), value: (!missing).then_some(value), ..NumberDataPoint::default() }
        };
        match sample.value {
            MetricValue::Gauge(value) | MetricValue::Untyped(value) => self.gauge.push(point(signed(value), labels)),
            MetricValue::Info(info) => self.states.push(point(number(1), [labels, attributes(info.labels)].concat())),
            MetricValue::StateSet(set) => self
                .states
                .extend(set.states.into_iter().map(|state| point(number(state.enabled.into()), [labels.clone(), attributes([LabelPair { name: name.to_owned(), value: state.name }])].concat()))),
            MetricValue::Counter(counter) => {
                let value = match counter.value {
                    UnsignedNumber::Uint(value) => number(value),
                    UnsignedNumber::Float(value) if value >= 0.0 || is_stale(value) => number_data_point::Value::AsDouble(value),
                    UnsignedNumber::Float(_) => return Err("a counter that is negative or NaN"),
                };
                let exemplars = counter.exemplar.into_iter().map(|held| exemplar(held, time)).collect::<Result<_, _>>()?;
                self.counter.push(NumberDataPoint { start_time_unix_nano: creation(counter.created_timestamp.as_ref(), time)?, exemplars, ..point(value, labels) });
            }
            MetricValue::Histogram(histogram) => self.histogram.extend(histogram_point(histogram, time, labels)?),
            MetricValue::GaugeHistogram(_) => (),
            MetricValue::NativeHistogram(native) => self.exponential_histogram.extend(native_histogram_point(native, time, labels)?),
            MetricValue::HybridHistogram { classic, native } => match native_histogram_point(native, time, labels.clone())? {
                Some(held) => self.exponential_histogram.push(held),
                None => self.histogram.extend(histogram_point(classic, time, labels)?),
            },
            MetricValue::Summary(summary) => {
                let mut quantile_values = summary.quantile.into_iter().map(|held| summary_data_point::ValueAtQuantile { quantile: held.quantile, value: held.value }).collect::<Vec<_>>();
                quantile_values.sort_unstable_by(|first, second| first.quantile.total_cmp(&second.quantile));
                let is_valid = quantile_values.iter().all(|held| (0.0..=1.0).contains(&held.quantile)) && quantile_values.array_windows().all(|[first, second]| first.quantile < second.quantile);
                is_valid.ok_or("summary quantiles that repeat or leave zero to one")?;
                let start_time_unix_nano = creation(summary.created_timestamp.as_ref(), time)?;
                self.summary.extend(summary.sample_count.map(|count| SummaryDataPoint {
                    attributes: labels,
                    time_unix_nano: time,
                    start_time_unix_nano,
                    count,
                    sum: summary.sample_sum.map_or(0.0, Number::as_f64),
                    quantile_values,
                    ..SummaryDataPoint::default()
                }));
            }
        }
        Ok(())
    }

    fn data(self) -> impl Iterator<Item = metric::Data> {
        let aggregation_temporality = AggregationTemporality::Cumulative.into();
        let Self { gauge, counter, states, histogram, exponential_histogram, summary } = self;
        [
            (!gauge.is_empty()).then_some(metric::Data::Gauge(Gauge { data_points: gauge })),
            (!counter.is_empty()).then_some(metric::Data::Sum(Sum { data_points: counter, aggregation_temporality, is_monotonic: true })),
            (!states.is_empty()).then_some(metric::Data::Sum(Sum { data_points: states, aggregation_temporality, is_monotonic: false })),
            (!histogram.is_empty()).then_some(metric::Data::Histogram(Histogram { data_points: histogram, aggregation_temporality })),
            (!exponential_histogram.is_empty()).then_some(metric::Data::ExponentialHistogram(ExponentialHistogram { data_points: exponential_histogram, aggregation_temporality })),
            (!summary.is_empty()).then_some(metric::Data::Summary(Summary { data_points: summary })),
        ]
        .into_iter()
        .flatten()
    }
}

fn histogram_point(histogram: owned::Histogram, time: u64, attributes: Vec<common::v1::KeyValue>) -> Result<Option<HistogramDataPoint>, &'static str> {
    let invalid = "histogram buckets that disagree with their counts";
    let (count, mut buckets) = match histogram.counts {
        BucketCount::Int { sample_count, buckets } => (sample_count, buckets.into_iter().map(|bucket| (bucket.upper_bound, bucket.cumulative_count, bucket.exemplar)).collect::<Vec<_>>()),
        BucketCount::Float { sample_count, buckets } =>
            (sample_count.map(whole).transpose()?, buckets.into_iter().map(|bucket| Ok((bucket.upper_bound, whole(bucket.cumulative_count)?, bucket.exemplar))).collect::<Result<_, &str>>()?),
    };
    buckets.sort_unstable_by(|(first, ..), (second, ..)| first.total_cmp(second));
    let last = buckets.pop_if(|(bound, ..)| *bound == f64::INFINITY);
    let Some(count) = count.or_else(|| last.as_ref().map(|(_, total, _)| *total)) else { return Ok(None) };
    let is_valid =
        last.as_ref().is_none_or(|(_, total, _)| *total == count) && buckets.iter().all(|(bound, ..)| bound.is_finite()) && buckets.array_windows().all(|[(first, ..), (second, ..)]| first < second);
    is_valid.ok_or(invalid)?;
    let ends = buckets.iter().map(|(_, total, _)| *total).chain([count]);
    let bucket_counts = core::iter::once(0).chain(ends.clone()).zip(ends).map(|(before, end)| end.checked_sub(before).ok_or(invalid)).collect::<Result<_, _>>()?;
    Ok(Some(HistogramDataPoint {
        attributes,
        time_unix_nano: time,
        start_time_unix_nano: creation(histogram.created_timestamp.as_ref(), time)?,
        count,
        sum: histogram.sample_sum.map(Number::as_f64),
        bucket_counts,
        explicit_bounds: buckets.iter().map(|(bound, ..)| *bound).collect(),
        exemplars: buckets.into_iter().chain(last).filter_map(|(.., held)| held).map(|held| exemplar(held, time)).collect::<Result<_, _>>()?,
        ..HistogramDataPoint::default()
    }))
}

fn native_histogram_point(histogram: owned::NativeHistogram, time: u64, attributes: Vec<common::v1::KeyValue>) -> Result<Option<ExponentialHistogramDataPoint>, &'static str> {
    let invalid = "native histogram buckets that disagree with their spans or counts";
    let scale = histogram.schema;
    let (sample_count, zero_count, positive_spans, positive_deltas, negative_spans, negative_deltas) = match histogram.counts {
        NativeCounts::Int { sample_count, zero_count, positive_spans, positive_deltas, negative_spans, negative_deltas } if (-4..=8).contains(&scale) =>
            (sample_count, zero_count, positive_spans, positive_deltas, negative_spans, negative_deltas),
        NativeCounts::Int { .. } | NativeCounts::Float { .. } => return Ok(None),
    };
    let sum = histogram.sample_sum.map(Number::as_f64);
    let (count, positive, negative, missing) = match sum {
        Some(value) if is_stale(value) => (0, None, None, true),
        _ => {
            let index = |exponent| match u32::try_from(scale) {
                Ok(scale) => i64::from(exponent) << scale,
                Err(_) => i64::from(exponent) / (1_i64 << scale.unsigned_abs()),
            };
            let finite = index(f64::MIN_EXP - f64::MANTISSA_DIGITS.cast_signed())..index(f64::MAX_EXP) + 1;
            let positive = native_buckets(&positive_spans, positive_deltas, finite.clone()).ok_or(invalid)?;
            let negative = native_buckets(&negative_spans, negative_deltas, finite).ok_or(invalid)?;
            let count = positive.bucket_counts.iter().chain(&negative.bucket_counts).try_fold(zero_count, |total, &count| total.checked_add(count)).ok_or(invalid)?;
            (sample_count.is_none_or(|stated| count <= stated) && (0.0..f64::INFINITY).contains(&histogram.zero_threshold)).ok_or(invalid)?;
            (count, Some(positive), Some(negative), false)
        }
    };
    Ok(Some(ExponentialHistogramDataPoint {
        attributes,
        time_unix_nano: time,
        start_time_unix_nano: creation(histogram.created_timestamp.as_ref(), time)?,
        count,
        sum: sum.filter(|_| !missing),
        scale,
        zero_count: zero_count * u64::from(!missing),
        positive,
        negative,
        flags: recorded_flags(missing),
        exemplars: histogram.exemplars.into_iter().map(|held| exemplar(held, time)).collect::<Result<_, _>>()?,
        zero_threshold: histogram.zero_threshold,
        ..ExponentialHistogramDataPoint::default()
    }))
}

fn native_buckets(spans: &[BucketSpan], deltas: Vec<i64>, finite: Range<i64>) -> Option<exponential_histogram_data_point::Buckets> {
    let ranges = spans.iter().scan(0_i64, |end, span| {
        let start = *end + i64::from(span.offset);
        *end = start + i64::from(span.length);
        Some(start..*end)
    });
    let ranges = ranges.filter(|range| !range.is_empty()).collect::<Vec<_>>();
    let whole = ranges.first().map_or(1, |first| first.start)..ranges.last().map_or(1, |last| last.end);
    let valid = ranges.array_windows().all(|[before, after]| before.end <= after.start) && ranges.iter().map(|range| range.end - range.start).sum::<i64>() == i64::try_from(deltas.len()).ok()?;
    let start = whole.start.max(finite.start);
    let end = whole.end.min(finite.end);
    let mut bucket_counts = vec![0; valid.then(|| usize::try_from((end - start).max(0)).ok()).flatten()?];
    ranges.into_iter().flatten().zip(deltas).try_fold(0_u64, |total, (index, delta)| {
        let count = total.checked_add_signed(delta)?;
        match index {
            index if finite.contains(&index) => *bucket_counts.get_mut(usize::try_from(index - start).ok()?)? = count,
            index if index == finite.end || count == 0 => (),
            _ => return None,
        }
        Some(count)
    })?;
    let offset = if bucket_counts.is_empty() { 0 } else { i32::try_from(start - 1).ok()? };
    Some(exponential_histogram_data_point::Buckets { offset, bucket_counts })
}

const fn is_stale(value: f64) -> bool { value.to_bits() == 0x7FF0_0000_0000_0002 }

fn recorded_flags(stale: bool) -> u32 { u32::from(stale) * (DataPointFlags::NoRecordedValueMask as u32) }

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "Only exact nonnegative integers strictly below 2^64 are converted")]
fn whole(value: f64) -> Result<u64, &'static str> {
    (value >= 0.0 && value < 2.0_f64.powi(u64::BITS.cast_signed()) && value.fract() == 0.0).then_some(value as u64).ok_or("a bucket count that is no whole number")
}

fn exemplar(sample: owned::Exemplar, time: u64) -> Result<Exemplar, &'static str> {
    let (mut trace_id, mut span_id) = (Vec::new(), Vec::new());
    let identifier = |text: &str, bytes| hex::decode(text).ok().filter(|id| id.len() == bytes && id.iter().any(|&byte| byte != 0)).unwrap_or_default();
    let filtered = sample.label.into_iter().filter(|label| match label.name.as_str() {
        "trace_id" => {
            trace_id = identifier(&label.value, 16);
            false
        }
        "span_id" => {
            span_id = identifier(&label.value, 8);
            false
        }
        _ => true,
    });
    let filtered_attributes = attributes(filtered);
    Ok(Exemplar { trace_id, span_id, filtered_attributes, time_unix_nano: sample.timestamp.as_ref().map(nanos).transpose()?.unwrap_or(time), value: Some(exemplar::Value::AsDouble(sample.value)) })
}

fn attributes(labels: impl IntoIterator<Item = LabelPair>) -> Vec<common::v1::KeyValue> { Attributes::from(labels.into_iter().map(|label| KeyValue::new(label.name, label.value))).0 }

const fn signed(value: Number) -> number_data_point::Value {
    match value {
        Number::Int(value) => number_data_point::Value::AsInt(value),
        Number::Float(value) => number_data_point::Value::AsDouble(value),
    }
}

fn nanos(time: &owned::Timestamp) -> Result<u64, &'static str> {
    let total = i128::from(time.seconds) * 1_000_000_000 + i128::from(time.nanos);
    u64::try_from(total).map_err(|_| "a time outside the range of OTLP")
}

fn creation(timestamp: Option<&owned::Timestamp>, end: u64) -> Result<u64, &'static str> { Ok(timestamp.map(nanos).transpose()?.filter(|&value| value <= end).unwrap_or_default()) }

// --- [NAMES]

const fn type_name(kind: MetricType) -> &'static str {
    match kind {
        MetricType::Counter => "counter",
        MetricType::Gauge => "gauge",
        MetricType::Summary => "summary",
        MetricType::Untyped => "unknown",
        MetricType::Histogram | MetricType::NativeHistogram | MetricType::HybridHistogram => "histogram",
        MetricType::GaugeHistogram => "gaugehistogram",
        MetricType::StateSet => "stateset",
        MetricType::Info => "info",
    }
}

fn unit_name(unit: &str) -> &str {
    match unit {
        "days" => "d",
        "hours" => "h",
        "minutes" => "min",
        "seconds" => "s",
        "milliseconds" => "ms",
        "microseconds" => "us",
        "nanoseconds" => "ns",
        "bytes" => "By",
        "kibibytes" => "KiBy",
        "mebibytes" => "MiBy",
        "gibibytes" => "GiBy",
        "tebibytes" => "TiBy",
        "kilobytes" => "kBy",
        "megabytes" => "MBy",
        "gigabytes" => "GBy",
        "terabytes" => "TBy",
        "meters" => "m",
        "volts" => "V",
        "amperes" => "A",
        "joules" => "J",
        "watts" => "W",
        "grams" => "g",
        "celsius" => "Cel",
        "hertz" => "Hz",
        "percent" => "%",
        _ => unit,
    }
}
