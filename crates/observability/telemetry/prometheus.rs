use core::{iter, num::NonZero, ops::RangeInclusive, time::Duration};
use std::sync::OnceLock;
use std::{borrow::Cow, collections::BTreeMap};

use http_body_util::{BodyExt, Collected, Limited};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{InstrumentationScope, KeyValue};
use opentelemetry_proto::tonic::metrics::v1::{
    AggregationTemporality, DataPointFlags, Exemplar, ExponentialHistogram, ExponentialHistogramDataPoint, Gauge, Histogram, HistogramDataPoint, Metric, NumberDataPoint, ResourceMetrics,
    ScopeMetrics, Sum, Summary, SummaryDataPoint, exemplar, exponential_histogram_data_point, number_data_point,
};
use opentelemetry_proto::{tonic::metrics::v1::metric::Data, tonic::metrics::v1::summary_data_point::ValueAtQuantile};
use opentelemetry_proto::{tonic::resource::v1::Resource, transform::common::tonic::Attributes};
use opentelemetry_semantic_conventions::attribute::{SERVICE_INSTANCE_ID, SERVICE_NAME};
use prometheus_scraper::borrowed::{self, BucketCount, LabelPair, MetricFamily, MetricValue, NativeHistogram};
use prometheus_scraper::owned::{self, BucketSpan, MetricType, NativeCounts, Number, UnsignedNumber};
use prometheus_scraper::{Format, ParseError, TextFormat, parse_payload, text_parse_family};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderValue};
use reqwest::{Body, Client, StatusCode, Url};
use tokio::task::{JoinError, spawn_blocking};
use tokio::time::Instant;

use crate::Batch;
use crate::metrics::{metric_data_points, number};
use crate::protocol::encoding::excerpt;
use crate::protocol::is_loopback;
use crate::signals::{instrumentation_scope, text, unix_nanos};

// --- [VALUES] --------------------------------------------------------------------------

const FORMATS: [(&str, Format); 5] = [
    ("application/vnd.google.protobuf;proto=io.prometheus.client.MetricFamily;encoding=delimited", Format::Protobuf),
    ("application/openmetrics-text;version=1.0.0", Format::Text(TextFormat::OpenMetrics)),
    ("application/openmetrics-text;version=0.0.1", Format::Text(TextFormat::OpenMetrics)),
    ("text/plain;version=1.0.0", Format::Text(TextFormat::Prometheus)),
    ("text/plain;version=0.0.4", Format::Text(TextFormat::Prometheus)),
];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Scrape {
    pub batch: Batch,
    pub refused: Vec<FamilyError>,
}

impl Scrape {
    #[must_use]
    pub fn attributed(mut self, target: impl IntoIterator<Item = opentelemetry::KeyValue>) -> Self {
        let target = Attributes::from(target).0;
        let resources = match &mut self.batch {
            Batch::Metrics(exposed) => exposed.resource_metrics.as_mut_slice(),
            Batch::Logs(_) | Batch::Traces(_) => &mut [],
        };
        resources.iter_mut().filter_map(|metrics| metrics.resource.as_mut()).for_each(|resource| {
            resource.attributes.retain_mut(|stated| {
                let Some(known) = target.iter().find(|known| known.key == stated.key) else { return true };
                let label = match stated.key.as_str() {
                    SERVICE_NAME => "prometheus.job",
                    SERVICE_INSTANCE_ID => "prometheus.instance",
                    _ => return false,
                };
                label.clone_into(&mut stated.key);
                stated.value != known.value
            });
            resource.attributes.extend_from_slice(&target);
        });
        self
    }
}

#[derive(Debug)]
pub struct Scraper {
    user_agent: &'static str,
    direct: OnceLock<Client>,
    proxied: OnceLock<Client>,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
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
#[non_exhaustive]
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Scraper {
    #[must_use]
    pub const fn new(user_agent: &'static str) -> Self { Self { user_agent, direct: OnceLock::new(), proxied: OnceLock::new() } }

    fn client(&self, endpoint: &Url) -> reqwest::Result<&Client> {
        let client = Client::builder().user_agent(self.user_agent);
        let (held, client) = if is_loopback(endpoint) { (&self.direct, client.no_proxy()) } else { (&self.proxied, client) };
        held.get_or_try_init(|| client.build())
    }

    pub async fn scrape(&self, endpoint: &Url, timeout: Duration, max_bytes: NonZero<u64>, mut resource: Resource) -> Result<Scrape, ScrapeError> {
        let (started, [_, texts @ ..]) = (Instant::now(), &FORMATS);
        let address = endpoint.authority().rsplit('@').next().filter(|_| resource.attributes.iter().all(|held| held.key != SERVICE_INSTANCE_ID));
        resource.attributes.extend(attributes(address.map(|address| (SERVICE_INSTANCE_ID, address))));
        let exposed = async |formats: &[(&str, Format)]| {
            let (received, remaining) = (unix_nanos(Timestamp::now()), timeout.saturating_sub(started.elapsed()));
            let weighted = formats.iter().zip((2..formats.len() + 2).rev());
            let offered = weighted.format_with(",", |((media, _), weight), out| out(&format_args!("{media};escaping=allow-utf-8;q=0.{weight},{media};q=0.{weight}")));
            let request = self.client(endpoint)?.get(endpoint.clone()).timeout(remaining).header(ACCEPT, format!("{offered},*/*;q=0.1"));
            let request = request.header("x-prometheus-scrape-timeout-seconds", remaining.as_secs_f64().to_string());
            let response = request.send().await.map_err(reqwest::Error::without_url)?;
            let (status, media) = (response.status(), response.headers().get(CONTENT_TYPE).cloned());
            let body = Limited::new(Body::from(response), usize::try_from(max_bytes.get()).unwrap_or(usize::MAX)).collect().await.map(Collected::to_bytes);
            let is_plain = endpoint.query().is_none() && endpoint.username().is_empty() && endpoint.password().is_none();
            let message = || body.as_deref().ok().filter(|_| is_plain).and_then(|read| excerpt(&String::from_utf8_lossy(read))).unwrap_or_default();
            status.is_success().ok_or_else(|| ScrapeError::Status { status, message: message() })?;
            let format = media.map(|header| {
                let answered = header.to_str().unwrap_or_default().split(';').next().unwrap_or_default().trim();
                let known = FORMATS.iter().find(|(accepted, _)| accepted.split(';').next().is_some_and(|kind| kind.eq_ignore_ascii_case(answered)));
                known.map(|(_, format)| *format).ok_or_else(|| ScrapeError::ContentType(header.clone()))
            });
            let format = format.transpose()?;
            let exposition = body.map_err(|error| error.downcast::<reqwest::Error>().map_or(ScrapeError::Size(max_bytes.get()), |error| error.without_url().into()))?;
            let described = resource.clone();
            Ok::<_, ScrapeError>((format, spawn_blocking(move || convert_exposition(&exposition, format, received, &described)).await?))
        };
        Ok(match exposed(&FORMATS).await? {
            (Some(Format::Protobuf), read) if read.refused.iter().any(|lost| matches!(lost, FamilyError::Syntax(_))) => exposed(texts).await.map_or(read, |(_, stated)| stated),
            (_, read) => read,
        })
    }
}

#[must_use]
pub fn parse(exposition: &[u8], received: Timestamp, resource: &Resource) -> Scrape { convert_exposition(exposition, None, unix_nanos(received), resource) }

fn convert_exposition(exposition: &[u8], announced: Option<Format>, received: u64, resource: &Resource) -> Scrape {
    let format = announced.unwrap_or_else(|| Format::Text(if exposition.trim_ascii_end().ends_with(b"# EOF") { TextFormat::OpenMetrics } else { TextFormat::Prometheus }));
    let typed = if let Format::Text(dialect) = format { declare_untyped_families(exposition, dialect) } else { exposition.into() };
    let (families, malformed): (Vec<_>, Vec<_>) = parse_payload(&typed, format).partition_result();
    let (targets, families): (Vec<_>, Vec<_>) = families.into_iter().partition(|family| family.name == "target_info" || (family.name == "target" && family.r#type == MetricType::Info));
    let targets = targets.iter().flat_map(|family| &family.metric).map(|sample| split_labels(sample, resource)).map(|([target, _], labels)| (target, labels)).into_group_map();
    let mut grouped = BTreeMap::<_, BTreeMap<_, Vec<_>>>::new();
    let mut refused = malformed.into_iter().map(FamilyError::Syntax).collect::<Vec<_>>();
    families.iter().for_each(|family| {
        let (metrics, failures) = family_metrics(family, format, received, resource);
        metrics.into_iter().for_each(|([target, scope], metric)| grouped.entry(target).or_default().entry(scope).or_default().push(metric));
        refused.extend(failures);
    });
    let resource_metrics = grouped.into_iter().map(|(target, scopes)| {
        let stated = iter::chain(&target, targets.get(&target).into_iter().flatten().flatten()).map(|(name, value)| (*name, *value)).collect::<BTreeMap<_, _>>();
        let mut resource = resource.clone();
        resource.attributes.retain(|attribute| !stated.contains_key(attribute.key.as_str()));
        resource.attributes.extend(attributes(stated));
        let scope_metrics = scopes.into_iter().map(|(mut labels, held)| {
            let is_stated = !labels.is_empty();
            let [name, version, schema_url] = ["name", "version", "schema_url"].map(|label| labels.remove(label).unwrap_or_default().to_owned());
            let scope = if is_stated { InstrumentationScope { name, version, attributes: attributes(labels), ..InstrumentationScope::default() } } else { instrumentation_scope() };
            ScopeMetrics { scope: Some(scope), metrics: held, schema_url }
        });
        ResourceMetrics { resource: Some(resource), scope_metrics: scope_metrics.collect(), ..ResourceMetrics::default() }
    });
    let batch = Batch::Metrics(ExportMetricsServiceRequest { resource_metrics: resource_metrics.collect() });
    Scrape { batch, refused }
}

fn declare_untyped_families(exposition: &[u8], dialect: TextFormat) -> Cow<'_, [u8]> {
    let mut family = (Cow::Borrowed(""), MetricType::Untyped);
    let lines = exposition.split_inclusive(|byte| *byte == b'\n').flat_map(|line| {
        let read = str::from_utf8(line).ok().and_then(|text| text_parse_family(text, dialect).ok()).filter(|read| !read.name.is_empty());
        let unstated = read.and_then(|MetricFamily { name, r#type, metric, .. }| {
            let is_sample = !metric.is_empty();
            let is_known = if is_sample { name.strip_prefix(&*family.0).is_some_and(|suffix| metric_type(family.1).2.contains(&suffix)) } else { r#type == MetricType::Untyped && name == family.0 };
            let stated = (is_sample && !is_known).then(|| format!("# TYPE {} unknown\n", serde_json::Value::from(&*name)));
            if !is_known {
                family = (name, r#type);
            }
            stated
        });
        [unstated.map_or_default(String::into_bytes).into(), Cow::Borrowed(line)]
    });
    lines.collect::<Vec<_>>().concat().into()
}

const fn metric_type(kind: MetricType) -> (&'static str, &'static str, &'static [&'static str]) {
    match kind {
        MetricType::Counter => ("counter", "_total", &["", "_total", "_created"]),
        MetricType::Gauge => ("gauge", "", &[""]),
        MetricType::GaugeHistogram => ("gaugehistogram", "", &["_bucket", "_gcount", "_gsum"]),
        MetricType::Histogram | MetricType::NativeHistogram | MetricType::HybridHistogram => ("histogram", "", &["_bucket", "_count", "_sum", "_created"]),
        MetricType::Info => ("info", "_info", &["", "_info"]),
        MetricType::StateSet => ("stateset", "", &[""]),
        MetricType::Summary => ("summary", "", &["", "_count", "_sum", "_created"]),
        MetricType::Untyped => ("unknown", "", &[""]),
    }
}

const UNITS: [&[(&str, &str)]; 4] = [
    &[("days", "d"), ("hours", "h"), ("minutes", "min"), ("seconds", "s"), ("milliseconds", "ms"), ("microseconds", "us"), ("nanoseconds", "ns")],
    &[("bytes", "By"), ("kibibytes", "KiBy"), ("mebibytes", "MiBy"), ("gibibytes", "GiBy"), ("tebibytes", "TiBy")],
    &[("kilobytes", "kBy"), ("megabytes", "MBy"), ("gigabytes", "GBy"), ("terabytes", "TBy")],
    &[("meters", "m"), ("volts", "V"), ("amperes", "A"), ("joules", "J"), ("watts", "W"), ("grams", "g"), ("celsius", "Cel"), ("hertz", "Hz"), ("percent", "%")],
];

fn family_metrics<'scrape>(family: &'scrape MetricFamily<'_>, format: Format, received: u64, resource: &Resource) -> (Vec<([BTreeMap<&'scrape str, &'scrape str>; 2], Metric)>, Vec<FamilyError>) {
    let (kind, suffix, _) = metric_type(family.r#type);
    let suffix = if format == Format::Text(TextFormat::OpenMetrics) { suffix } else { "" };
    let unit = family.unit.as_deref().unwrap_or_default();
    let described = Metric {
        name: format!("{}{suffix}", family.name.strip_suffix(suffix).unwrap_or(&family.name)),
        description: family.help.as_deref().unwrap_or_default().to_owned(),
        unit: UNITS.iter().copied().flatten().find(|(word, _)| *word == unit).map_or(unit, |(_, code)| *code).to_owned(),
        metadata: attributes([("prometheus.type", kind)]),
        data: None,
    };
    let converted = family.metric.iter().map(|sample| {
        let (origin, labels) = split_labels(sample, resource);
        let is_unique = sample_labels(sample).iter().map(|label| &label.name).all_unique();
        let data = is_unique.ok_or(SeriesFault::Labels).and_then(|()| sample_data(&described.name, sample, received, &labels));
        data.map(|data| (origin, data)).map_err(|fault| (fault, sample_labels(sample).iter().map(|label| (label.name.to_string(), label.value.to_string())).collect()))
    });
    let (mut points, lost): (Vec<_>, Vec<_>) = converted.partition_result();
    points.sort_by(|(first, one), (second, other)| first.cmp(second).then(matches!(one, Data::ExponentialHistogram(_)).cmp(&matches!(other, Data::ExponentialHistogram(_)))));
    points.dedup_by(|(origin, more), (kept, data)| origin == kept && metric_data_points!(held = data, next = more => { held.data_points.append(&mut next.data_points); true }, _ => false));
    let metrics = points.into_iter().map(|(origin, data)| (origin, Metric { data: Some(data), ..described.clone() })).collect();
    let lost = lost.into_iter().into_group_map().into_iter().sorted_by_key(|(fault, _)| *fault);
    (metrics, lost.map(|(source, series)| FamilyError::Series { metric: described.name.clone(), series, source }).collect())
}

// --- [LABELS]

fn sample_labels<'scrape, 'text>(sample: &'scrape borrowed::Metric<'text>) -> &'scrape [LabelPair<'text>] {
    match &sample.value {
        MetricValue::Info(info) => &info.labels,
        _ => &sample.label,
    }
}

fn split_labels<'scrape>(sample: &'scrape borrowed::Metric<'_>, resource: &Resource) -> ([BTreeMap<&'scrape str, &'scrape str>; 2], BTreeMap<&'scrape str, &'scrape str>) {
    let stated = sample_labels(sample).iter().map(|label| (&*label.name, &*label.value)).filter(|(name, value)| *name != "__name__" && !value.is_empty());
    let (scope, mut labels): (_, BTreeMap<_, _>) = stated.partition_map(|(name, value)| name.strip_prefix("otel_scope_").map_or(Either::Right((name, value)), |name| Either::Left((name, value))));
    let target = [("job", SERVICE_NAME), ("instance", SERVICE_INSTANCE_ID)].into_iter().filter_map(|(label, attribute)| Some((attribute, labels.remove(label)?)));
    ([target.filter(|(attribute, value)| text(&resource.attributes, attribute) != Some(*value)).collect(), scope], labels)
}

fn attributes<'label>(labels: impl IntoIterator<Item = (&'label str, &'label str)>) -> Vec<KeyValue> {
    labels.into_iter().map(|(name, value)| (name, opentelemetry::Value::from(value.to_owned()))).collect::<Attributes>().0
}

// --- [POINTS]

fn sample_data(name: &str, sample: &borrowed::Metric<'_>, received: u64, labels: &BTreeMap<&str, &str>) -> Result<Data, SeriesFault> {
    let time = sample.timestamp.as_ref().map_or(Some(received), timestamp_nanos).ok_or(SeriesFault::Time)?;
    let is_marker = |value: f64| value.to_bits() == 0x7FF0_0000_0000_0002;
    let aggregation_temporality = AggregationTemporality::Cumulative.into();
    let point = |value| NumberDataPoint { value: Some(value), ..NumberDataPoint::default() };
    let gauge = |value| Data::Gauge(Gauge { data_points: vec![point(value)] });
    let sum = |is_monotonic, data_points| Data::Sum(Sum { data_points, aggregation_temporality, is_monotonic });
    let exponential = |held| Data::ExponentialHistogram(ExponentialHistogram { data_points: vec![held], aggregation_temporality });
    let (mut data, measured, created) = match &sample.value {
        MetricValue::Gauge(Number::Int(value)) | MetricValue::Untyped(Number::Int(value)) => (gauge(number_data_point::Value::AsInt(*value)), None, None),
        MetricValue::Gauge(Number::Float(value)) | MetricValue::Untyped(Number::Float(value)) => (gauge(number_data_point::Value::AsDouble(*value)), Some(*value), None),
        MetricValue::Info(_) => (sum(false, vec![point(number(1))]), None, None),
        MetricValue::StateSet(set) => {
            let states = set.states.iter().map(|state| NumberDataPoint { attributes: attributes([(name, &*state.name)]), ..point(number(state.enabled.into())) });
            (sum(false, states.collect()), None, None)
        }
        MetricValue::Counter(held) => {
            let value = match held.value {
                UnsignedNumber::Uint(value) => number(value),
                UnsignedNumber::Float(value) if value >= 0.0 || is_marker(value) => number_data_point::Value::AsDouble(value),
                UnsignedNumber::Float(_) => return Err(SeriesFault::Counter),
            };
            (sum(true, vec![NumberDataPoint { exemplars: exemplars(&held.exemplar, time), ..point(value) }]), Some(held.value.as_f64()), held.created_timestamp.as_ref())
        }
        MetricValue::Summary(held) => (Data::Summary(Summary { data_points: vec![summary_point(held)?] }), held.sample_sum.map(Number::as_f64), held.created_timestamp.as_ref()),
        MetricValue::GaugeHistogram(_) => return Err(SeriesFault::GaugeHistogram),
        MetricValue::NativeHistogram(held) => (exponential(exponential_point(held, time)?), held.sample_sum.map(Number::as_f64), held.created_timestamp.as_ref()),
        MetricValue::HybridHistogram { native, classic } if is_exponential(native) => {
            let held = exponential_point(native, time)?;
            let exemplars = if held.exemplars.is_empty() { classic_point(classic, time).map_or_default(|other| other.exemplars) } else { held.exemplars };
            (exponential(ExponentialHistogramDataPoint { exemplars, ..held }), native.sample_sum.map(Number::as_f64), native.created_timestamp.as_ref())
        }
        MetricValue::Histogram(held) | MetricValue::HybridHistogram { classic: held, .. } => {
            let data_points = vec![classic_point(held, time)?];
            (Data::Histogram(Histogram { data_points, aggregation_temporality }), held.sample_sum.map(Number::as_f64), held.created_timestamp.as_ref())
        }
    };
    let is_stale = measured.is_some_and(is_marker);
    metric_data_points!(series = &mut data => series.data_points.iter_mut().for_each(|held| {
        if is_stale {
            *held = <_>::default();
        }
        held.attributes.extend(attributes(labels.iter().map(|(label, value)| (*label, *value))));
        held.time_unix_nano = time;
        held.start_time_unix_nano = created.and_then(timestamp_nanos).filter(|start| *start <= time).unwrap_or_default();
        held.flags = u32::from(is_stale) * DataPointFlags::NoRecordedValueMask as u32;
    }));
    Ok(data)
}

fn summary_point(summary: &owned::Summary) -> Result<SummaryDataPoint, SeriesFault> {
    let shares = summary.quantile.iter().map(|held| ValueAtQuantile { quantile: held.quantile, value: held.value });
    let quantile_values = shares.sorted_by(|first, second| first.quantile.total_cmp(&second.quantile)).collect::<Vec<_>>();
    let is_valid = quantile_values.iter().all(|held| (0.0..=1.0).contains(&held.quantile)) && quantile_values.array_windows().all(|[first, second]| first.quantile < second.quantile);
    is_valid.ok_or(SeriesFault::Distribution)?;
    Ok(SummaryDataPoint { count: summary.sample_count.ok_or(SeriesFault::Count)?, sum: summary.sample_sum.map_or(0.0, Number::as_f64), quantile_values, ..SummaryDataPoint::default() })
}

fn classic_point(histogram: &borrowed::Histogram<'_>, time: u64) -> Result<HistogramDataPoint, SeriesFault> {
    let (count, stated) = match &histogram.counts {
        BucketCount::Int { sample_count, buckets } => (*sample_count, buckets.iter().map(|held| (held.upper_bound, held.cumulative_count, held.exemplar.as_ref())).collect::<Vec<_>>()),
        BucketCount::Float { sample_count, buckets } => {
            let counted = buckets.iter().map(|held| Ok((held.upper_bound, integer_count(held.cumulative_count)?, held.exemplar.as_ref())));
            (sample_count.map(integer_count).transpose()?, counted.collect::<Result<_, SeriesFault>>()?)
        }
    };
    let count = count.ok_or(SeriesFault::Count)?;
    let unstated = stated.iter().all(|(bound, ..)| *bound < f64::INFINITY).then_some((f64::INFINITY, count, None));
    let buckets = iter::chain(stated, unstated).sorted_by(|(first, ..), (second, ..)| first.total_cmp(second)).collect::<Vec<_>>();
    let is_ordered = matches!(buckets.last(), Some((f64::INFINITY, total, _)) if *total == count) && buckets.array_windows().all(|[(first, ..), (second, ..)]| first < second);
    let totals = iter::chain([0], buckets.iter().map(|(_, total, _)| *total));
    let bucket_counts = totals.tuple_windows().map(|(before, total)| total.checked_sub(before)).collect::<Option<Vec<_>>>();
    Ok(HistogramDataPoint {
        count,
        sum: histogram.sample_sum.map(Number::as_f64),
        bucket_counts: bucket_counts.filter(|_| is_ordered).ok_or(SeriesFault::Distribution)?,
        explicit_bounds: buckets.iter().map(|(bound, ..)| *bound).filter(|bound| *bound < f64::INFINITY).collect(),
        exemplars: exemplars(buckets.iter().filter_map(|(.., held)| *held), time),
        ..HistogramDataPoint::default()
    })
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "Only exact nonnegative integers strictly below 2^64 are converted")]
fn integer_count(value: f64) -> Result<u64, SeriesFault> {
    (value >= 0.0 && value < 2.0_f64.powi(u64::BITS.cast_signed()) && value.fract() == 0.0).then_some(value as u64).ok_or(SeriesFault::Fraction)
}

const SCHEMAS: RangeInclusive<i32> = -4..=8;

fn is_exponential(histogram: &NativeHistogram<'_>) -> bool {
    matches!(&histogram.counts, NativeCounts::Int { zero_count, positive_spans, negative_spans, .. }
        if SCHEMAS.contains(&histogram.schema) && (histogram.zero_threshold > 0.0 || *zero_count > 0 || !positive_spans.is_empty() || !negative_spans.is_empty()))
}

fn exponential_point(histogram: &NativeHistogram<'_>, time: u64) -> Result<ExponentialHistogramDataPoint, SeriesFault> {
    let NativeHistogram { schema: scale, zero_threshold, sample_sum, .. } = *histogram;
    SCHEMAS.contains(&scale).ok_or(SeriesFault::Schema(scale))?;
    let NativeCounts::Int { sample_count, zero_count, positive_spans, positive_deltas, negative_spans, negative_deltas } = &histogram.counts else { return Err(SeriesFault::Fraction) };
    let sum = sample_sum.map(Number::as_f64);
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
        exemplars: exemplars(&histogram.exemplars, time),
        zero_threshold,
        ..ExponentialHistogramDataPoint::default()
    })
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

fn exemplars<'scrape, 'text: 'scrape>(stated: impl IntoIterator<Item = &'scrape borrowed::Exemplar<'text>>, time: u64) -> Vec<Exemplar> {
    let converted = |held: &borrowed::Exemplar<'_>| {
        let labels = held.label.iter().map(|label| (&*label.name, &*label.value));
        let (mut identifiers, others): (BTreeMap<_, _>, Vec<_>) = labels.partition_map(|(name, value)| match hex::decode(value) {
            Ok(id) if matches!((name, id.len()), ("trace_id", 16) | ("span_id", 8)) && id.iter().any(|byte| *byte != 0) => Either::Left((name, id)),
            _ => Either::Right((name, value)),
        });
        let [trace_id, span_id] = ["trace_id", "span_id"].map(|name| identifiers.remove(name).unwrap_or_default());
        let time_unix_nano = held.timestamp.as_ref().and_then(timestamp_nanos).unwrap_or(time);
        Exemplar { trace_id, span_id, filtered_attributes: attributes(others), time_unix_nano, value: Some(exemplar::Value::AsDouble(held.value)) }
    };
    stated.into_iter().map(converted).collect()
}

fn timestamp_nanos(time: &owned::Timestamp) -> Option<u64> { u64::try_from(i128::from(time.seconds) * 1_000_000_000 + i128::from(time.nanos)).ok() }
