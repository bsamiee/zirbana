use core::{iter, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use axum::http::header::{ACCEPT, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode};
use axum::{Router, body::Body};
use itertools::Itertools;
use opentelemetry_proto::tonic::metrics::v1::{ExponentialHistogramDataPoint, Metric};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::{tonic::common::v1::KeyValue, tonic::metrics::v1::metric::Data, tonic::metrics::v1::number_data_point::Value};
use proptest::strategy::{Just, Strategy};
use proptest::{array::uniform2, collection::btree_map, sample::select};
use proptest::{prop_assert_eq, prop_oneof, property_test, test_runner::TestCaseError};
use prost::Message;
use rstest::rstest;
use zirbana_faults::wire::served;
use zirbana_telemetry::prometheus::{Exposition, FamilyError, Scrape, ScrapeError, Scraper, SeriesFault, Target};
use zirbana_telemetry::signals::text;
use zirbana_telemetry::{Batch, metrics::points};

use crate::fixtures::{Failure, at, attributes};

// --- [VALUES] --------------------------------------------------------------------------

const OPENMETRICS: Option<&str> = Some("application/openmetrics-text; version=1.0.0; charset=utf-8");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Message)]
struct MetricFamily(#[prost(string, tag = "1")] String, #[prost(int32, tag = "3")] i32, #[prost(message, repeated, tag = "4")] Vec<MetricSample>);

#[derive(Clone, PartialEq, Message)]
struct MetricSample(#[prost(message, optional, tag = "7")] Option<NativeHistogram>);

#[derive(Clone, PartialEq, Message)]
struct NativeHistogram {
    #[prost(uint64, tag = "1")]
    count: u64,
    #[prost(double, optional, tag = "2")]
    sum: Option<f64>,
    #[prost(message, repeated, tag = "3")]
    bucket: Vec<ClassicBucket>,
    #[prost(double, tag = "4")]
    count_float: f64,
    #[prost(sint32, optional, tag = "5")]
    schema: Option<i32>,
    #[prost(double, tag = "6")]
    zero_threshold: f64,
    #[prost(uint64, tag = "7")]
    zero_count: u64,
    #[prost(message, repeated, tag = "9")]
    negative_span: Vec<BucketSpan>,
    #[prost(sint64, repeated, tag = "10")]
    negative_delta: Vec<i64>,
    #[prost(message, repeated, tag = "12")]
    positive_span: Vec<BucketSpan>,
    #[prost(sint64, repeated, tag = "13")]
    positive_delta: Vec<i64>,
    #[prost(double, repeated, tag = "14")]
    positive_count: Vec<f64>,
}

#[derive(Clone, PartialEq, Message)]
struct ClassicBucket(#[prost(uint64, tag = "1")] u64, #[prost(double, tag = "2")] f64);

#[derive(Clone, PartialEq, Message)]
struct BucketSpan(#[prost(sint32, tag = "1")] i32, #[prost(uint32, tag = "2")] u32);

// --- [OPERATIONS] ----------------------------------------------------------------------

fn offers(headers: &HeaderMap) -> impl Iterator<Item = &str> { headers.get(ACCEPT).and_then(|held| held.to_str().ok()).into_iter().flat_map(|held| held.split(',')) }
fn parsed(format: Exposition, exposition: impl AsRef<[u8]>) -> Scrape { format.parse(exposition.as_ref(), at(1), &Target::default()) }

fn exponential(read: &Scrape) -> Option<ExponentialHistogramDataPoint> {
    read.batch.metrics().find_map(|(_, metric)| if let Data::ExponentialHistogram(held) = metric.data.as_ref()? { held.data_points.first().cloned() } else { None })
}

fn labels(held: &[KeyValue]) -> impl Iterator<Item = String> { held.iter().map(|pair| format!("{}={}", pair.key, text(held, &pair.key).unwrap_or_default())).sorted() }

fn readings(metric: &Metric) -> impl Iterator<Item = String> {
    points(metric).flat_map(|point| {
        point.readings().map(move |reading| {
            let labels = iter::chain(labels(point.attributes), reading.quantile.map(|quantile| format!("quantile={quantile}"))).join(",");
            format!("{}{{{labels}}} {:?} {}", reading.name, reading.instrument, reading.value.map_or_else(|| "absent".to_owned(), |value| value.to_string()))
        })
    })
}

fn read_as(read: &Scrape) -> Vec<String> { read.batch.metrics().flat_map(|(_, metric)| readings(metric)).collect() }

// --- [FIXTURES] ------------------------------------------------------------------------

fn answering(media: Option<&'static str>, exposition: Vec<u8>) -> Router {
    let is_known = |offer: &str, format: &str| format.split("; ").filter(|part| !part.starts_with("charset")).all(|part| offer.split(';').contains(&part));
    Router::new().fallback(async move |headers: HeaderMap| {
        let is_offered = media.is_none_or(|media| offers(&headers).any(|offer| is_known(offer, media)));
        is_offered.then(|| (media.map(|media| [(CONTENT_TYPE, media)]), Body::from(exposition))).ok_or(StatusCode::NOT_ACCEPTABLE)
    })
}

async fn asked(answer: Router, described: &[(&'static str, &str)], limit: u64) -> Result<(String, Result<Scrape, ScrapeError>), Failure> {
    static SCRAPER: Scraper = Scraper::new("prometheus");
    let (endpoint, _serving) = served(answer).await?;
    let resource = Resource { attributes: attributes(described), ..Resource::default() };
    let read = SCRAPER.scrape(&endpoint.parse()?, Duration::from_secs(8), NonZero::new(limit).ok_or("a limit")?, Target { resource, honor_labels: true }).await;
    Ok((endpoint, read))
}

fn layouts() -> impl Strategy<Value = (i32, i32, [BTreeMap<i32, u64>; 2])> {
    (-4..=8_i32).prop_flat_map(|schema| {
        let [least, most] = [1_074, 1_024].map(|exponent: i32| (exponent << 8) >> (8 - schema));
        let index = prop_oneof![-8..8_i32, Just(-least), Just(most), Just(most + 1), -least..=most];
        (Just(schema), Just(most), uniform2(btree_map(index, 1..9_u64, 0..6)))
    })
}

fn sparse(held: &BTreeMap<i32, u64>, filled: i32, is_split: bool) -> (Vec<BucketSpan>, Vec<i64>) {
    let mut spans = Vec::from_iter(held.is_empty().then_some(BucketSpan(0, 0)));
    let (mut counts, mut end) = (vec![0], 0);
    for (index, count) in held {
        let gap = index - end;
        match spans.last_mut() {
            Some(BucketSpan(_, length)) if gap <= filled => {
                *length += gap.unsigned_abs() + 1;
                counts.extend(iter::repeat_n(0, gap.unsigned_abs() as usize));
            }
            _ if is_split => spans.extend([BucketSpan(gap - gap.clamp(0, 1), 0), BucketSpan(gap.clamp(0, 1), 1)]),
            _ => spans.push(BucketSpan(gap, 1)),
        }
        counts.push(count.cast_signed());
        end = index + 1;
    }
    (spans, counts.iter().tuple_windows().map(|(before, count)| count - before).collect())
}

fn family(native: NativeHistogram) -> Vec<u8> { MetricFamily("wait_seconds".to_owned(), 4, vec![MetricSample(Some(native))]).encode_length_delimited_to_vec() }
fn classic_histogram() -> NativeHistogram { NativeHistogram { count: 2, sum: Some(3.5), bucket: vec![ClassicBucket(2, 4.0)], ..NativeHistogram::default() } }

fn native_histogram(count: u64, schema: i32, positive_span: Vec<BucketSpan>, positive_delta: Vec<i64>) -> NativeHistogram {
    NativeHistogram { count, schema: Some(schema), positive_span, positive_delta, ..NativeHistogram::default() }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_native_histogram_keeps_each_bucket_a_double_reaches(
    #[strategy = layouts()] (schema, most, sides): (i32, i32, [BTreeMap<i32, u64>; 2]),
    #[strategy = 0..3_i32] filled: i32,
    is_split: bool,
    #[strategy = 0..3_u64] zeros: u64,
    #[strategy = 0..3_u64] not_numbers: u64,
    #[strategy = select(vec![0.0, 1.0e-6])] zero_threshold: f64,
) {
    let sum = if not_numbers == 0 { 2.5 } else { f64::NAN };
    let [(positive_span, positive_delta), (negative_span, negative_delta)] = sides.each_ref().map(|side| sparse(side, filled, is_split));
    let native = NativeHistogram {
        count: sides.iter().flat_map(BTreeMap::values).sum::<u64>() + zeros + not_numbers,
        sum: Some(sum),
        schema: Some(schema),
        zero_threshold,
        zero_count: zeros,
        negative_span,
        negative_delta,
        positive_span,
        positive_delta,
        ..NativeHistogram::default()
    };
    let read = parsed(Exposition::Protobuf, family(native));
    let point = exponential(&read).ok_or_else(|| TestCaseError::fail(format!("no exponential histogram in {read:?}")))?;
    let held = [point.positive, point.negative].map(|side| side.map_or_default(|held| (held.offset + 1..).zip(held.bucket_counts).filter(|(_, count)| *count > 0).collect::<BTreeMap<_, _>>()));
    let finite = sides.map(|side| side.into_iter().filter(|(index, _)| *index <= most).collect::<BTreeMap<_, _>>());
    let count = finite.iter().flat_map(BTreeMap::values).sum::<u64>() + zeros;
    prop_assert_eq!(held, finite, "OTLP names a bucket by its lower bound, one below the index of Prometheus");
    prop_assert_eq!((point.count, point.scale, point.zero_count, point.zero_threshold, point.sum.map(f64::to_bits)), (count, schema, zeros, zero_threshold, Some(sum.to_bits())));
}

#[rstest]
#[case::native_buckets(NativeHistogram { sum: Some(3.5), bucket: classic_histogram().bucket, ..native_histogram(2, 0, vec![BucketSpan(0, 1)], vec![2]) }, Ok(true))]
#[case::schema_without_native_buckets(NativeHistogram { schema: Some(0), ..classic_histogram() }, Ok(false))]
#[case::schema_otlp_lacks(NativeHistogram { sum: Some(3.5), bucket: classic_histogram().bucket, ..native_histogram(2, 9, vec![BucketSpan(0, 1)], vec![2]) }, Ok(false))]
#[case::whole_float_counts(NativeHistogram { sum: Some(3.5), count_float: 2.0, positive_count: vec![2.0], ..native_histogram(0, 0, vec![BucketSpan(0, 1)], vec![]) }, Ok(true))]
#[case::native_buckets_that_contradict_the_count(NativeHistogram { sum: Some(3.5), bucket: classic_histogram().bucket, ..native_histogram(2, 0, vec![BucketSpan(0, 1)], vec![9]) }, Ok(false))]
#[case::float_counts(NativeHistogram { count_float: 2.5, ..native_histogram(0, 0, vec![], vec![]) }, Err(SeriesFault::Fraction))]
#[case::custom_buckets(native_histogram(2, -53, vec![BucketSpan(0, 1)], vec![2]), Err(SeriesFault::Schema(-53)))]
#[case::buckets_over_the_count(native_histogram(1, 0, vec![BucketSpan(0, 1)], vec![2]), Err(SeriesFault::Distribution))]
#[case::buckets_under_the_count(native_histogram(3, 0, vec![BucketSpan(0, 1)], vec![2]), Err(SeriesFault::Distribution))]
#[case::bucket_below_zero(native_histogram(1, 0, vec![BucketSpan(0, 2)], vec![1, -2]), Err(SeriesFault::Distribution))]
#[case::spans_that_overlap(native_histogram(2, 0, vec![BucketSpan(0, 1), BucketSpan(-1, 1)], vec![1, 0]), Err(SeriesFault::Distribution))]
#[case::span_without_its_buckets(native_histogram(1, 0, vec![BucketSpan(0, 2)], vec![1]), Err(SeriesFault::Distribution))]
#[case::bucket_no_double_reaches(native_histogram(2, 0, vec![BucketSpan(0, 1), BucketSpan(i32::MAX, 1)], vec![1, 0]), Err(SeriesFault::Distribution))]
fn a_histogram_reads_in_the_finest_form_otlp_can_hold_or_is_named(#[case] native: NativeHistogram, #[case] expected: Result<bool, SeriesFault>) -> Result<(), Failure> {
    let read = parsed(Exposition::Protobuf, family(native));
    let held = match &*read.errors {
        [] => Ok(exponential(&read).is_some()),
        [FamilyError::Series { metric, source, .. }] if metric == "wait_seconds" => Err(*source),
        refused => return Err(format!("{refused:?}").into()),
    };
    let readings = expected.map_or("", |_| "wait_seconds_count{} Counter 2, wait_seconds_sum{} Counter 3.5");
    assert_eq!((held, read_as(&read).join(", ").as_str()), (expected, readings));
    Ok(())
}

#[tokio::test]
async fn an_endpoint_that_knows_every_format_answers_in_the_one_with_native_histograms() -> Result<(), Failure> {
    let answer = async |headers: HeaderMap| {
        let weight = |offer: &&str| offer.split(";q=").nth(1).and_then(|weight| weight.parse::<f64>().ok()).unwrap_or(1.0);
        let preferred = offers(&headers).max_by(|one, other| weight(one).total_cmp(&weight(other))).unwrap_or_default();
        ([(CONTENT_TYPE, preferred.to_owned())], family(native_histogram(2, 0, vec![BucketSpan(0, 1)], vec![2])))
    };
    let (_, read) = asked(Router::new().fallback(answer), &[], u64::MAX).await?;
    assert_eq!(exponential(&read?).map(|point| point.count), Some(2));
    Ok(())
}

#[rstest]
#[case::text_that_states_the_zero(Some("# TYPE jobs counter\njobs_total 0\n# EOF\n"), &["jobs_total{} Counter 0"], 0)]
#[case::text_with_a_refusal_of_its_own(Some("# TYPE jobs counter\njobs_total 0\n# TYPE odd counter\nodd_total -1\n# EOF\n"), &["jobs_total{} Counter 0"], 1)]
#[case::protobuf_alone(None, &["wait_seconds_count{} Counter 2", "wait_seconds_sum{} Counter 3.5"], 1)]
#[tokio::test]
async fn a_protobuf_answer_that_lacks_its_zero_gives_way_to_the_text_of_the_endpoint(#[case] text: Option<&'static str>, #[case] want: &[&str], #[case] refused: usize) -> Result<(), Failure> {
    const PROTOBUF: Option<&str> = Some("application/vnd.google.protobuf; proto=io.prometheus.client.MetricFamily; encoding=delimited");
    let answer = async move |headers: HeaderMap| {
        let without_its_zero = MetricFamily("jobs_total".to_owned(), 0, vec![MetricSample(None)]).encode_length_delimited_to_vec();
        let is_first = offers(&headers).any(|offer| offer.contains("protobuf"));
        let (media, exposition) = if is_first { (PROTOBUF, Some([without_its_zero, family(classic_histogram())].concat())) } else { (OPENMETRICS, text.map(Into::into)) };
        media.zip(exposition).map(|(media, exposition)| ([(CONTENT_TYPE, media)], exposition)).ok_or(StatusCode::NOT_ACCEPTABLE)
    };
    let (_, read) = asked(Router::new().fallback(answer), &[], u64::MAX).await?;
    let read = read?;
    assert_eq!((read_as(&read).as_slice(), read.errors.len()), (want.iter().map(|&held| held.to_owned()).collect::<Vec<_>>().as_slice(), refused), "{:?}", read.errors);
    Ok(())
}

#[test]
fn a_classic_histogram_keeps_its_scope_labels_exemplars_and_the_count_of_each_bucket() -> Result<(), Failure> {
    let exposition = r#"# TYPE wait_seconds histogram
# UNIT wait_seconds seconds
wait_seconds_bucket{route="/cart",otel_scope_name="checkout",otel_scope_version="2",le="0.25"} 2 25.5 # {trace_id="0af7651916cd43dd8448eb211c80319c",user="7"} 0.2 9.5
wait_seconds_bucket{route="/cart",otel_scope_name="checkout",otel_scope_version="2",le="1.0"} 7 25.5 # {trace_id="abcd"} 0.7
wait_seconds_count{route="/cart",otel_scope_name="checkout",otel_scope_version="2"} 11 25.5
wait_seconds_sum{route="/cart",otel_scope_name="checkout",otel_scope_version="2"} 17.5 25.5
wait_seconds_created{route="/cart",otel_scope_name="checkout",otel_scope_version="2"} 20 25.5
# EOF
"#;
    let read = parsed(Exposition::OpenMetrics, exposition);
    assert_eq!(read_as(&read), ["wait_seconds_count{route=/cart} Counter 11", "wait_seconds_sum{route=/cart} Counter 17.5"]);
    let Batch::Metrics(request) = &read.batch else { return Err("a scrape holds metrics".into()) };
    let scope = request.resource_metrics.iter().flat_map(|group| &group.scope_metrics).find_map(|scope| scope.scope.clone()).unwrap_or_default();
    assert_eq!((scope.name.as_str(), scope.version.as_str()), ("checkout", "2"));
    let (_, metric) = read.batch.metrics().next().ok_or("one metric")?;
    let Some(Data::Histogram(held)) = &metric.data else { return Err(format!("{metric:?} is no histogram").into()) };
    let [point] = &*held.data_points else { return Err(format!("{held:?} is no single point").into()) };
    assert_eq!((metric.unit.as_str(), text(&metric.metadata, "prometheus.type"), point.start_time_unix_nano, point.time_unix_nano), ("s", Some("histogram"), 20_000_000_000, 25_500_000_000));
    assert_eq!((&*point.explicit_bounds, &*point.bucket_counts), (&[0.25, 1.0][..], &[2, 5, 4][..]));
    let exemplars = point.exemplars.iter().map(|exemplar| format!("{} {} {}", hex::encode(&exemplar.trace_id), labels(&exemplar.filtered_attributes).join(","), exemplar.time_unix_nano));
    let traced = "0af7651916cd43dd8448eb211c80319c user=7 9500000000";
    assert_eq!(exemplars.collect::<Vec<_>>(), [traced, " trace_id=abcd 25500000000"], "an identifier that is none stays a label");
    Ok(())
}

#[tokio::test]
async fn an_exposition_is_read_up_to_its_limit() -> Result<(), Failure> {
    let (text, media) = ("# TYPE up gauge\nup 1\n", Some("text/plain"));
    let limit = text.len() as u64;
    let (_, whole) = asked(answering(media, text.into()), &[], limit).await?;
    assert_eq!(read_as(&whole?), ["up{} Gauge 1"]);
    let (_, refused) = asked(answering(media, text.into()), &[], limit - 1).await?;
    core::assert_matches!(refused, Err(ScrapeError::Size(held)) if held == limit - 1);
    Ok(())
}

#[rstest]
#[case::shrinking_buckets("# TYPE odd histogram\nodd_bucket{le=\"1\"} 5\nodd_bucket{le=\"+Inf\"} 3\nodd_count 3\n", "odd", SeriesFault::Distribution)]
#[case::buckets_past_the_count("# TYPE odd histogram\nodd_bucket{le=\"1\"} 5\nodd_bucket{le=\"+Inf\"} 5\nodd_count 3\n", "odd", SeriesFault::Distribution)]
#[case::histogram_without_a_count("# TYPE odd histogram\nodd_sum 3\nodd_bucket{le=\"1\"} 5\nodd_bucket{le=\"+Inf\"} 5\n", "odd", SeriesFault::Count)]
#[case::fractional_bucket("# TYPE odd histogram\nodd_bucket{le=\"+Inf\"} 2.5\nodd_count 2.5\n", "odd", SeriesFault::Fraction)]
#[case::summary_without_a_count("# TYPE odd summary\nodd{quantile=\"0.5\"} 3\n", "odd", SeriesFault::Count)]
#[case::quantile_past_one("# TYPE odd summary\nodd{quantile=\"1.5\"} 3\nodd_count 1\n", "odd", SeriesFault::Distribution)]
#[case::gauge_histogram("# TYPE odd gaugehistogram\nodd_bucket{le=\"+Inf\"} 3\nodd_gcount 3\nodd_gsum 9\n", "odd", SeriesFault::GaugeHistogram)]
#[case::time_before_the_epoch("# TYPE odd gauge\nodd 1 -5\n", "odd", SeriesFault::Time)]
#[case::label_stated_twice("# TYPE odd gauge\nodd{a=\"1\",a=\"2\"} 1\n", "odd", SeriesFault::Labels)]
fn a_family_that_cannot_be_read_is_named_and_costs_no_other(#[case] odd: &str, #[case] name: &str, #[case] fault: SeriesFault) {
    let text = format!("# TYPE before gauge\nbefore 1.5\n{odd}# TYPE jobs counter\njobs_total 7\n# EOF\n");
    let read = parsed(Exposition::OpenMetrics, text);
    core::assert_matches!(&*read.errors, [FamilyError::Series { metric, series, source }] if metric == name && series.len() == 1 && *source == fault, "{:?}", read.errors);
    assert_eq!(read_as(&read), ["before{} Gauge 1.5", "jobs_total{} Counter 7"]);
}

#[test]
fn a_series_that_cannot_be_read_costs_no_other_of_its_family() -> Result<(), Failure> {
    let text = "# TYPE jobs counter\njobs_total{queue=\"mail\"} -1\njobs_total{queue=\"cart\"} 9007199254740993\njobs_total{queue=\"cards\"} NaN\n# EOF\n";
    let read = parsed(Exposition::OpenMetrics, text);
    let kept = read.batch.metrics().filter_map(|(_, metric)| if let Data::Sum(held) = metric.data.as_ref()? { Some(&held.data_points) } else { None }).flatten();
    assert_eq!(kept.map(|point| (labels(&point.attributes).join(","), point.value)).collect::<Vec<_>>(), [("queue=cart".to_owned(), Some(Value::AsInt(9_007_199_254_740_993)))]);
    let [FamilyError::Series { series, source: SeriesFault::Counter, .. }] = &*read.errors else { return Err(format!("{:?}", read.errors).into()) };
    assert_eq!(series.iter().flat_map(BTreeMap::values).collect::<Vec<_>>(), ["mail", "cards"]);
    Ok(())
}

#[tokio::test]
async fn a_client_that_announces_openmetrics_2_and_writes_the_form_of_1_keeps_its_types() -> Result<(), Failure> {
    let answer = async || ([(CONTENT_TYPE, "application/openmetrics-text; version=2.0.0; charset=utf-8")], "# TYPE jobs counter\njobs_total 7\njobs_created 20\n# EOF\n");
    let (_, read) = asked(Router::new().fallback(answer), &[], u64::MAX).await?;
    assert_eq!(read_as(&read?), ["jobs_total{} Counter 7"]);
    Ok(())
}

#[tokio::test]
async fn an_endpoint_that_refuses_is_heard() -> Result<(), Failure> {
    let refusal = async || (StatusCode::FORBIDDEN, [(CONTENT_TYPE, "text/html")], format!("no such token{}", "é".repeat(100_000)));
    let (_, refused) = asked(Router::new().fallback(refusal), &[], u64::MAX).await?;
    core::assert_matches!(refused, Err(ScrapeError::Status { status, message }) if status == StatusCode::FORBIDDEN && message.starts_with("no such token") && message.len() <= 4_096);
    Ok(())
}

#[rstest]
#[case::counter_without_a_content_type(Exposition::guessed(b"jobs_total 7\n# EOF\n"), "# TYPE jobs counter\njobs_total 7\n# EOF\n", &["jobs_total{} Counter 7"])]
#[case::names_without_a_type(
    Exposition::Text,
    "alloc 1\nalloc_total 2\nalloc_total{of=\"b\"} 3\n# HELP wait of a query\nwait_count 4\nwait_sum 5\n# TYPE jobs gauge\njobs 6\njobs_total 7\n",
    &["alloc{} Gauge 1", "alloc_total{} Gauge 2", "alloc_total{of=b} Gauge 3", "wait_count{} Gauge 4", "wait_sum{} Gauge 5", "jobs{} Gauge 6", "jobs_total{} Gauge 7"]
)]
#[case::name_beyond_ascii_words(Exposition::Text, "# TYPE \"jobs.done\" counter\n{\"jobs.done\"} 7\n", &["jobs.done{} Counter 7"])]
#[case::name_with_an_escaped_quote(Exposition::Text, "# TYPE \"jobs\\\"done\" counter\n{\"jobs\\\"done\",of=\"b\"} 7\n", &["jobs\"done{of=b} Counter 7"])]
#[case::info(Exposition::OpenMetrics, "# TYPE build info\nbuild_info{version=\"2\"} 1\n# EOF\n", &["build_info{version=2} UpDownCounter 1"])]
#[case::states(Exposition::OpenMetrics, "# TYPE door stateset\ndoor{door=\"open\"} 1\ndoor{door=\"shut\"} 0\n# EOF\n", &["door{door=open} UpDownCounter 1", "door{door=shut} UpDownCounter 0"])]
#[case::summary(
    Exposition::OpenMetrics,
    "# TYPE wait summary\nwait{quantile=\"0.9\"} 4\nwait{quantile=\"0.5\"} 2\nwait_count 3\nwait_sum 9\n# EOF\n",
    &["wait_count{} Counter 3", "wait_sum{} Counter 9", "wait{quantile=0.5} Gauge 2", "wait{quantile=0.9} Gauge 4"]
)]
fn a_metric_reads_by_its_type_under_the_name_of_its_samples(#[case] format: Exposition, #[case] text: &str, #[case] want: &[&str]) {
    assert_eq!(read_as(&parsed(format, text)), want);
}

#[tokio::test]
async fn target_info_describes_the_resource_of_its_job_and_instance() -> Result<(), Failure> {
    let text = r#"# TYPE target info
target_info{tier="gold",region=""} 1
target_info{job="batch",instance="b:1",tier="iron"} 1
# TYPE up gauge
up{route="/cart",queue=""} 1
up{job="batch",instance="b:1"} 0
up{job="shop"} 2
# EOF
"#;
    let (endpoint, read) = asked(answering(OPENMETRICS, text.into()), &[("service.name", "shop"), ("tier", "bronze"), ("zone", "a")], u64::MAX).await?;
    let address = endpoint.trim_start_matches("http://");
    let own = format!("service.instance.id={address},service.name=shop,tier=gold,zone=a: up{{route=/cart}} Gauge 1, up{{}} Gauge 2");
    let other = "service.instance.id=b:1,service.name=batch,tier=iron,zone=a: up{} Gauge 0";
    assert_eq!(read?.batch.metrics().map(|(resource, metric)| format!("{}: {}", labels(resource).join(","), readings(metric).join(", "))).collect::<Vec<_>>(), [own.as_str(), other]);
    Ok(())
}

#[test]
fn a_target_keeps_its_identity_and_what_other_labels_said() {
    let text = "# TYPE up gauge\nup{job=\"batch\",instance=\"b:1\"} 0\nup{job=\"shop\",instance=\"east\"} 1\n# EOF\n";
    let attributes = attributes(&[("service.name", "shop"), ("service.instance.id", "east"), ("collection.source", "prometheus")]);
    let read = Exposition::OpenMetrics.parse(text.as_bytes(), at(1), &Target { resource: Resource { attributes, ..Resource::default() }, .. });
    let own = "service.instance.id=east,service.name=shop";
    let want = [format!("collection.source=prometheus,{own}: up{{}} Gauge 1"), format!("collection.source=prometheus,prometheus.instance=b:1,prometheus.job=batch,{own}: up{{}} Gauge 0")];
    assert_eq!(read.batch.metrics().map(|(resource, metric)| format!("{}: {}", labels(resource).join(","), readings(metric).join(", "))).collect::<Vec<_>>(), want);
}

#[test]
fn a_series_that_went_stale_has_no_value() {
    let stale = f64::from_bits(0x7FF0_0000_0000_0002);
    let read = parsed(Exposition::Protobuf, family(NativeHistogram { sum: Some(stale), schema: Some(0), ..NativeHistogram::default() }));
    assert_eq!(read_as(&read), ["wait_seconds_count{} Counter absent", "wait_seconds_sum{} Counter absent"]);
}
