use core::iter;
use core::num::NonZero;
use core::ops::RangeInclusive;
use core::time::Duration;
use std::collections::BTreeMap;

use http_body_util::Collected;
use itertools::{Either, Itertools};
use jiff::Timestamp;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{InstrumentationScope, KeyValue};
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::metrics::v1::summary_data_point::ValueAtQuantile;
use opentelemetry_proto::tonic::metrics::v1::{
    AggregationTemporality, DataPointFlags, Exemplar, ExponentialHistogram, ExponentialHistogramDataPoint, Gauge, Histogram, HistogramDataPoint, Metric, NumberDataPoint, ResourceMetrics,
    ScopeMetrics, Sum, Summary, SummaryDataPoint, exemplar, exponential_histogram_data_point, number_data_point,
};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::attribute::{SERVICE_INSTANCE_ID, SERVICE_NAME};
use prometheus_scraper::borrowed::{self, BucketCount, LabelPair, MetricFamily, MetricValue, NativeHistogram};
use prometheus_scraper::owned::{self, BucketSpan, MetricType, NativeCounts, Number, UnsignedNumber};
use prometheus_scraper::{Format, ParseError, TextFormat, parse_payload};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderValue};
use reqwest::{Client, StatusCode, Url};
use tokio::task::{JoinError, spawn_blocking};

use crate::http::read_body;
use crate::metrics::number;
use crate::signals::{Batch, instrumentation_scope, metric_points, text, unix_nanos};

// --- [VALUES] --------------------------------------------------------------------------

const FORMATS: [(&str, Format); 5] = [
    ("application/vnd.google.protobuf;proto=io.prometheus.client.MetricFamily;encoding=delimited", Format::Protobuf),
    ("application/openmetrics-text;version=1.0.0", Format::Text(TextFormat::OpenMetrics)),
    ("application/openmetrics-text;version=0.0.1", Format::Text(TextFormat::OpenMetrics)),
    ("text/plain;version=1.0.0", Format::Text(TextFormat::Prometheus)),
    ("text/plain;version=0.0.4", Format::Text(TextFormat::Prometheus)),
];

const SCHEMAS: RangeInclusive<i32> = -4..=8;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Scrape {
    pub batch: Batch,
    pub refused: Vec<FamilyError>,
}

#[derive(Debug, thiserror::Error)]
pub enum ScrapeError {
    #[error("request Prometheus exposition")]
    Http(#[from] reqwest::Error),
    #[error("Prometheus endpoint returned HTTP {status} {message}")]
    Status { status: StatusCode, message: String },
    #[error("Prometheus exposition exceeded {0} bytes")]
    Size(u64),
    #[error("Prometheus endpoint answered with content type {0:?}")]
    ContentType(HeaderValue),
    #[error("decode Prometheus exposition")]
    Interrupted(#[from] JoinError),
}

#[derive(Debug, thiserror::Error)]
pub enum FamilyError {
    #[error("decode a Prometheus metric family")]
    Syntax(#[from] ParseError),
    #[error("metric {metric} lost {} series, first {{{}}}", .series.len(), .series.iter().take(1).flatten().format_with(",", |(name, value), out| out(&format_args!("{name}=\"{value}\""))))]
    Series { metric: String, series: Vec<BTreeMap<String, String>>, source: SeriesFault },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum SeriesFault {
    #[error("the counter is negative or NaN")]
    Counter,
    #[error("the count is missing")]
    Count,
    #[error("the buckets or quantiles contradict each other or the count")]
    Distribution,
    #[error("OTLP has no histogram of a gauge")]
    GaugeHistogram,
    #[error("OTLP counts in whole numbers alone")]
    Fraction,
    #[error("OTLP has no histogram buckets of schema {0}")]
    Schema(i32),
    #[error("the time is outside the range of OTLP")]
    Time,
    #[error("a label is repeated")]
    Labels,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Origin<'scrape> {
    target: BTreeMap<&'static str, &'scrape str>,
    scope: BTreeMap<&'scrape str, &'scrape str>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn scrape(client: &Client, endpoint: &Url, timeout: Duration, max_bytes: NonZero<u64>, resource: Resource) -> Result<Scrape, ScrapeError> {
    let received = unix_nanos(Timestamp::now());
    let offered = FORMATS.iter().zip((2..FORMATS.len() + 2).rev());
    let accepted = format!("{},*/*;q=0.1", offered.format_with(",", |((media, _), weight), out| out(&format_args!("{media};escaping=allow-utf-8;q=0.{weight},{media};q=0.{weight}"))));
    let request = client.get(endpoint.clone()).timeout(timeout).header(ACCEPT, accepted).header("x-prometheus-scrape-timeout-seconds", timeout.as_secs_f64().to_string());
    let response = request.send().await.map_err(reqwest::Error::without_url)?;
    let (status, media) = (response.status(), response.headers().get(CONTENT_TYPE).cloned());
    let body = read_body(response, usize::try_from(max_bytes.get()).unwrap_or(usize::MAX)).await.map(|read| read.map(Collected::to_bytes));
    let is_plain = endpoint.query().is_none() && endpoint.username().is_empty() && endpoint.password().is_none();
    let answered = || body.as_ref().ok().and_then(Option::as_deref).filter(|_| is_plain).map(String::from_utf8_lossy);
    let message = || answered().map_or_default(|text| text.split_at(text.floor_char_boundary(4096)).0.trim().to_owned());
    status.is_success().ok_or_else(|| ScrapeError::Status { status, message: message() })?;
    let format = media.as_ref().map_or(Ok(Format::Text(TextFormat::Guess)), exposition_format)?;
    let exposition = body?.ok_or(ScrapeError::Size(max_bytes.get()))?;
    let address = endpoint.authority().rsplit('@').next().filter(|_| resource.attributes.iter().all(|held| held.key != SERVICE_INSTANCE_ID));
    let attributes = iter::chain(resource.attributes, attributes(address.map(|address| (SERVICE_INSTANCE_ID, address)))).collect();
    Ok(spawn_blocking(move || converted(&exposition, format, received, &Resource { attributes, ..resource })).await?)
}

fn exposition_format(header: &HeaderValue) -> Result<Format, ScrapeError> {
    let media = |stated: &str| stated.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    let answered = media(header.to_str().unwrap_or_default());
    FORMATS.iter().find(|(offered, _)| media(offered) == answered).map(|(_, format)| *format).ok_or_else(|| ScrapeError::ContentType(header.clone()))
}

fn converted(exposition: &[u8], format: Format, received: u64, resource: &Resource) -> Scrape {
    let (families, malformed): (Vec<_>, Vec<_>) = parse_payload(exposition, format).partition_result();
    let (targets, families): (Vec<_>, Vec<_>) = families.into_iter().partition(|family| family.name == "target_info" || (family.name == "target" && family.r#type == MetricType::Info));
    let targets = targets.iter().flat_map(|family| &family.metric).map(|sample| origin(sample, resource)).map(|(origin, labels)| (origin.target, labels)).into_group_map();
    let (metrics, lost): (Vec<_>, Vec<_>) = families.iter().map(|family| family_metrics(family, format, received, resource)).unzip();
    let mut grouped = BTreeMap::<_, BTreeMap<_, Vec<_>>>::new();
    metrics.into_iter().flatten().for_each(|(origin, metric)| grouped.entry(origin.target).or_default().entry(origin.scope).or_default().push(metric));
    let resource_metrics = grouped.into_iter().map(|(target, scopes)| {
        let stated = iter::chain(&target, targets.get(&target).into_iter().flatten().flatten()).map(|(name, value)| (*name, *value)).collect::<BTreeMap<_, _>>();
        let kept = resource.attributes.iter().filter(|held| !stated.contains_key(held.key.as_str())).cloned().collect::<Vec<_>>();
        let resource = Resource { attributes: iter::chain(kept, attributes(stated)).collect(), ..resource.clone() };
        ResourceMetrics { resource: Some(resource), scope_metrics: scopes.into_iter().map(|(scope, held)| scope_metrics(scope, held)).collect(), ..ResourceMetrics::default() }
    });
    let batch = Batch::Metrics(ExportMetricsServiceRequest { resource_metrics: resource_metrics.collect() });
    Scrape { batch, refused: malformed.into_iter().map(FamilyError::Syntax).chain(lost.into_iter().flatten()).collect() }
}

fn scope_metrics(mut labels: BTreeMap<&str, &str>, metrics: Vec<Metric>) -> ScopeMetrics {
    let is_stated = !labels.is_empty();
    let [name, version, schema_url] = ["name", "version", "schema_url"].map(|label| labels.remove(label).unwrap_or_default().to_owned());
    let scope = if is_stated { InstrumentationScope { name, version, attributes: attributes(labels), ..InstrumentationScope::default() } } else { instrumentation_scope() };
    ScopeMetrics { scope: Some(scope), metrics, schema_url }
}

fn family_metrics<'scrape>(family: &'scrape MetricFamily<'_>, format: Format, received: u64, resource: &Resource) -> (Vec<(Origin<'scrape>, Metric)>, Vec<FamilyError>) {
    let is_suffixed = format == Format::Text(TextFormat::OpenMetrics) && family.r#type == MetricType::Counter && !family.name.ends_with("_total");
    let described = Metric {
        name: format!("{}{}", family.name, if is_suffixed { "_total" } else { "" }),
        description: family.help.as_deref().unwrap_or_default().to_owned(),
        unit: family.unit.as_deref().map_or_default(unit_name).to_owned(),
        metadata: attributes([("prometheus.type", type_name(family.r#type))]),
        data: None,
    };
    let converted = family.metric.iter().map(|sample| {
        let (origin, labels) = origin(sample, resource);
        let is_unique = stated_labels(sample).iter().map(|label| &label.name).all_unique();
        let data = is_unique.ok_or(SeriesFault::Labels).and_then(|()| sample_data(&described.name, sample, received, &labels));
        data.map(|data| (origin, data)).map_err(|fault| (fault, stated_labels(sample).iter().map(|label| (label.name.to_string(), label.value.to_string())).collect()))
    });
    let (mut points, lost): (Vec<_>, Vec<_>) = converted.partition_result();
    points.sort_by(|(first, one), (second, other)| first.cmp(second).then(matches!(one, Data::ExponentialHistogram(_)).cmp(&matches!(other, Data::ExponentialHistogram(_)))));
    points.dedup_by(|(next, more), (held, data)| next == held && joined(data, more));
    let metrics = points.into_iter().map(|(origin, data)| (origin, Metric { data: Some(data), ..described.clone() })).collect();
    let lost = lost.into_iter().into_group_map().into_iter().sorted_by_key(|(fault, _)| *fault);
    (metrics, lost.map(|(source, series)| FamilyError::Series { metric: described.name.clone(), series, source }).collect())
}

fn joined(held: &mut Data, next: &mut Data) -> bool {
    match (held, next) {
        (Data::Gauge(held), Data::Gauge(next)) => held.data_points.append(&mut next.data_points),
        (Data::Sum(held), Data::Sum(next)) => held.data_points.append(&mut next.data_points),
        (Data::Histogram(held), Data::Histogram(next)) => held.data_points.append(&mut next.data_points),
        (Data::ExponentialHistogram(held), Data::ExponentialHistogram(next)) => held.data_points.append(&mut next.data_points),
        (Data::Summary(held), Data::Summary(next)) => held.data_points.append(&mut next.data_points),
        _ => return false,
    }
    true
}

// --- [LABELS]

fn stated_labels<'scrape, 'text>(sample: &'scrape borrowed::Metric<'text>) -> &'scrape [LabelPair<'text>] {
    match &sample.value {
        MetricValue::Info(info) => &info.labels,
        _ => &sample.label,
    }
}

fn origin<'scrape>(sample: &'scrape borrowed::Metric<'_>, resource: &Resource) -> (Origin<'scrape>, BTreeMap<&'scrape str, &'scrape str>) {
    let stated = stated_labels(sample).iter().map(|label| (&*label.name, &*label.value)).filter(|(name, value)| *name != "__name__" && !value.is_empty());
    let (scope, mut labels): (_, BTreeMap<_, _>) = stated.partition_map(|(name, value)| name.strip_prefix("otel_scope_").map_or(Either::Right((name, value)), |name| Either::Left((name, value))));
    let target = [("job", SERVICE_NAME), ("instance", SERVICE_INSTANCE_ID)].into_iter().filter_map(|(label, attribute)| Some((attribute, labels.remove(label)?)));
    (Origin { target: target.filter(|(attribute, value)| text(&resource.attributes, attribute) != Some(*value)).collect(), scope }, labels)
}

fn attributes<'label>(labels: impl IntoIterator<Item = (&'label str, &'label str)>) -> Vec<KeyValue> {
    labels.into_iter().map(|(name, value)| (name, opentelemetry::Value::from(value.to_owned()))).collect::<Attributes>().0
}

// --- [POINTS]

fn sample_data(name: &str, sample: &borrowed::Metric<'_>, received: u64, labels: &BTreeMap<&str, &str>) -> Result<Data, SeriesFault> {
    let time = sample.timestamp.as_ref().map_or(Some(received), nanos).ok_or(SeriesFault::Time)?;
    let (measured, created) = match &sample.value {
        MetricValue::Gauge(value) | MetricValue::Untyped(value) => (Some(value.as_f64()), None),
        MetricValue::Counter(held) => (Some(held.value.as_f64()), held.created_timestamp.as_ref()),
        MetricValue::Summary(held) => (held.sample_sum.map(Number::as_f64), held.created_timestamp.as_ref()),
        MetricValue::NativeHistogram(held) => (held.sample_sum.map(Number::as_f64), held.created_timestamp.as_ref()),
        MetricValue::Histogram(held) | MetricValue::GaugeHistogram(held) | MetricValue::HybridHistogram { classic: held, .. } => (held.sample_sum.map(Number::as_f64), held.created_timestamp.as_ref()),
        MetricValue::StateSet(_) | MetricValue::Info(_) => (None, None),
    };
    let is_stale = measured.is_some_and(|value| value.to_bits() == 0x7FF0_0000_0000_0002);
    let aggregation_temporality = AggregationTemporality::Cumulative.into();
    let sum = |is_monotonic, data_points| Data::Sum(Sum { data_points, aggregation_temporality, is_monotonic });
    let point = |value| NumberDataPoint { value: (!is_stale).then_some(value), ..NumberDataPoint::default() };
    let gauge = |value| Data::Gauge(Gauge { data_points: vec![point(value)] });
    let exponential = |held: &NativeHistogram<'_>, exemplars| {
        let counted = if is_stale { ExponentialHistogramDataPoint::default() } else { exponential_point(held, measured)? };
        Ok::<_, SeriesFault>(Data::ExponentialHistogram(ExponentialHistogram { data_points: vec![ExponentialHistogramDataPoint { exemplars, ..counted }], aggregation_temporality }))
    };
    let mut data = match &sample.value {
        MetricValue::Gauge(Number::Int(value)) | MetricValue::Untyped(Number::Int(value)) => gauge(number_data_point::Value::AsInt(*value)),
        MetricValue::Gauge(Number::Float(value)) | MetricValue::Untyped(Number::Float(value)) => gauge(number_data_point::Value::AsDouble(*value)),
        MetricValue::Info(_) => sum(false, vec![point(number(1))]),
        MetricValue::StateSet(set) => {
            let states = set.states.iter().map(|state| NumberDataPoint { attributes: attributes([(name, &*state.name)]), ..point(number(state.enabled.into())) });
            sum(false, states.collect())
        }
        MetricValue::Counter(counter) => {
            let value = match counter.value {
                UnsignedNumber::Uint(value) => Ok(number(value)),
                UnsignedNumber::Float(value) if value >= 0.0 || is_stale => Ok(number_data_point::Value::AsDouble(value)),
                UnsignedNumber::Float(_) => Err(SeriesFault::Counter),
            };
            sum(true, vec![NumberDataPoint { exemplars: exemplars(&counter.exemplar, time), ..point(value?) }])
        }
        MetricValue::Summary(summary) => Data::Summary(Summary { data_points: vec![if is_stale { SummaryDataPoint::default() } else { summary_point(summary)? }] }),
        MetricValue::GaugeHistogram(_) => return Err(SeriesFault::GaugeHistogram),
        MetricValue::NativeHistogram(native) => exponential(native, exemplars(&native.exemplars, time))?,
        MetricValue::HybridHistogram { native, classic } if is_exponential(native) => {
            let held = if native.exemplars.is_empty() { bucket_exemplars(&classic.counts, time) } else { exemplars(&native.exemplars, time) };
            exponential(native, held)?
        }
        MetricValue::Histogram(classic) | MetricValue::HybridHistogram { classic, .. } => {
            let counted = if is_stale { HistogramDataPoint::default() } else { histogram_point(&classic.counts, measured)? };
            Data::Histogram(Histogram { data_points: vec![HistogramDataPoint { exemplars: bucket_exemplars(&classic.counts, time), ..counted }], aggregation_temporality })
        }
    };
    metric_points!(&mut data, series => series.data_points.iter_mut().for_each(|held| {
        held.attributes.extend(attributes(labels.iter().map(|(label, value)| (*label, *value))));
        held.time_unix_nano = time;
        held.start_time_unix_nano = created.and_then(nanos).filter(|start| *start <= time).unwrap_or_default();
        held.flags = u32::from(is_stale) * DataPointFlags::NoRecordedValueMask as u32;
    }));
    Ok(data)
}

fn summary_point(summary: &owned::Summary) -> Result<SummaryDataPoint, SeriesFault> {
    let mut quantile_values = summary.quantile.iter().map(|held| ValueAtQuantile { quantile: held.quantile, value: held.value }).collect::<Vec<_>>();
    quantile_values.sort_by(|first, second| first.quantile.total_cmp(&second.quantile));
    let is_valid = quantile_values.iter().all(|held| (0.0..=1.0).contains(&held.quantile)) && quantile_values.array_windows().all(|[first, second]| first.quantile < second.quantile);
    is_valid.ok_or(SeriesFault::Distribution)?;
    Ok(SummaryDataPoint { count: summary.sample_count.ok_or(SeriesFault::Count)?, sum: summary.sample_sum.map_or(0.0, Number::as_f64), quantile_values, ..SummaryDataPoint::default() })
}

fn histogram_point(counts: &BucketCount<'_>, sum: Option<f64>) -> Result<HistogramDataPoint, SeriesFault> {
    let (count, stated) = match counts {
        BucketCount::Int { sample_count, buckets } => (*sample_count, buckets.iter().map(|held| (held.upper_bound, held.cumulative_count)).collect::<Vec<_>>()),
        BucketCount::Float { sample_count, buckets } =>
            (sample_count.map(whole).transpose()?, buckets.iter().map(|held| Ok((held.upper_bound, whole(held.cumulative_count)?))).collect::<Result<_, SeriesFault>>()?),
    };
    let count = count.ok_or(SeriesFault::Count)?;
    let unstated = stated.iter().all(|(bound, _)| *bound < f64::INFINITY).then_some((f64::INFINITY, count));
    let buckets = iter::chain(stated, unstated).sorted_by(|(first, _), (second, _)| first.total_cmp(second)).collect::<Vec<_>>();
    let is_ordered = buckets.last() == Some(&(f64::INFINITY, count)) && buckets.array_windows().all(|[(first, _), (second, _)]| first < second);
    let totals = buckets.iter().map(|(_, total)| *total);
    let bucket_counts = iter::chain([0], totals.clone()).zip(totals).map(|(before, total)| total.checked_sub(before)).collect::<Option<_>>();
    let explicit_bounds = buckets.iter().map(|(bound, _)| *bound).filter(|bound| *bound < f64::INFINITY).collect();
    Ok(HistogramDataPoint { count, sum, bucket_counts: bucket_counts.filter(|_| is_ordered).ok_or(SeriesFault::Distribution)?, explicit_bounds, ..HistogramDataPoint::default() })
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "Only exact nonnegative integers strictly below 2^64 are converted")]
fn whole(value: f64) -> Result<u64, SeriesFault> { (value >= 0.0 && value < 2.0_f64.powi(u64::BITS.cast_signed()) && value.fract() == 0.0).then_some(value as u64).ok_or(SeriesFault::Fraction) }

fn is_exponential(histogram: &NativeHistogram<'_>) -> bool {
    matches!(&histogram.counts, NativeCounts::Int { zero_count, positive_spans, negative_spans, .. }
        if SCHEMAS.contains(&histogram.schema) && (histogram.zero_threshold > 0.0 || *zero_count > 0 || !positive_spans.is_empty() || !negative_spans.is_empty()))
}

fn exponential_point(histogram: &NativeHistogram<'_>, sum: Option<f64>) -> Result<ExponentialHistogramDataPoint, SeriesFault> {
    let NativeHistogram { schema: scale, zero_threshold, .. } = *histogram;
    match &histogram.counts {
        _ if !SCHEMAS.contains(&scale) => Err(SeriesFault::Schema(scale)),
        NativeCounts::Float { .. } => Err(SeriesFault::Fraction),
        NativeCounts::Int { sample_count, zero_count, positive_spans, positive_deltas, negative_spans, negative_deltas } => {
            let sides = exponential_buckets(scale, positive_spans, positive_deltas).zip(exponential_buckets(scale, negative_spans, negative_deltas));
            let ((positive, above), (negative, below)) = sides.ok_or(SeriesFault::Distribution)?;
            let counts = iter::chain(&positive.bucket_counts, &negative.bucket_counts).chain([zero_count, &above, &below]);
            let observed = counts.copied().try_fold(0, u64::checked_add).ok_or(SeriesFault::Distribution)?;
            let is_counted = sample_count.unwrap_or_default().checked_sub(observed).is_some_and(|missing| missing == 0 || sum.is_some_and(f64::is_nan));
            (is_counted && (0.0..f64::INFINITY).contains(&zero_threshold)).ok_or(SeriesFault::Distribution)?;
            Ok(ExponentialHistogramDataPoint {
                count: observed - above - below,
                sum,
                scale,
                zero_count: *zero_count,
                positive: Some(positive),
                negative: Some(negative),
                zero_threshold,
                ..ExponentialHistogramDataPoint::default()
            })
        }
    }
}

fn exponential_buckets(scale: i32, spans: &[BucketSpan], deltas: &[i64]) -> Option<(exponential_histogram_data_point::Buckets, u64)> {
    let index = |exponent: i32| (i64::from(exponent) << SCHEMAS.end()) >> (SCHEMAS.end() - scale);
    let (least, overflow) = (index(f64::MIN_EXP - f64::MANTISSA_DIGITS.cast_signed()), index(f64::MAX_EXP) + 1);
    let first = spans.first().map_or(1, |span| i64::from(span.offset));
    let end = spans.iter().map(|span| i64::from(span.offset) + i64::from(span.length)).sum::<i64>();
    let is_ordered = least <= first && end <= overflow + 1 && spans.iter().skip(1).all(|span| span.offset >= 0);
    let is_covered = spans.iter().map(|span| u64::from(span.length)).sum::<u64>() == u64::try_from(deltas.len()).ok()?;
    let gaps = spans.iter().skip(1).map(|span| span.offset.unsigned_abs()).chain([0]);
    let layout = (is_ordered && is_covered).then(|| spans.iter().zip(gaps).flat_map(|(span, gap)| (0..span.length + gap).map(move |position| position < span.length)))?;
    let mut counts = deltas.iter().scan(0_u64, |count, delta| {
        *count = count.checked_add_signed(*delta)?;
        Some(*count)
    });
    let mut bucket_counts = layout.map(|is_held| if is_held { counts.next() } else { Some(0) }).collect::<Option<Vec<_>>>()?;
    let infinite = bucket_counts.pop_if(|_| end > overflow).unwrap_or_default();
    Some((exponential_histogram_data_point::Buckets { offset: i32::try_from(first - 1).ok()?, bucket_counts }, infinite))
}

fn bucket_exemplars(counts: &BucketCount<'_>, time: u64) -> Vec<Exemplar> {
    match counts {
        BucketCount::Int { buckets, .. } => exemplars(buckets.iter().filter_map(|held| held.exemplar.as_ref()), time),
        BucketCount::Float { buckets, .. } => exemplars(buckets.iter().filter_map(|held| held.exemplar.as_ref()), time),
    }
}

fn exemplars<'scrape, 'text: 'scrape>(stated: impl IntoIterator<Item = &'scrape borrowed::Exemplar<'text>>, time: u64) -> Vec<Exemplar> {
    let converted = |held: &borrowed::Exemplar<'_>| {
        let labels = held.label.iter().map(|label| (&*label.name, &*label.value));
        let (mut identifiers, others): (BTreeMap<_, _>, Vec<_>) = labels.partition_map(|(name, value)| match hex::decode(value) {
            Ok(id) if matches!((name, id.len()), ("trace_id", 16) | ("span_id", 8)) && id.iter().any(|byte| *byte != 0) => Either::Left((name, id)),
            _ => Either::Right((name, value)),
        });
        let [trace_id, span_id] = ["trace_id", "span_id"].map(|name| identifiers.remove(name).unwrap_or_default());
        let time_unix_nano = held.timestamp.as_ref().and_then(nanos).unwrap_or(time);
        Exemplar { trace_id, span_id, filtered_attributes: attributes(others), time_unix_nano, value: Some(exemplar::Value::AsDouble(held.value)) }
    };
    stated.into_iter().map(converted).collect()
}

fn nanos(time: &owned::Timestamp) -> Option<u64> { u64::try_from(i128::from(time.seconds) * 1_000_000_000 + i128::from(time.nanos)).ok() }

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
