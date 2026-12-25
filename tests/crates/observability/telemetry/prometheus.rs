use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use axum::Router;
use axum::http::header::CONTENT_TYPE;
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::metrics::v1::{ExponentialHistogramDataPoint, exponential_histogram_data_point};
use opentelemetry_proto::tonic::resource::v1::Resource;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::property_test;
use prost::Message;
use reqwest::Client;
use rstest::rstest;
use zirbana_faults::ran;
use zirbana_telemetry::prometheus::{FamilyError, Scrape, ScrapeError, scrape};

use crate::fixtures::{Failure, attributes, served};

// --- [TYPES] ---------------------------------------------------------------------------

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

fn sparse(schema: i32, magnitudes: &[f64]) -> (Vec<Span>, Vec<i64>) {
    let mut held = BTreeMap::<i32, i64>::new();
    let buckets = magnitudes.iter().filter_map(|value| (-9_999..9_999).find(|&index| *value <= upper(schema, index)));
    buckets.for_each(|index| *held.entry(index).or_default() += 1);
    let (mut spans, mut deltas, mut end, mut last) = (Vec::<Span>::new(), Vec::new(), 0, 0);
    for (index, count) in held {
        match spans.last_mut() {
            Some(span) if index == end => span.length = span.length.map(|length| length + 1),
            _ => spans.push(Span { offset: Some(index - end), length: Some(1) }),
        }
        deltas.push(count - last);
        (end, last) = (index + 1, count);
    }
    (spans, deltas)
}

fn family(native: Native) -> Vec<u8> { Family { name: Some("wait_seconds".to_owned()), kind: Some(4), metric: vec![Sample { histogram: Some(native) }] }.encode_length_delimited_to_vec() }

fn exponential(scrape: &Scrape) -> Option<ExponentialHistogramDataPoint> {
    scrape.batch.metrics().find_map(|(_, metric)| if let Data::ExponentialHistogram(held) = metric.data.as_ref()? { held.data_points.first().cloned() } else { None })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_native_histogram_keeps_every_observation_between_its_bounds(
    #[strategy = -4..=8_i32] schema: i32,
    #[strategy = vec(prop_oneof![Just(1.0), Just(-1.0), Just(0.0), -900.0..900.0, -0.01..0.01], 0..40)] observed: Vec<f64>,
) {
    const ZERO: f64 = 1.0e-6;
    let side = |sign: f64| observed.iter().map(|value| value * sign).filter(|value| *value > ZERO).collect::<Vec<_>>();
    let ((positive_span, positive_delta), (negative_span, negative_delta)) = (sparse(schema, &side(1.0)), sparse(schema, &side(-1.0)));
    let zeros = observed.iter().filter(|value| value.abs() <= ZERO).count() as u64;
    let native = Native {
        count: Some(observed.len() as u64),
        sum: Some(observed.iter().sum()),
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
    prop_assert_eq!((point.count, point.sum, point.zero_count, point.zero_threshold), (observed.len() as u64, Some(observed.iter().sum()), zeros, ZERO));

    let bound = |index: i32| (f64::from(index) * (-f64::from(point.scale)).exp2()).exp2();
    let between = |held: &Option<exponential_histogram_data_point::Buckets>, sign: f64| {
        let held = held.clone().unwrap_or_default();
        let counted = (held.offset..).zip(&held.bucket_counts).map(|(index, _)| side(sign).iter().filter(|value| (bound(index) < **value) && (**value <= bound(index + 1))).count() as u64);
        (held.bucket_counts.clone(), counted.collect::<Vec<_>>(), side(sign).len() as u64)
    };
    for (stated, counted, all) in [between(&point.positive, 1.0), between(&point.negative, -1.0)] {
        prop_assert_eq!(stated.iter().sum::<u64>(), all);
        prop_assert_eq!(stated, counted, "counts between the bounds OTLP gives each bucket");
    }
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
    let media = "application/openmetrics-text; version=1.0.0; charset=utf-8";
    core::assert_matches!(scraped(media, text.into(), text.len() - 1).await?, Err(ScrapeError::Size(limit)) if limit == text.len() as u64 - 1);
    let read = scraped(media, text.into(), text.len()).await??;
    let zirbana_telemetry::Batch::Metrics(request) = &read.batch else { return Err("a scrape holds metrics".into()) };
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
#[case::negative_counter("# TYPE odd counter\nodd_total -1\n")]
#[case::shrinking_buckets("# TYPE odd histogram\nodd_bucket{le=\"1\"} 5\nodd_bucket{le=\"+Inf\"} 3\nodd_count 3\n")]
#[case::histogram_without_a_count("# TYPE odd histogram\nodd_sum 3\nodd_bucket{le=\"1\"} 5\n")]
#[case::summary_without_a_count("# TYPE odd summary\nodd{quantile=\"0.5\"} 3\n")]
#[case::gauge_histogram("# TYPE odd gaugehistogram\nodd_bucket{le=\"+Inf\"} 3\nodd_gcount 3\nodd_gsum 9\n")]
#[tokio::test]
async fn a_family_that_cannot_be_read_is_named_and_costs_no_other(#[case] odd: &str) -> Result<(), Failure> {
    let text = format!("# TYPE before gauge\nbefore 1.5\n{odd}# TYPE jobs counter\njobs_total 7\n# EOF\n");
    let read = scraped("application/openmetrics-text; version=1.0.0", text.into(), 1 << 20).await??;
    core::assert_matches!(&*read.refused, [FamilyError::Value { name, .. }] if name == "odd");
    let values = read.batch.metrics().map(|(_, metric)| {
        (
            metric.name.as_str(),
            match &metric.data {
                Some(Data::Gauge(held)) => held.data_points.first().and_then(|point| point.value),
                Some(Data::Sum(held)) => held.data_points.first().and_then(|point| point.value),
                _ => None,
            },
        )
    });
    assert_eq!(values.collect::<Vec<_>>(), [("before", Some(Value::AsDouble(1.5))), ("jobs", Some(Value::AsInt(7)))]);
    Ok(())
}

#[rstest]
#[case::float_counts(Native { count_float: Some(2.5), schema: Some(0), zero_threshold: Some(1e-6), ..Native::default() })]
#[case::custom_buckets(Native { count: Some(2), schema: Some(-53), positive_span: vec![Span { offset: Some(0), length: Some(1) }], positive_delta: vec![2], ..Native::default() })]
#[case::buckets_over_the_count(Native { count: Some(1), schema: Some(0), positive_span: vec![Span { offset: Some(0), length: Some(1) }], positive_delta: vec![2], ..Native::default() })]
#[tokio::test]
async fn a_native_histogram_otlp_cannot_hold_is_named(#[case] native: Native) -> Result<(), Failure> {
    let read = scraped(PROTOBUF, family(native), 1 << 20).await??;
    core::assert_matches!(&*read.refused, [FamilyError::Value { name, .. }] if name == "wait_seconds", "{read:?}");
    Ok(())
}

#[tokio::test]
async fn a_series_that_went_stale_has_no_value() -> Result<(), Failure> {
    let stale = f64::from_bits(0x7FF0_0000_0000_0002);
    let read = scraped(PROTOBUF, family(Native { count: Some(0), sum: Some(stale), schema: Some(0), zero_threshold: Some(1.0e-6), ..Native::default() }), 1 << 20).await??;
    let (_, metric) = read.batch.metrics().next().ok_or("one metric")?;
    let values = zirbana_telemetry::metrics::points(metric).into_iter().flat_map(|point| point.readings).map(|reading| reading.value).collect::<Vec<_>>();
    assert_eq!(values, [None, None], "neither the count nor the sum of a series that is gone reads as zero");
    Ok(())
}
