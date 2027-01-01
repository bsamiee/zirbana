use core::assert_matches;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry_proto::tonic::common::v1::{AnyValue, any_value::Value};
use opentelemetry_proto::tonic::metrics::v1::Metric;
use rstest::rstest;
use zirbana_reverse_proxy::traefik::{Traffic, TrafficError};
use zirbana_telemetry::metrics::{Point, points};

// --- [VALUES] --------------------------------------------------------------------------

const PROXY_STARTED: i64 = 1_700_000_000;
const RELEASED: i64 = 1_700_000_300;
const READ: i64 = 1_700_000_600;

const STARTED: &str = "# TYPE process_start_time_seconds gauge\nprocess_start_time_seconds 1.7e+09\n";

// --- [TYPES] ---------------------------------------------------------------------------

type Labels<'text> = [(&'text str, &'text str); 3];

// --- [OPERATIONS] ----------------------------------------------------------------------

fn totals(metrics: &[Metric]) -> HashMap<(String, u64), f64> {
    let readings = metrics.iter().flat_map(points).flat_map(Point::readings);
    readings.map(|reading| ((reading.name.into_owned(), reading.point.start_time_unix_nano), reading.value.unwrap_or_default())).into_grouping_map().sum()
}

fn attributes(metric: &Metric) -> Vec<BTreeMap<&str, String>> {
    let shown = |value: Option<&AnyValue>| match value.and_then(|value| value.value.as_ref()) {
        Some(Value::StringValue(text)) => text.clone(),
        Some(Value::IntValue(number)) => number.to_string(),
        other => format!("{other:?}"),
    };
    points(metric).map(|point| point.attributes.iter().map(|attribute| (attribute.key.as_str(), shown(attribute.value.as_ref()))).collect()).collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

const fn labels<'text>(code: &'text str, method: &'text str, protocol: &'text str) -> Labels<'text> { [("code", code), ("method", method), ("protocol", protocol)] }

fn family(side: &str, rows: &[(&str, Labels<'_>, u64, f64)]) -> String {
    let name = format!("traefik_{side}_request_duration_seconds");
    let rows = rows.iter().format_with("", |(owner, labels, count, seconds), write| {
        let labels = labels.iter().format_with("", |(label, value), write| write(&format_args!("{label}=\"{value}\",")));
        let labels = format!("{labels}{side}=\"{owner}\"");
        write(&format_args!("{name}_bucket{{{labels},le=\"+Inf\"}} {count}\n{name}_sum{{{labels}}} {seconds}\n{name}_count{{{labels}}} {count}\n"))
    });
    format!("# TYPE {name} histogram\n{rows}")
}

fn traffic(families: &[String]) -> Result<Traffic, jiff::Error> { Ok(Traffic::read([STARTED, &families.concat()].concat().as_bytes(), Timestamp::from_second(READ)?)) }

fn counted<const NAMES: usize>(start: i64, values: [(&str, f64); NAMES]) -> HashMap<(String, u64), f64> {
    values.map(|(name, value)| ((name.to_owned(), start.unsigned_abs() * 1_000_000_000), value)).into()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_route_counts_the_requests_no_backend_answered_and_the_failures_grpc_reports() -> Result<(), jiff::Error> {
    let received = [
        ("shop@file", labels("200", "GET", "http"), 5, 0.375),
        ("shop@file", labels("503", "GET", "http"), 2, 0.25),
        ("shop@file", labels("5", "POST", "grpc"), 1, 0.0625),
        ("shop@file", labels("14", "POST", "grpc"), 1, 0.0625),
        ("shop@file", labels("2", "POST", "grpc"), 4, 0.25),
        ("api@internal", labels("500", "GET", "http"), 9, 1.0),
    ];
    let traffic = traffic(&[family("router", &received), family("service", &[("shop/0/v1@file", labels("200", "GET", "http"), 5, 0.375)])])?;
    let duration = "http.server.request.duration";
    let want = [("route.requests", 13.0), ("route.errors", 3.0), (&format!("{duration}_count"), 13.0), (&format!("{duration}_sum"), 1.0)];
    assert_eq!(totals(&traffic.route("shop")), counted(PROXY_STARTED, want), "Traefik writes 2 for a gRPC status it did not see, and 5 says what the caller did wrong");
    Ok(())
}

#[test]
fn a_route_without_requests_counts_zero_and_measures_nothing() -> Result<(), jiff::Error> {
    let traffic = traffic(&[])?;
    assert_eq!(totals(&traffic.route("shop")), counted(PROXY_STARTED, [("route.requests", 0.0), ("route.errors", 0.0)]));
    assert_eq!(traffic.revision("shop", "v1", None), None, "no request, no duration");
    Ok(())
}

#[rstest]
#[case::from_the_start_of_the_proxy("v1", None, PROXY_STARTED, [4.0, 1.75])]
#[case::from_its_release("v2", Some(RELEASED), RELEASED, [2.0, 0.125])]
fn revisions_that_share_a_route_count_their_own_requests(#[case] revision: &str, #[case] released: Option<i64>, #[case] start: i64, #[case] sums: [f64; 2]) -> Result<(), jiff::Error> {
    let answered = [
        ("shop/0/v1@file", labels("200", "GET", "http"), 3, 0.25),
        ("shop/0/v1@file", labels("502", "GET", "http"), 1, 1.5),
        ("shop/0/v2@file", labels("200", "GET", "http"), 1, 0.0625),
        ("shop/1/v2@file", labels("200", "GET", "http"), 1, 0.0625),
    ];
    let traffic = traffic(&[family("service", &answered)])?;
    let released = released.map(Timestamp::from_second).transpose()?;
    let metric = traffic.revision("shop", revision, released);
    let [requests, seconds] = sums;
    let want = counted(start, [("http.client.request.duration_count", requests), ("http.client.request.duration_sum", seconds)]);
    assert_eq!(totals(metric.as_slice()), want, "{revision} released at {released:?}");
    Ok(())
}

#[rstest]
#[case::success(labels("200", "GET", "http"), &[("http.request.method", "GET"), ("http.response.status_code", "200"), ("network.protocol.name", "http")])]
#[case::error_of_the_client(labels("404", "GET", "websocket"), &[("error.type", "404"), ("http.request.method", "GET"), ("http.response.status_code", "404"), ("network.protocol.name", "websocket")])]
#[case::unknown_method(labels("200", "EXTENSION_METHOD", "http"), &[("http.request.method", "_OTHER"), ("http.response.status_code", "200"), ("network.protocol.name", "http")])]
#[case::grpc_refusal(
    labels("5", "POST", "grpc-web"),
    &[("http.request.method", "POST"), ("network.protocol.name", "grpc-web"), ("rpc.response.status_code", "NOT_FOUND"), ("rpc.system.name", "grpc")]
)]
#[case::grpc_failure(
    labels("4", "POST", "grpc"),
    &[("error.type", "DEADLINE_EXCEEDED"), ("http.request.method", "POST"), ("network.protocol.name", "grpc"), ("rpc.response.status_code", "DEADLINE_EXCEEDED"), ("rpc.system.name", "grpc")]
)]
#[case::grpc_without_a_status(labels("2", "POST", "grpc"), &[("http.request.method", "POST"), ("network.protocol.name", "grpc"), ("rpc.system.name", "grpc")])]
fn requests_carry_the_attributes_of_the_opentelemetry_conventions(#[case] labels: Labels<'_>, #[case] want: &[(&str, &str)]) -> Result<(), jiff::Error> {
    let traffic = traffic(&[family("service", &[("shop/0/v1@file", labels, 1, 0.5)])])?;
    let metric = traffic.revision("shop", "v1", None);
    let want = want.iter().copied().chain([("traefik.service", "shop/0/v1")]).map(|(name, value)| (name, value.to_owned())).collect::<BTreeMap<_, _>>();
    assert_eq!(metric.as_ref().map(attributes), Some(vec![want]), "{labels:?}");
    Ok(())
}

#[test]
fn a_route_without_requests_has_no_count_while_part_of_the_metrics_is_unread() -> Result<(), jiff::Error> {
    let read = |exposition: &str| Ok::<_, jiff::Error>(Traffic::read(exposition.as_bytes(), Timestamp::from_second(READ)?));
    let received = family("router", &[("blog@file", labels("200", "GET", "http"), 1, 0.5)]);
    let (unstarted, broken) = (read(&received)?, read(&format!("{STARTED}{received}traefik_router_request_duration_seconds_count{{router=\"shop@file\" 3\n"))?);
    assert_matches!(unstarted.failures.iter().map(Arc::as_ref).collect::<Vec<_>>()[..], [TrafficError::Start]);
    assert_matches!(broken.failures.iter().map(Arc::as_ref).collect::<Vec<_>>()[..], [TrafficError::Family(_), ..]);
    assert_eq!([unstarted, broken].map(|traffic| traffic.route("shop")), [Vec::new(), Vec::new()], "nobody knows whether shop had requests");
    Ok(())
}
