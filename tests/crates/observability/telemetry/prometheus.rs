use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use axum::Router;
use axum::http::header::{ACCEPT, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode};
use itertools::Itertools;
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::ExponentialHistogramDataPoint;
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::resource::v1::Resource;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::property_test;
use prost::Message;
use reqwest::Client;
use rstest::rstest;
use zirbana_faults::ran;
use zirbana_telemetry::Batch;
use zirbana_telemetry::prometheus::{FamilyError, Scrape, ScrapeError, SeriesFault, scrape};
use zirbana_telemetry::signals::text;

use crate::fixtures::{Failure, attributes, served};

// --- [TYPES] ---------------------------------------------------------------------------

const OPENMETRICS: &str = "application/openmetrics-text; version=1.0.0; charset=utf-8";

const PROTOBUF: &str = "application/vnd.google.protobuf; proto=io.prometheus.client.MetricFamily; encoding=delimited";

#[derive(Clone, PartialEq, Message)]
struct Family {
    #[prost(string, optional, tag = "1")]
    name: Option<String>,
    #[prost(int32, optional, tag = "3")]
    kind: Option<i32>,
    #[prost(message, repeated, tag = "4")]
    metric: Vec<Sample>,
}

#[derive(Clone, PartialEq, Message)]
struct Sample {
    #[prost(message, optional, tag = "7")]
    histogram: Option<Native>,
}

#[derive(Clone, PartialEq, Message)]
struct Native {
    #[prost(uint64, optional, tag = "1")]
    count: Option<u64>,
    #[prost(double, optional, tag = "2")]
    sum: Option<f64>,
    #[prost(message, repeated, tag = "3")]
    bucket: Vec<Bucket>,
    #[prost(double, optional, tag = "4")]
    count_float: Option<f64>,
    #[prost(sint32, optional, tag = "5")]
    schema: Option<i32>,
    #[prost(double, optional, tag = "6")]
    zero_threshold: Option<f64>,
    #[prost(uint64, optional, tag = "7")]
    zero_count: Option<u64>,
    #[prost(message, repeated, tag = "9")]
    negative_span: Vec<Span>,
    #[prost(sint64, repeated, tag = "10")]
    negative_delta: Vec<i64>,
    #[prost(message, repeated, tag = "12")]
    positive_span: Vec<Span>,
    #[prost(sint64, repeated, tag = "13")]
    positive_delta: Vec<i64>,
}

#[derive(Clone, PartialEq, Message)]
struct Bucket {
    #[prost(uint64, optional, tag = "1")]
    cumulative_count: Option<u64>,
    #[prost(double, optional, tag = "2")]
    upper_bound: Option<f64>,
}

#[derive(Clone, PartialEq, Message)]
struct Span {
    #[prost(sint32, optional, tag = "1")]
    offset: Option<i32>,
    #[prost(uint32, optional, tag = "2")]
    length: Option<u32>,
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn scraped(media: &'static str, exposition: Vec<u8>, limit: usize) -> Result<Result<Scrape, ScrapeError>, Failure> {
    let (endpoint, _serving) = served(Router::new().fallback(async move || ([(CONTENT_TYPE, media)], exposition))).await?;
    let limit = NonZero::new(limit as u64).ok_or("a limit")?;
    let resource = Resource { attributes: attributes(&[("service.name", "shop")]), ..Resource::default() };
    Ok(scrape(&Client::new(), &endpoint.parse()?, Duration::from_secs(8), limit, resource).await)
}

fn upper(schema: i32, index: i32) -> f64 { (f64::from(index) * (-f64::from(schema)).exp2()).exp2() }

fn bucket(schema: i32, value: f64) -> Option<i32> {
    let largest = value.min(f64::MAX);
    let octave = (-1_074..=1_024).find(|&exponent| largest <= f64::from(exponent).exp2())?;
    let below = if schema < 0 { (octave - 1) >> -schema } else { (octave - 1) << schema };
    Some((below..=262_144).find(|&index| largest <= upper(schema, index))? + i32::from(value.is_infinite()))
}

fn sparse(schema: i32, filled: i32, magnitudes: &[f64]) -> (Vec<Span>, Vec<i64>) {
    let mut held = BTreeMap::<i32, i64>::new();
    magnitudes.iter().filter_map(|value| bucket(schema, *value)).for_each(|index| *held.entry(index).or_default() += 1);
    let (mut spans, mut deltas, mut end, mut last) = (Vec::<Span>::new(), Vec::new(), 0, 0);
    for (index, count) in held {
        let gap = index - end;
        match spans.last_mut() {
            Some(span) if gap <= filled => {
                span.length = span.length.map(|length| length + gap.unsigned_abs() + 1);
                for _ in 0..gap {
                    deltas.push(-last);
                    last = 0;
                }
            }
            _ => spans.push(Span { offset: Some(gap), length: Some(1) }),
        }
        deltas.push(count - last);
        (end, last) = (index + 1, count);
    }
    (spans, deltas)
}

fn spans<const COUNT: usize>(stated: [(i32, u32); COUNT]) -> Vec<Span> { stated.map(|(offset, length)| Span { offset: Some(offset), length: Some(length) }).to_vec() }

fn family(native: Native) -> Vec<u8> { Family { name: Some("wait_seconds".to_owned()), kind: Some(4), metric: vec![Sample { histogram: Some(native) }] }.encode_length_delimited_to_vec() }

fn exponential(scrape: &Scrape) -> Option<ExponentialHistogramDataPoint> {
    scrape.batch.metrics().find_map(|(_, metric)| if let Data::ExponentialHistogram(held) = metric.data.as_ref()? { held.data_points.first().cloned() } else { None })
}

fn stated(pairs: &[(&str, &str)]) -> BTreeMap<String, String> { pairs.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect() }

fn text_of(held: &[KeyValue]) -> BTreeMap<String, String> { held.iter().map(|pair| (pair.key.clone(), text(held, &pair.key).unwrap_or_default().to_owned())).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_native_histogram_keeps_every_finite_observation_between_its_bounds(
    #[strategy = -4..=8_i32] schema: i32,
    #[strategy = 0..3_i32] filled: i32,
    #[strategy = vec(
        prop_oneof![
            Just(1.0),
            Just(-1.0),
            Just(0.0),
            Just(f64::MAX),
            Just(f64::INFINITY),
            Just(f64::NEG_INFINITY),
            -900.0..900.0,
            -0.01..0.01,
            (-1022.0..1023.0_f64).prop_map(f64::exp2),
            (-1022.0..1023.0_f64).prop_map(|exponent| -exponent.exp2())
        ],
        0..40
    )]
    observed: Vec<f64>,
) {
    const ZERO: f64 = 1.0e-6;
    let side = |sign: f64| observed.iter().map(|value| value * sign).filter(|value| *value > ZERO).collect::<Vec<_>>();
    let ((positive_span, positive_delta), (negative_span, negative_delta)) = (sparse(schema, filled, &side(1.0)), sparse(schema, filled, &side(-1.0)));
    let zeros = observed.iter().filter(|value| value.abs() <= ZERO).count() as u64;
    let sum = observed.iter().sum::<f64>();
    let native = Native {
        count: Some(observed.len() as u64),
        sum: Some(sum),
        schema: Some(schema),
        zero_threshold: Some(ZERO),
        zero_count: Some(zeros),
        negative_span,
        negative_delta,
        positive_span,
        positive_delta,
        ..Native::default()
    };
    let scraped = ran(scraped(PROTOBUF, family(native), 1 << 20))??;
    prop_assert!(scraped.refused.is_empty(), "{:?}", scraped.refused);
    let point = exponential(&scraped).ok_or_else(|| TestCaseError::fail("no exponential histogram"))?;
    let finite = observed.iter().filter(|value| value.is_finite()).count() as u64;
    prop_assert_eq!((point.count, point.sum.map(f64::to_bits), point.zero_count, point.zero_threshold), (finite, Some(sum.to_bits()), zeros, ZERO));

    let bound = |index: i32| (f64::from(index) * (-f64::from(point.scale)).exp2()).exp2();
    for (held, sign) in [(point.positive.clone(), 1.0), (point.negative.clone(), -1.0)] {
        let held = held.unwrap_or_default();
        let expected = side(sign).into_iter().filter(|value| value.is_finite()).collect::<Vec<_>>();
        let populated = (held.offset..).zip(held.bucket_counts).filter(|(_, count)| *count > 0).collect::<Vec<_>>();
        let counted = populated.iter().map(|(index, _)| (*index, expected.iter().filter(|value| (bound(*index) < **value) && (**value <= bound(index + 1))).count() as u64));
        let counted = counted.collect::<Vec<_>>();
        prop_assert_eq!(populated.iter().map(|(_, count)| count).sum::<u64>(), expected.len() as u64);
        prop_assert_eq!(populated, counted, "counts between the bounds OTLP gives each bucket");
    }
}

#[rstest]
#[case::gap_around_an_empty_span(
    Native { count: Some(5), schema: Some(0), zero_count: Some(1), positive_span: spans([(-2, 1), (1, 0), (2, 2)]), positive_delta: vec![1, 1, -1], ..Native::default() },
    (5, (-3, vec![1, 0, 0, 0, 2, 1]), (0, vec![]))
)]
#[case::infinity_beyond_the_largest_double(
    Native { count: Some(3), sum: Some(f64::INFINITY), schema: Some(0), positive_span: spans([(1_024, 2)]), positive_delta: vec![2, -1], ..Native::default() },
    (2, (1_023, vec![2]), (0, vec![]))
)]
#[case::infinity_at_the_coarsest_schema(
    Native { count: Some(2), sum: Some(f64::INFINITY), schema: Some(-4), positive_span: spans([(64, 2)]), positive_delta: vec![1, 0], ..Native::default() },
    (1, (63, vec![1]), (0, vec![]))
)]
#[case::infinity_at_the_finest_schema(
    Native { count: Some(2), sum: Some(f64::INFINITY), schema: Some(8), positive_span: spans([(262_144, 2)]), positive_delta: vec![1, 0], ..Native::default() },
    (1, (262_143, vec![1]), (0, vec![]))
)]
#[case::negative_infinity_alone(
    Native { count: Some(3), sum: Some(f64::NEG_INFINITY), schema: Some(0), negative_span: spans([(1_025, 1)]), negative_delta: vec![3], ..Native::default() },
    (0, (0, vec![]), (1_024, vec![]))
)]
#[case::smallest_double(
    Native { count: Some(1), sum: Some(5.0e-324), schema: Some(-4), positive_span: spans([(-67, 1)]), positive_delta: vec![1], ..Native::default() },
    (1, (-68, vec![1]), (0, vec![]))
)]
#[case::observation_that_is_no_number(
    Native { count: Some(4), sum: Some(f64::NAN), schema: Some(0), positive_span: spans([(0, 1)]), positive_delta: vec![3], ..Native::default() },
    (3, (-1, vec![3]), (0, vec![]))
)]
#[case::nothing_observed_yet(Native { count: Some(0), sum: Some(0.0), schema: Some(3), positive_span: spans([(0, 0)]), ..Native::default() }, (0, (-1, vec![]), (0, vec![])))]
#[tokio::test]
async fn a_native_histogram_reads_as_its_layout_by_hand(#[case] native: Native, #[case] want: (u64, (i32, Vec<u64>), (i32, Vec<u64>))) -> Result<(), Failure> {
    let (sum, scale) = (native.sum.map(f64::to_bits), native.schema);
    let read = scraped(PROTOBUF, family(native), 1 << 20).await??;
    let point = exponential(&read).ok_or_else(|| format!("no exponential histogram in {read:?}"))?;
    let [positive, negative] = [point.positive, point.negative].map(|side| side.map_or_default(|held| (held.offset, held.bucket_counts)));
    assert_eq!((point.count, positive, negative), want);
    assert_eq!((point.sum.map(f64::to_bits), Some(point.scale)), (sum, scale));
    Ok(())
}

#[rstest]
#[case::native_buckets(Native { schema: Some(0), positive_span: spans([(0, 1)]), positive_delta: vec![2], ..Native::default() }, true)]
#[case::schema_without_native_buckets(Native { schema: Some(0), ..Native::default() }, false)]
#[case::schema_otlp_lacks(Native { schema: Some(9), positive_span: spans([(0, 1)]), positive_delta: vec![2], ..Native::default() }, false)]
#[tokio::test]
async fn a_histogram_in_both_forms_reads_as_the_finest_otlp_can_hold(#[case] native: Native, #[case] is_native: bool) -> Result<(), Failure> {
    let bucket = vec![Bucket { cumulative_count: Some(2), upper_bound: Some(4.0) }];
    let read = scraped(PROTOBUF, family(Native { count: Some(2), sum: Some(2.0), bucket, ..native }), 1 << 20).await??;
    let classic = read.batch.metrics().find_map(|(_, metric)| if let Data::Histogram(held) = metric.data.as_ref()? { held.data_points.first().map(|point| point.bucket_counts.clone()) } else { None });
    assert_eq!((exponential(&read).map(|point| point.count), classic, read.refused.len()), (is_native.then_some(2), (!is_native).then(|| vec![2, 0]), 0));
    Ok(())
}

#[tokio::test]
async fn a_classic_histogram_keeps_its_scope_labels_and_the_count_of_each_bucket() -> Result<(), Failure> {
    let text = r#"# TYPE wait_seconds histogram
# UNIT wait_seconds seconds
wait_seconds_bucket{route="/cart",otel_scope_name="checkout",otel_scope_version="2",le="0.25"} 2 25.5
wait_seconds_bucket{route="/cart",otel_scope_name="checkout",otel_scope_version="2",le="1.0"} 7 25.5
wait_seconds_bucket{route="/cart",otel_scope_name="checkout",otel_scope_version="2",le="+Inf"} 11 25.5
wait_seconds_count{route="/cart",otel_scope_name="checkout",otel_scope_version="2"} 11 25.5
wait_seconds_sum{route="/cart",otel_scope_name="checkout",otel_scope_version="2"} 17.5 25.5
# EOF
"#;
    core::assert_matches!(scraped(OPENMETRICS, text.into(), text.len() - 1).await?, Err(ScrapeError::Size(limit)) if limit == text.len() as u64 - 1);
    let read = scraped(OPENMETRICS, text.into(), text.len()).await??;
    let Batch::Metrics(request) = &read.batch else { return Err("a scrape holds metrics".into()) };
    let scope = request.resource_metrics.iter().flat_map(|group| &group.scope_metrics).find_map(|scope| scope.scope.clone()).unwrap_or_default();
    assert_eq!((scope.name.as_str(), scope.version.as_str()), ("checkout", "2"));
    let (_, metric) = read.batch.metrics().next().ok_or("one metric")?;
    let Some(Data::Histogram(held)) = &metric.data else { return Err(format!("{metric:?} is no histogram").into()) };
    let [point] = &*held.data_points else { return Err(format!("{held:?} is no single point").into()) };
    assert_eq!((metric.unit.as_str(), point.time_unix_nano, point.count, point.sum), ("s", 25_500_000_000, 11, Some(17.5)));
    assert_eq!((&point.attributes, &*point.explicit_bounds, &*point.bucket_counts), (&attributes(&[("route", "/cart")]), &[0.25, 1.0][..], &[2, 5, 4][..]));
    Ok(())
}

#[rstest]
#[case::negative_counter("# TYPE odd counter\nodd_total -1\n", "odd_total", SeriesFault::Counter)]
#[case::shrinking_buckets("# TYPE odd histogram\nodd_bucket{le=\"1\"} 5\nodd_bucket{le=\"+Inf\"} 3\nodd_count 3\n", "odd", SeriesFault::Distribution)]
#[case::buckets_past_the_count("# TYPE odd histogram\nodd_bucket{le=\"1\"} 5\nodd_bucket{le=\"+Inf\"} 5\nodd_count 3\n", "odd", SeriesFault::Distribution)]
#[case::histogram_without_a_count("# TYPE odd histogram\nodd_sum 3\nodd_bucket{le=\"1\"} 5\nodd_bucket{le=\"+Inf\"} 5\n", "odd", SeriesFault::Count)]
#[case::fractional_bucket("# TYPE odd histogram\nodd_bucket{le=\"+Inf\"} 2.5\nodd_count 2.5\n", "odd", SeriesFault::Fraction)]
#[case::summary_without_a_count("# TYPE odd summary\nodd{quantile=\"0.5\"} 3\n", "odd", SeriesFault::Count)]
#[case::quantile_past_one("# TYPE odd summary\nodd{quantile=\"1.5\"} 3\nodd_count 1\n", "odd", SeriesFault::Distribution)]
#[case::gauge_histogram("# TYPE odd gaugehistogram\nodd_bucket{le=\"+Inf\"} 3\nodd_gcount 3\nodd_gsum 9\n", "odd", SeriesFault::GaugeHistogram)]
#[case::time_before_the_epoch("# TYPE odd gauge\nodd 1 -5\n", "odd", SeriesFault::Time)]
#[case::label_stated_twice("# TYPE odd gauge\nodd{a=\"1\",a=\"2\"} 1\n", "odd", SeriesFault::Labels)]
#[tokio::test]
async fn a_family_that_cannot_be_read_is_named_and_costs_no_other(#[case] odd: &str, #[case] name: &str, #[case] fault: SeriesFault) -> Result<(), Failure> {
    let text = format!("# TYPE before gauge\nbefore 1.5\n{odd}# TYPE jobs counter\njobs_total 7\n# EOF\n");
    let read = scraped(OPENMETRICS, text.into(), 1 << 20).await??;
    core::assert_matches!(&*read.refused, [FamilyError::Series { metric, series, source }] if metric == name && series.len() == 1 && *source == fault, "{:?}", read.refused);
    let values = read.batch.metrics().map(|(_, metric)| {
        (metric.name.as_str(), match &metric.data {
            Some(Data::Gauge(held)) => held.data_points.first().and_then(|point| point.value),
            Some(Data::Sum(held)) => held.data_points.first().and_then(|point| point.value),
            _ => None,
        })
    });
    assert_eq!(values.collect::<Vec<_>>(), [("before", Some(Value::AsDouble(1.5))), ("jobs_total", Some(Value::AsInt(7)))]);
    Ok(())
}

#[tokio::test]
async fn a_series_that_cannot_be_read_costs_no_other_of_its_family() -> Result<(), Failure> {
    let text = "# TYPE jobs counter\njobs_total{queue=\"mail\"} -1\njobs_total{queue=\"cart\"} 5\njobs_total{queue=\"cards\"} NaN\n# EOF\n";
    let read = scraped(OPENMETRICS, text.into(), 1 << 20).await??;
    let kept = read.batch.metrics().filter_map(|(_, metric)| if let Data::Sum(held) = metric.data.as_ref()? { Some(&held.data_points) } else { None }).flatten();
    assert_eq!(kept.map(|point| (text_of(&point.attributes), point.value)).collect::<Vec<_>>(), [(stated(&[("queue", "cart")]), Some(Value::AsInt(5)))]);
    let [lost @ FamilyError::Series { series, source, .. }] = &*read.refused else { return Err(format!("{:?}", read.refused).into()) };
    assert_eq!((&**series, *source), (&[stated(&[("queue", "mail")]), stated(&[("queue", "cards")])][..], SeriesFault::Counter));
    assert_eq!(lost.to_string(), "metric jobs_total lost 2 series, first {queue=\"mail\"}");
    Ok(())
}

#[tokio::test]
async fn an_endpoint_that_refuses_is_heard() -> Result<(), Failure> {
    let refusal = async || (StatusCode::FORBIDDEN, [(CONTENT_TYPE, "text/html")], format!("no such token{}", "é".repeat(4_096)));
    let (endpoint, _serving) = served(Router::new().fallback(refusal)).await?;
    let refused = scrape(&Client::new(), &endpoint.parse()?, Duration::from_secs(8), NonZero::<u64>::MAX, Resource::default()).await;
    core::assert_matches!(refused, Err(ScrapeError::Status { status, message }) if status == StatusCode::FORBIDDEN && message.starts_with("no such token") && message.len() == 4_095);
    Ok(())
}

#[rstest]
#[case::counter_in_openmetrics(OPENMETRICS, "# TYPE jobs counter\njobs_total 7\n# EOF\n", "jobs_total")]
#[case::counter_in_prometheus_text("text/plain; version=0.0.4", "# TYPE jobs_total counter\njobs_total 7\n", "jobs_total")]
#[case::name_beyond_ascii_words("text/plain; version=1.0.0; escaping=allow-utf-8", "# TYPE \"jobs.done\" counter\n{\"jobs.done\"} 7\n", "jobs.done")]
#[tokio::test]
async fn a_metric_has_the_name_of_its_samples_in_each_format(#[case] media: &'static str, #[case] text: &str, #[case] want: &str) -> Result<(), Failure> {
    let read = scraped(media, text.into(), 1 << 20).await??;
    assert_eq!(read.batch.metrics().map(|(_, metric)| metric.name.as_str()).collect::<Vec<_>>(), [want]);
    Ok(())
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
    let (endpoint, _serving) = served(Router::new().fallback(async move || ([(CONTENT_TYPE, OPENMETRICS)], text))).await?;
    let resource = Resource { attributes: attributes(&[("service.name", "shop"), ("tier", "bronze"), ("zone", "a")]), ..Resource::default() };
    let read = scrape(&Client::new(), &endpoint.parse()?, Duration::from_secs(8), NonZero::<u64>::MAX, resource).await?;
    let Batch::Metrics(request) = &read.batch else { return Err("a scrape holds metrics".into()) };
    let resources = request.resource_metrics.iter().map(|held| {
        let metrics = held.scope_metrics.iter().flat_map(|scope| &scope.metrics);
        let points = metrics.filter_map(|metric| if let Data::Gauge(gauge) = metric.data.as_ref()? { Some((metric.name.as_str(), &gauge.data_points)) } else { None });
        let points = points.flat_map(|(name, points)| points.iter().map(move |point| (name, text_of(&point.attributes), point.value)));
        (text_of(&held.resource.clone().unwrap_or_default().attributes), points.collect::<Vec<_>>())
    });
    let address = endpoint.strip_prefix("http://").ok_or("an address")?;
    let own = stated(&[("service.name", "shop"), ("service.instance.id", address), ("tier", "gold"), ("zone", "a")]);
    let other = stated(&[("service.name", "batch"), ("service.instance.id", "b:1"), ("tier", "iron"), ("zone", "a")]);
    let kept = vec![("up", stated(&[("route", "/cart")]), Some(Value::AsInt(1))), ("up", stated(&[]), Some(Value::AsInt(2)))];
    assert_eq!(resources.collect::<Vec<_>>(), [(own, kept), (other, vec![("up", stated(&[]), Some(Value::AsInt(0)))])]);
    Ok(())
}

#[tokio::test]
async fn an_exemplar_names_its_trace_where_the_identifier_is_one() -> Result<(), Failure> {
    let trace = "0af7651916cd43dd8448eb211c80319c";
    let text =
        format!("# TYPE wait histogram\nwait_bucket{{le=\"1\"}} 1 # {{trace_id=\"{trace}\",user=\"7\"}} 0.5 9.5\nwait_bucket{{le=\"+Inf\"}} 2 # {{trace_id=\"abc\"}} 3\nwait_count 2 20\n# EOF\n");
    let read = scraped(OPENMETRICS, text.into(), 1 << 20).await??;
    let points = read.batch.metrics().find_map(|(_, metric)| if let Data::Histogram(held) = metric.data.as_ref()? { Some(&held.data_points) } else { None });
    let held = points.into_iter().flatten().flat_map(|point| &point.exemplars).map(|held| (hex::encode(&held.trace_id), text_of(&held.filtered_attributes))).collect::<Vec<_>>();
    assert_eq!(held, [(trace.to_owned(), stated(&[("user", "7")])), (String::new(), stated(&[("trace_id", "abc")]))]);
    Ok(())
}

#[tokio::test]
async fn an_endpoint_is_asked_for_each_format_in_the_order_prometheus_prefers() -> Result<(), Failure> {
    let answer = async |headers: HeaderMap| {
        let accepted = headers.get(ACCEPT).and_then(|held| held.to_str().ok()).unwrap_or_default();
        let formats = accepted.split(',').enumerate();
        let asked = formats.format_with("", |(position, format), out| out(&format_args!("asked{{format=\"{}\"}} {position}\n", format.split(';').filter(|part| !part.starts_with("q=")).format(";"))));
        ([(CONTENT_TYPE, "text/plain; version=0.0.4")], format!("# TYPE asked gauge\n{asked}"))
    };
    let (endpoint, _serving) = served(Router::new().fallback(answer)).await?;
    let read = scrape(&Client::new(), &endpoint.parse()?, Duration::from_secs(8), NonZero::<u64>::MAX, Resource::default()).await?;
    let points = read.batch.metrics().find_map(|(_, metric)| if let Data::Gauge(held) = metric.data.as_ref()? { Some(&held.data_points) } else { None });
    let asked = points.into_iter().flatten().filter_map(|point| text(&point.attributes, "format"));
    let documented = [
        "application/vnd.google.protobuf;proto=io.prometheus.client.MetricFamily;encoding=delimited",
        "application/openmetrics-text;version=1.0.0;escaping=allow-utf-8",
        "application/openmetrics-text;version=0.0.1",
        "text/plain;version=1.0.0;escaping=allow-utf-8",
        "text/plain;version=0.0.4",
        "*/*",
    ];
    assert_eq!(asked.filter(|format| documented.contains(format)).collect::<Vec<_>>(), documented);
    Ok(())
}

#[rstest]
#[case::float_counts(Native { count_float: Some(2.5), schema: Some(0), zero_threshold: Some(1e-6), ..Native::default() }, SeriesFault::Fraction)]
#[case::custom_buckets(Native { count: Some(2), schema: Some(-53), positive_span: spans([(0, 1)]), positive_delta: vec![2], ..Native::default() }, SeriesFault::Schema(-53))]
#[case::buckets_over_the_count(Native { count: Some(1), schema: Some(0), positive_span: spans([(0, 1)]), positive_delta: vec![2], ..Native::default() }, SeriesFault::Distribution)]
#[case::buckets_under_the_count(Native { count: Some(3), sum: Some(1.0), schema: Some(0), positive_span: spans([(0, 1)]), positive_delta: vec![2], ..Native::default() }, SeriesFault::Distribution)]
#[case::bucket_below_zero(Native { count: Some(1), schema: Some(0), positive_span: spans([(0, 2)]), positive_delta: vec![1, -2], ..Native::default() }, SeriesFault::Distribution)]
#[case::spans_that_overlap(Native { count: Some(2), schema: Some(0), positive_span: spans([(0, 1), (-1, 1)]), positive_delta: vec![1, 0], ..Native::default() }, SeriesFault::Distribution)]
#[case::span_without_its_buckets(Native { count: Some(1), schema: Some(0), positive_span: spans([(0, 2)]), positive_delta: vec![1], ..Native::default() }, SeriesFault::Distribution)]
#[case::bucket_no_double_reaches(Native { count: Some(2), schema: Some(0), positive_span: spans([(0, 1), (i32::MAX, 1)]), positive_delta: vec![1, 0], ..Native::default() }, SeriesFault::Distribution)]
#[tokio::test]
async fn a_native_histogram_otlp_cannot_hold_is_named(#[case] native: Native, #[case] fault: SeriesFault) -> Result<(), Failure> {
    let read = scraped(PROTOBUF, family(native), 1 << 20).await??;
    core::assert_matches!(&*read.refused, [FamilyError::Series { metric, source, .. }] if metric == "wait_seconds" && *source == fault, "{read:?}");
    Ok(())
}

#[tokio::test]
async fn a_series_that_went_stale_has_no_value() -> Result<(), Failure> {
    let stale = f64::from_bits(0x7FF0_0000_0000_0002);
    let read = scraped(PROTOBUF, family(Native { count: Some(0), sum: Some(stale), schema: Some(0), zero_threshold: Some(1.0e-6), ..Native::default() }), 1 << 20).await??;
    let (_, metric) = read.batch.metrics().next().ok_or("one metric")?;
    let values = zirbana_telemetry::metrics::points(metric).flat_map(zirbana_telemetry::metrics::Point::readings).map(|reading| reading.value).collect::<Vec<_>>();
    assert_eq!(values, [None, None], "neither the count nor the sum of a series that is gone reads as zero");
    Ok(())
}
