use core::num::NonZero;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::BTreeMap;

use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry::trace::{SpanId, TraceId};
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::common::v1::InstrumentationScope;
use opentelemetry_proto::tonic::metrics::v1::{
    AggregationTemporality, Exemplar, ExponentialHistogram, ExponentialHistogramDataPoint, Gauge, Histogram, HistogramDataPoint, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, Sum, Summary,
    SummaryDataPoint, exemplar, exponential_histogram_data_point, metric, number_data_point, summary_data_point,
};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::transform::common::tonic::Attributes;
use prometheus_scraper::borrowed::{BucketCount, LabelPair, MetricFamily, MetricValue};
use prometheus_scraper::owned::{MetricType, NativeCounts, Number, UnsignedNumber};
use prometheus_scraper::{Format, TextFormat, borrowed, owned, parse_payload};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderValue};
use reqwest::{Client, StatusCode, Url};

use crate::metrics::number;
use crate::resources::instrumentation_scope;
use crate::signals::{Batch, unix_nanos};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum ScrapeError {
    #[error("request Prometheus exposition")]
    Http(#[from] reqwest::Error),
    #[error("Prometheus endpoint returned HTTP {0}")]
    Status(StatusCode),
    #[error("Prometheus endpoint returned an unsupported content type {0:?}")]
    Media(HeaderValue),
    #[error("Prometheus exposition exceeded {0} bytes")]
    Size(u64),
    #[error("decode Prometheus exposition")]
    Parse(#[from] prometheus_scraper::ParseError),
    #[error("convert Prometheus metric {name}: {reason}")]
    Metric { name: String, reason: &'static str },
    #[error("Prometheus timestamp cannot be represented in OTLP: {seconds} seconds and {nanos} nanoseconds")]
    Timestamp { seconds: i64, nanos: i32 },
    #[error("Prometheus parsing task failed")]
    Task(#[from] tokio::task::JoinError),
    #[error("Prometheus parsing exceeded the scrape deadline")]
    Deadline(#[from] tokio::time::error::Elapsed),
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
    let at = Timestamp::now();
    let started = tokio::time::Instant::now();
    let mut response = client
        .get(endpoint.clone())
        .header(ACCEPT, "application/openmetrics-text;version=1.0.0,application/vnd.google.protobuf;proto=io.prometheus.client.MetricFamily;encoding=delimited;q=0.9,text/plain;version=0.0.4;q=0.8")
        .timeout(timeout)
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;
    let status = response.status();
    status.is_success().then_some(()).ok_or(ScrapeError::Status(status))?;
    let format = response.headers().get(CONTENT_TYPE).map(content_format).transpose()?;
    let max_bytes = max_bytes.get();
    let allowed = |size| (size <= u128::from(max_bytes)).then_some(()).ok_or(ScrapeError::Size(max_bytes));
    let length = response.content_length();
    allowed(u128::from(length.unwrap_or_default()))?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(reqwest::Error::without_url)? {
        allowed(bytes.len() as u128 + chunk.len() as u128)?;
        bytes.extend_from_slice(&chunk);
    }
    let parse = tokio::task::spawn_blocking(move || {
        let format = format.unwrap_or_else(|| {
            let last = bytes.trim_ascii_end().rsplit(|&byte| byte == b'\n').next().unwrap_or_default().trim_ascii();
            Format::Text(if last == b"# EOF".as_slice() { TextFormat::OpenMetrics } else { TextFormat::Prometheus })
        });
        let received = unix_nanos(at).ok_or(ScrapeError::Timestamp { seconds: at.as_second(), nanos: at.subsec_nanosecond() })?;
        let scope_metrics = parse_payload(&bytes, format)
            .try_fold(BTreeMap::<_, Vec<_>>::new(), |mut scopes, family| {
                let family = family?;
                let groups = family.metric.into_iter().fold(BTreeMap::<_, Vec<_>>::new(), |mut groups, mut sample| {
                    let labels = match &mut sample.value {
                        MetricValue::Info(info) => &mut info.labels,
                        _ => &mut sample.label,
                    };
                    let mut identity = labels.extract_if(.., |label| label.name.starts_with("otel_scope_")).map(|label| (label.name, label.value)).collect::<Vec<_>>();
                    identity.sort_unstable();
                    groups.entry(identity).or_default().push(sample);
                    groups
                });
                groups.into_iter().try_for_each(|(identity, records)| {
                    let input = MetricFamily { name: family.name.clone(), help: family.help.clone(), unit: family.unit.clone(), r#type: family.r#type, metric: records };
                    to_otlp(input, received).map(|metrics| scopes.entry(identity).or_default().extend(metrics))
                })?;
                Ok::<_, ScrapeError>(scopes)
            })?
            .into_iter()
            .filter(|(_, metrics)| !metrics.is_empty())
            .map(|(identity, metrics)| scope_metrics(identity, metrics))
            .collect();
        Ok(Batch::Metrics(ExportMetricsServiceRequest { resource_metrics: vec![ResourceMetrics { resource: Some(resource), scope_metrics, ..ResourceMetrics::default() }] }))
    });
    tokio::time::timeout(timeout.saturating_sub(started.elapsed()), parse).await??
}

fn content_format(header: &HeaderValue) -> Result<Format, ScrapeError> {
    let mut parts = header.to_str().map_err(|_| ScrapeError::Media(header.clone()))?.split(';');
    let media = parts.next().map_or("", str::trim);
    if media.eq_ignore_ascii_case("application/openmetrics-text") {
        return Ok(Format::Text(TextFormat::OpenMetrics));
    }
    if media.eq_ignore_ascii_case("text/plain") {
        return Ok(Format::Text(TextFormat::Prometheus));
    }
    if media.eq_ignore_ascii_case("application/vnd.google.protobuf") {
        let (proto, encoding) = parts.fold((None, None), |(proto, encoding), param| match param.split_once('=').map(|(key, value)| (key.trim(), value.trim().trim_matches('"'))) {
            Some((key, value)) if key.eq_ignore_ascii_case("proto") => (Some(value), encoding),
            Some((key, value)) if key.eq_ignore_ascii_case("encoding") => (proto, Some(value)),
            _ => (proto, encoding),
        });
        if proto == Some("io.prometheus.client.MetricFamily") && encoding == Some("delimited") {
            return Ok(Format::Protobuf);
        }
    }
    Err(ScrapeError::Media(header.clone()))
}

fn scope_metrics(identity: Vec<(Cow<'_, str>, Cow<'_, str>)>, metrics: Vec<Metric>) -> ScopeMetrics {
    let (mut name, mut version, mut schema_url) = (String::new(), String::new(), String::new());
    let scope = if identity.is_empty() {
        instrumentation_scope()
    } else {
        let attributes = Attributes::from(identity.into_iter().filter_map(|(key, value)| {
            match key.strip_prefix("otel_scope_")? {
                "name" => name = value.into_owned(),
                "version" => version = value.into_owned(),
                "schema_url" => schema_url = value.into_owned(),
                key => return Some(KeyValue::new(key.to_owned(), value.into_owned())),
            }
            None
        }))
        .0;
        InstrumentationScope { name, version, attributes, ..InstrumentationScope::default() }
    };
    ScopeMetrics { scope: Some(scope), metrics, schema_url }
}

fn to_otlp(family: MetricFamily<'_>, received: u64) -> Result<Vec<Metric>, ScrapeError> {
    let mut points = Points::default();
    let name = family.name.into_owned();
    family.metric.into_iter().try_for_each(|sample| {
        let time = sample.timestamp.as_ref().map(nanos).transpose()?.unwrap_or(received);
        let labels = attributes(sample.label);
        let point = |value, start_time_unix_nano, exemplars, attributes| NumberDataPoint {
            attributes,
            time_unix_nano: time,
            start_time_unix_nano,
            value: Some(value),
            exemplars,
            ..NumberDataPoint::default()
        };
        match sample.value {
            MetricValue::Gauge(value) | MetricValue::Untyped(value) => points.gauge.push(point(number_value(value), 0, Vec::new(), labels)),
            MetricValue::Info(info) => {
                let mut metrics = labels;
                metrics.extend(attributes(info.labels));
                points.states.push(point(number_data_point::Value::AsInt(1), 0, Vec::new(), metrics));
            }
            MetricValue::StateSet(states) => points.states.extend(states.states.into_iter().map(|state| {
                let mut attrs = labels.clone();
                attrs.extend(Attributes::from([KeyValue::new(name.clone(), state.name.into_owned())]).0);
                point(number_data_point::Value::AsInt(i64::from(state.enabled)), 0, Vec::new(), attrs)
            })),
            MetricValue::Counter(counter) => {
                let value = match counter.value {
                    UnsignedNumber::Uint(value) => number(value),
                    UnsignedNumber::Float(value) if value >= 0.0 => number_data_point::Value::AsDouble(value),
                    UnsignedNumber::Float(_) => return Err(ScrapeError::Metric { name: name.clone(), reason: "counter value is negative or NaN" }),
                };
                points.counter.push(point(
                    value,
                    creation(counter.created_timestamp.as_ref(), time)?,
                    counter.exemplar.into_iter().map(|item| convert_exemplar(item, time)).collect::<Result<_, _>>()?,
                    labels,
                ));
            }
            MetricValue::Histogram(histogram) | MetricValue::GaugeHistogram(histogram) => {
                points.histogram.extend(histogram_point(histogram, time, labels, &name)?);
            }
            MetricValue::NativeHistogram(native) => {
                points.exponential_histogram.push(native_histogram_point(native, time, labels, &name)?);
            }
            MetricValue::HybridHistogram { classic, native } => {
                let has_count = match &classic.counts {
                    BucketCount::Int { sample_count, buckets } => sample_count.is_some() || buckets.iter().any(|bucket| bucket.upper_bound.is_infinite() && bucket.upper_bound.is_sign_positive()),
                    BucketCount::Float { sample_count, buckets } => sample_count.is_some() || buckets.iter().any(|bucket| bucket.upper_bound.is_infinite() && bucket.upper_bound.is_sign_positive()),
                };
                if has_count {
                    points.histogram.extend(histogram_point(classic, time, labels, &name)?);
                } else {
                    points.exponential_histogram.push(native_histogram_point(native, time, labels, &name)?);
                }
            }
            MetricValue::Summary(summary) => {
                let summary_point = summary
                    .sample_count
                    .map(|count| {
                        let mut quantile_values =
                            summary.quantile.into_iter().map(|quantile| summary_data_point::ValueAtQuantile { quantile: quantile.quantile, value: quantile.value }).collect::<Vec<_>>();
                        quantile_values.sort_unstable_by(|first, second| first.quantile.total_cmp(&second.quantile));
                        (quantile_values.iter().all(|quantile| (0.0..=1.0).contains(&quantile.quantile)) && quantile_values.array_windows().all(|[first, second]| first.quantile < second.quantile))
                            .then_some(())
                            .ok_or_else(|| ScrapeError::Metric { name: name.clone(), reason: "summary quantiles must be unique and between zero and one" })?;
                        Ok::<_, ScrapeError>(SummaryDataPoint {
                            attributes: labels,
                            time_unix_nano: time,
                            start_time_unix_nano: creation(summary.created_timestamp.as_ref(), time)?,
                            count,
                            sum: summary.sample_sum.map_or(0.0, Number::as_f64),
                            quantile_values,
                            ..SummaryDataPoint::default()
                        })
                    })
                    .transpose()?;
                points.summary.extend(summary_point);
            }
        }
        Ok::<_, ScrapeError>(())
    })?;
    let Points { gauge, counter, states, histogram, exponential_histogram, summary } = points;
    let cumulative = AggregationTemporality::Cumulative.into();
    let description = family.help.map_or_else(String::new, Cow::into_owned);
    let unit = family.unit.map_or_else(String::new, |unit| unit_name(&unit).to_owned());
    let metadata = Attributes::from([KeyValue::new("prometheus.type", type_name(family.r#type))]).0;
    let series = [
        (!gauge.is_empty()).then_some(metric::Data::Gauge(Gauge { data_points: gauge })),
        (!counter.is_empty()).then_some(metric::Data::Sum(Sum { data_points: counter, aggregation_temporality: cumulative, is_monotonic: true })),
        (!states.is_empty()).then_some(metric::Data::Sum(Sum { data_points: states, aggregation_temporality: cumulative, is_monotonic: false })),
        (!histogram.is_empty()).then_some(metric::Data::Histogram(Histogram { data_points: histogram, aggregation_temporality: cumulative })),
        (!exponential_histogram.is_empty()).then_some(metric::Data::ExponentialHistogram(ExponentialHistogram { data_points: exponential_histogram, aggregation_temporality: cumulative })),
        (!summary.is_empty()).then_some(metric::Data::Summary(Summary { data_points: summary })),
    ]
    .into_iter()
    .flatten();
    Ok(series.map(|data| Metric { name: name.clone(), description: description.clone(), unit: unit.clone(), data: Some(data), metadata: metadata.clone() }).collect())
}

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

fn histogram_point(histogram: borrowed::Histogram<'_>, time: u64, attributes: Vec<opentelemetry_proto::tonic::common::v1::KeyValue>, name: &str) -> Result<Option<HistogramDataPoint>, ScrapeError> {
    let invalid = || ScrapeError::Metric { name: name.to_owned(), reason: "histogram bucket population disagrees with its cumulative counts" };
    let (count, mut buckets) = match histogram.counts {
        BucketCount::Int { sample_count, buckets } => (sample_count, buckets.into_iter().map(|bucket| (bucket.upper_bound, bucket.cumulative_count, bucket.exemplar)).collect::<Vec<_>>()),
        BucketCount::Float { sample_count, buckets } => (
            sample_count.map(|value| bucket_count(value).ok_or_else(invalid)).transpose()?,
            buckets.into_iter().map(|bucket| Ok((bucket.upper_bound, bucket_count(bucket.cumulative_count).ok_or_else(invalid)?, bucket.exemplar))).collect::<Result<_, ScrapeError>>()?,
        ),
    };
    let Some(count) = count.or_else(|| buckets.iter().find(|&&(bound, _, _)| bound.is_infinite() && bound.is_sign_positive()).map(|&(_, total, _)| total)) else {
        return Ok(None);
    };
    buckets.sort_unstable_by(|first, second| first.0.total_cmp(&second.0));
    let mut previous = 0;
    let mut bounds = Vec::new();
    let mut counts = Vec::new();
    let mut exemplars = Vec::new();
    buckets.into_iter().try_for_each(|(bound, total, exemplar)| {
        let delta = total.checked_sub(previous).ok_or_else(invalid)?;
        match bound {
            bound if bound.is_finite() && bounds.last().is_none_or(|&last| bound > last) => bounds.push(bound),
            f64::INFINITY if total == count && bounds.len() == counts.len() => (),
            _ => return Err(invalid()),
        }
        previous = total;
        counts.push(delta);
        exemplars.extend(exemplar.map(|item| convert_exemplar(item, time)).transpose()?);
        Ok(())
    })?;
    if bounds.len() == counts.len() {
        counts.push(count.checked_sub(previous).ok_or_else(invalid)?);
    }
    Ok(Some(HistogramDataPoint {
        attributes,
        time_unix_nano: time,
        start_time_unix_nano: creation(histogram.created_timestamp.as_ref(), time)?,
        count,
        sum: histogram.sample_sum.map(Number::as_f64),
        bucket_counts: counts,
        explicit_bounds: bounds,
        exemplars,
        ..HistogramDataPoint::default()
    }))
}

fn native_histogram_point(
    histogram: borrowed::NativeHistogram<'_>,
    time: u64,
    attributes: Vec<opentelemetry_proto::tonic::common::v1::KeyValue>,
    name: &str,
) -> Result<ExponentialHistogramDataPoint, ScrapeError> {
    let invalid = || ScrapeError::Metric { name: name.to_owned(), reason: "native histogram bucket population disagrees with its spans or counts" };
    if !(histogram.zero_threshold.is_finite() && histogram.zero_threshold >= 0.0) {
        return Err(invalid());
    }
    let (zero_count, sample_count, positive, positive_total, negative, negative_total) = match histogram.counts {
        NativeCounts::Int { sample_count, zero_count, positive_spans, positive_deltas, negative_spans, negative_deltas } => {
            let (positive, positive_total) = native_buckets(&positive_spans, delta_counts(positive_deltas, &invalid), &invalid)?;
            let (negative, negative_total) = native_buckets(&negative_spans, delta_counts(negative_deltas, &invalid), &invalid)?;
            (zero_count, sample_count, positive, positive_total, negative, negative_total)
        }
        NativeCounts::Float { sample_count, zero_count, positive_spans, positive_counts, negative_spans, negative_counts } => {
            let zero_count = bucket_count(zero_count).ok_or_else(invalid)?;
            let sample_count = sample_count.map(|value| bucket_count(value).ok_or_else(invalid)).transpose()?;
            let (positive, positive_total) = native_buckets(&positive_spans, positive_counts.into_iter().map(|value| bucket_count(value).ok_or_else(invalid)), &invalid)?;
            let (negative, negative_total) = native_buckets(&negative_spans, negative_counts.into_iter().map(|value| bucket_count(value).ok_or_else(invalid)), &invalid)?;
            (zero_count, sample_count, positive, positive_total, negative, negative_total)
        }
    };
    let total = zero_count.checked_add(positive_total).and_then(|sum| sum.checked_add(negative_total)).ok_or_else(invalid)?;
    let count = match sample_count {
        Some(expected) if expected == total => expected,
        None => total,
        Some(_) => return Err(invalid()),
    };
    Ok(ExponentialHistogramDataPoint {
        attributes,
        time_unix_nano: time,
        start_time_unix_nano: creation(histogram.created_timestamp.as_ref(), time)?,
        count,
        sum: histogram.sample_sum.map(Number::as_f64),
        scale: histogram.schema,
        zero_count,
        positive,
        negative,
        exemplars: histogram.exemplars.into_iter().map(|item| convert_exemplar(item, time)).collect::<Result<_, _>>()?,
        zero_threshold: histogram.zero_threshold,
        ..ExponentialHistogramDataPoint::default()
    })
}

fn delta_counts(deltas: Vec<i64>, invalid: &impl Fn() -> ScrapeError) -> impl Iterator<Item = Result<u64, ScrapeError>> {
    deltas.into_iter().scan(0_i64, move |previous, delta| {
        Some(
            previous
                .checked_add(delta)
                .and_then(|next| {
                    *previous = next;
                    u64::try_from(next).ok()
                })
                .ok_or_else(invalid),
        )
    })
}

fn native_buckets(
    spans: &[owned::BucketSpan],
    mut values: impl Iterator<Item = Result<u64, ScrapeError>>,
    invalid: &impl Fn() -> ScrapeError,
) -> Result<(Option<exponential_histogram_data_point::Buckets>, u64), ScrapeError> {
    let mut next_index = 0_i64;
    let mut previous_end = None::<i64>;
    let mut start_offset = None::<i32>;
    let mut bucket_counts = Vec::new();
    let mut total = 0_u64;
    for span in spans {
        let start = next_index.checked_add(i64::from(span.offset)).ok_or_else(invalid)?;
        let length = usize::try_from(span.length).map_err(|_| invalid())?;
        next_index = start.checked_add(i64::from(span.length)).ok_or_else(invalid)?;
        if length == 0 {
            continue;
        }
        match previous_end {
            None => start_offset = Some(start.checked_sub(1).and_then(|value| i32::try_from(value).ok()).ok_or_else(invalid)?),
            Some(end) => {
                let gap = start.checked_sub(end).and_then(|value| usize::try_from(value).ok()).ok_or_else(invalid)?;
                bucket_counts.try_reserve(gap).map_err(|_| invalid())?;
                bucket_counts.extend(core::iter::repeat_n(0_u64, gap));
            }
        }
        bucket_counts.try_reserve(length).map_err(|_| invalid())?;
        let mut taken = 0_usize;
        for count in values.by_ref().take(length) {
            let count = count?;
            total = total.checked_add(count).ok_or_else(invalid)?;
            bucket_counts.push(count);
            taken += 1;
        }
        if taken != length {
            return Err(invalid());
        }
        previous_end = Some(next_index);
    }
    if values.next().is_some() {
        return Err(invalid());
    }
    Ok((start_offset.map(|offset| exponential_histogram_data_point::Buckets { offset, bucket_counts }), total))
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "Only exact nonnegative integers strictly below 2^64 are converted")]
fn bucket_count(value: f64) -> Option<u64> { (value >= 0.0 && value < 2.0_f64.powi(u64::BITS.cast_signed()) && value.fract() == 0.0).then_some(value as u64) }

fn convert_exemplar(sample: borrowed::Exemplar<'_>, time: u64) -> Result<Exemplar, ScrapeError> {
    let find = |key| sample.label.iter().find(|label| label.name == key).map(|label| label.value.as_ref());
    let trace_id = find("trace_id").filter(|id| id.len() == 32).and_then(|value| TraceId::from_hex(value).ok()).filter(|id| *id != TraceId::INVALID).map_or_else(Vec::new, |id| id.to_bytes().into());
    let span_id = find("span_id").filter(|id| id.len() == 16).and_then(|value| SpanId::from_hex(value).ok()).filter(|id| *id != SpanId::INVALID).map_or_else(Vec::new, |id| id.to_bytes().into());
    let filtered_attributes = attributes(sample.label.into_iter().filter(|label| !matches!(label.name.as_ref(), "trace_id" | "span_id")));
    Ok(Exemplar { trace_id, span_id, filtered_attributes, time_unix_nano: sample.timestamp.as_ref().map(nanos).transpose()?.unwrap_or(time), value: Some(exemplar::Value::AsDouble(sample.value)) })
}

fn attributes<'input>(labels: impl IntoIterator<Item = LabelPair<'input>>) -> Vec<opentelemetry_proto::tonic::common::v1::KeyValue> {
    Attributes::from(labels.into_iter().map(|label| KeyValue::new(label.name.into_owned(), label.value.into_owned()))).0
}

fn nanos(time: &owned::Timestamp) -> Result<u64, ScrapeError> {
    let owned::Timestamp { seconds, nanos } = *time;
    let total = i128::from(seconds) * Duration::from_secs(1).as_nanos().cast_signed() + i128::from(nanos);
    u64::try_from(total).map_err(|_| ScrapeError::Timestamp { seconds, nanos })
}

fn creation(timestamp: Option<&owned::Timestamp>, end: u64) -> Result<u64, ScrapeError> { Ok(timestamp.map(nanos).transpose()?.filter(|&value| value <= end).unwrap_or_default()) }

const fn number_value(value: Number) -> number_data_point::Value {
    match value {
        Number::Int(value) => number_data_point::Value::AsInt(value),
        Number::Float(value) => number_data_point::Value::AsDouble(value),
    }
}
