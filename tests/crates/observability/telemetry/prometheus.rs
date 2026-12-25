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
use proptest::sample::select;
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
    let answer = async move |headers: HeaderMap| {
        let accepted = headers.get(ACCEPT).and_then(|held| held.to_str().ok()).unwrap_or_default();
        let is_offered = accepted.split(',').any(|offer| media.split("; ").filter(|part| !part.starts_with("charset")).all(|part| offer.split(';').contains(&part)));
        if is_offered { Ok(([(CONTENT_TYPE, media)], exposition)) } else { Err(StatusCode::NOT_ACCEPTABLE) }
    };
    let (endpoint, _serving) = served(Router::new().fallback(answer)).await?;
    let limit = NonZero::new(limit as u64).ok_or("a limit")?;
    let resource = Resource { attributes: attributes(&[("service.name", "shop")]), ..Resource::default() };
    Ok(scrape(&Client::new(), &endpoint.parse()?, Duration::from_secs(8), limit, resource).await)
}

fn is_within(schema: i32, index: i32, value: f64) -> bool {
    let lift = if value < 1.0 { 200.0 } else { 0.0 };
    value * f64::exp2(lift) <= f64::from(index).mul_add((-f64::from(schema)).exp2(), lift).exp2()
}

fn bucket(schema: i32, value: f64) -> Option<i32> {
    let largest = value.min(f64::MAX);
    let octave = (-1_074..=1_024).find(|&exponent| largest <= f64::from(exponent).exp2())?;
    let below = if schema < 0 { (octave - 1) >> -schema } else { (octave - 1) << schema };
    Some((below..=262_144).find(|&index| is_within(schema, index, largest))? + i32::from(value.is_infinite()))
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
            _ if filled == 0 => spans.extend(self::spans([(gap, 0), (0, 1)])),
            _ => spans.extend(self::spans([(gap, 1)])),
        }
        deltas.push(count - last);
        (end, last) = (index + 1, count);
    }
    (spans, deltas)
}

fn spans<const COUNT: usize>(stated: [(i32, u32); COUNT]) -> Vec<Span> { stated.map(|(offset, length)| Span { offset: Some(offset), length: Some(length) }).to_vec() }

fn both() -> Native { Native { count: Some(2), sum: Some(2.0), bucket: vec![Bucket { cumulative_count: Some(2), upper_bound: Some(4.0) }], ..Native::default() } }

fn counted<const COUNT: usize>(count: u64, schema: i32, stated: [(i32, u32); COUNT], positive_delta: Vec<i64>) -> Native {
    Native { count: Some(count), sum: Some(1.0), schema: Some(schema), positive_span: spans(stated), positive_delta, ..Native::default() }
}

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
            2 => select(vec![1.0, -1.0, 0.0, f64::MAX, f64::from_bits(1), -f64::from_bits(1)]),
            1 => select(vec![f64::INFINITY, f64::NEG_INFINITY, f64::NAN]),
            4 => -900.0..900.0,
            4 => -0.01..0.01,
            8 => (-1074.0..1023.0_f64, select(vec![1.0, -1.0])).prop_map(|(exponent, sign)| sign * exponent.exp2())
        ],
        0..40
    )]
    observed: Vec<f64>,
    #[strategy = select(vec![0.0, 1.0e-6])] zero: f64,
) {
    let side = |sign: f64| observed.iter().map(|value| value * sign).filter(|value| *value > zero).collect::<Vec<_>>();
    let ((mut positive_span, positive_delta), (negative_span, negative_delta)) = (sparse(schema, filled, &side(1.0)), sparse(schema, filled, &side(-1.0)));
    if positive_span.is_empty() {
        positive_span = spans([(0, 0)]);
    }
    let zeros = observed.iter().filter(|value| value.abs() <= zero).count() as u64;
    let sum = observed.iter().sum::<f64>();
    let native = Native {
        count: Some(observed.len() as u64),
        sum: Some(sum),
        schema: Some(schema),
        zero_threshold: Some(zero),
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
    prop_assert_eq!((point.count, point.sum.map(f64::to_bits), point.zero_count, point.zero_threshold), (finite, Some(sum.to_bits()), zeros, zero));

    for (held, sign) in [(point.positive.clone(), 1.0), (point.negative.clone(), -1.0)] {
        let held = held.unwrap_or_default();
        let expected = side(sign).into_iter().filter(|value| value.is_finite()).collect::<Vec<_>>();
        let populated = (held.offset..).zip(held.bucket_counts).filter(|(_, count)| *count > 0).collect::<Vec<_>>();
        let counted = populated.iter().map(|(index, _)| (*index, expected.iter().filter(|value| !is_within(point.scale, *index, **value) && is_within(point.scale, index + 1, **value)).count() as u64));
        let counted = counted.collect::<Vec<_>>();
        prop_assert_eq!(populated.iter().map(|(_, count)| count).sum::<u64>(), expected.len() as u64);
        prop_assert_eq!(populated, counted, "counts between the bounds OTLP gives each bucket");
    }
}

#[rstest]
#[case::native_buckets_first(Native { schema: Some(0), positive_span: spans([(0, 1)]), positive_delta: vec![2], ..both() }, (Some(2), None, None))]
#[case::schema_without_native_buckets(Native { schema: Some(0), ..both() }, (None, Some(vec![2, 0]), None))]
#[case::schema_otlp_lacks_beside_classic_buckets(Native { schema: Some(9), positive_span: spans([(0, 1)]), positive_delta: vec![2], ..both() }, (None, Some(vec![2, 0]), None))]
#[case::float_counts(Native { count_float: Some(2.5), schema: Some(0), zero_threshold: Some(1e-6), ..Native::default() }, (None, None, Some(SeriesFault::Fraction)))]
#[case::custom_buckets(counted(2, -53, [(0, 1)], vec![2]), (None, None, Some(SeriesFault::Schema(-53))))]
#[case::buckets_over_the_count(counted(1, 0, [(0, 1)], vec![2]), (None, None, Some(SeriesFault::Distribution)))]
#[case::buckets_under_the_count(counted(3, 0, [(0, 1)], vec![2]), (None, None, Some(SeriesFault::Distribution)))]
#[case::bucket_below_zero(counted(1, 0, [(0, 2)], vec![1, -2]), (None, None, Some(SeriesFault::Distribution)))]
#[case::spans_that_overlap(counted(2, 0, [(0, 1), (-1, 1)], vec![1, 0]), (None, None, Some(SeriesFault::Distribution)))]
#[case::span_without_its_buckets(counted(1, 0, [(0, 2)], vec![1]), (None, None, Some(SeriesFault::Distribution)))]
#[case::bucket_no_double_reaches(counted(2, 0, [(0, 1), (i32::MAX, 1)], vec![1, 0]), (None, None, Some(SeriesFault::Distribution)))]
#[tokio::test]
async fn a_histogram_reads_in_the_finest_form_otlp_can_hold_or_is_named(#[case] native: Native, #[case] want: (Option<u64>, Option<Vec<u64>>, Option<SeriesFault>)) -> Result<(), Failure> {
    let read = scraped(PROTOBUF, family(native), 1 << 20).await??;
    let classic = read.batch.metrics().find_map(|(_, metric)| if let Data::Histogram(held) = metric.data.as_ref()? { held.data_points.first().map(|point| point.bucket_counts.clone()) } else { None });
    let faults = read.refused.iter().map(|refused| if let FamilyError::Series { metric, source, .. } = refused { (metric.as_str(), Some(*source)) } else { ("", None) });
    assert_eq!(faults.collect::<Vec<_>>(), want.2.map(|fault| ("wait_seconds", Some(fault))).into_iter().collect::<Vec<_>>());
    assert_eq!((exponential(&read).map(|point| point.count), classic), (want.0, want.1));
    Ok(())
}

#[tokio::test]
async fn a_classic_histogram_keeps_its_scope_labels_exemplars_and_the_count_of_each_bucket() -> Result<(), Failure> {
    let text = r#"# TYPE wait_seconds histogram
# UNIT wait_seconds seconds
wait_seconds_bucket{route="/cart",otel_scope_name="checkout",otel_scope_version="2",le="0.25"} 2 25.5 # {trace_id="0af7651916cd43dd8448eb211c80319c",user="7"} 0.2 9.5
wait_seconds_bucket{route="/cart",otel_scope_name="checkout",otel_scope_version="2",le="1.0"} 7 25.5 # {trace_id="abcd"} 0.7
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
    let exemplars = point.exemplars.iter().map(|exemplar| (hex::encode(&exemplar.trace_id), text_of(&exemplar.filtered_attributes), exemplar.time_unix_nano));
    let traced = ("0af7651916cd43dd8448eb211c80319c".to_owned(), stated(&[("user", "7")]), 9_500_000_000);
    assert_eq!(exemplars.collect::<Vec<_>>(), [traced, (String::new(), stated(&[("trace_id", "abcd")]), 25_500_000_000)], "an identifier that is none stays a label");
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
    let [FamilyError::Series { series, source, .. }] = &*read.refused else { return Err(format!("{:?}", read.refused).into()) };
    assert_eq!((&**series, *source), (&[stated(&[("queue", "mail")]), stated(&[("queue", "cards")])][..], SeriesFault::Counter));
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
async fn an_endpoint_that_knows_every_format_answers_in_the_one_with_native_histograms() -> Result<(), Failure> {
    let answer = async |headers: HeaderMap| {
        let accepted = headers.get(ACCEPT).and_then(|held| held.to_str().ok()).unwrap_or_default();
        let weight = |offer: &&str| offer.split(";q=").nth(1).and_then(|weight| weight.parse::<f64>().ok()).unwrap_or(1.0);
        let preferred = accepted.split(',').max_by(|one, other| weight(one).total_cmp(&weight(other))).unwrap_or_default();
        ([(CONTENT_TYPE, preferred.to_owned())], family(counted(2, 0, [(0, 1)], vec![2])))
    };
    let (endpoint, _serving) = served(Router::new().fallback(answer)).await?;
    let read = scrape(&Client::new(), &endpoint.parse()?, Duration::from_secs(8), NonZero::<u64>::MAX, Resource::default()).await?;
    assert_eq!(exponential(&read).map(|point| point.count), Some(2), "{read:?}");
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
