use std::collections::HashMap;

use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use rstest::rstest;
use zirbana_reverse_proxy::traefik::Traffic;
use zirbana_telemetry::metrics::{Point, points};

// --- [VALUES] --------------------------------------------------------------------------

const PROXY_STARTED: i64 = 1_700_000_000;
const RELEASED: i64 = 1_700_000_300;
const READ: i64 = 1_700_000_600;

const STARTED: &str = "# TYPE process_start_time_seconds gauge\nprocess_start_time_seconds 1.7e+09\n";
const REQUESTS: &str = r#"# TYPE traefik_router_request_duration_seconds histogram
traefik_router_request_duration_seconds_bucket{code="200",method="GET",protocol="http",router="shop@file",service="shop_v1@file",le="0.1"} 3
traefik_router_request_duration_seconds_bucket{code="200",method="GET",protocol="http",router="shop@file",service="shop_v1@file",le="+Inf"} 3
traefik_router_request_duration_seconds_sum{code="200",method="GET",protocol="http",router="shop@file",service="shop_v1@file"} 0.25
traefik_router_request_duration_seconds_count{code="200",method="GET",protocol="http",router="shop@file",service="shop_v1@file"} 3
traefik_router_request_duration_seconds_bucket{code="502",method="GET",protocol="http",router="shop@file",service="shop_v1@file",le="0.1"} 0
traefik_router_request_duration_seconds_bucket{code="502",method="GET",protocol="http",router="shop@file",service="shop_v1@file",le="+Inf"} 1
traefik_router_request_duration_seconds_sum{code="502",method="GET",protocol="http",router="shop@file",service="shop_v1@file"} 1.5
traefik_router_request_duration_seconds_count{code="502",method="GET",protocol="http",router="shop@file",service="shop_v1@file"} 1
traefik_router_request_duration_seconds_bucket{code="200",method="GET",protocol="http",router="shop@file",service="shop_v2@file",le="0.1"} 2
traefik_router_request_duration_seconds_bucket{code="200",method="GET",protocol="http",router="shop@file",service="shop_v2@file",le="+Inf"} 2
traefik_router_request_duration_seconds_sum{code="200",method="GET",protocol="http",router="shop@file",service="shop_v2@file"} 0.125
traefik_router_request_duration_seconds_count{code="200",method="GET",protocol="http",router="shop@file",service="shop_v2@file"} 2
traefik_router_request_duration_seconds_bucket{code="200",method="GET",protocol="http",router="api@internal",service="api@internal",le="+Inf"} 9
traefik_router_request_duration_seconds_sum{code="200",method="GET",protocol="http",router="api@internal",service="api@internal"} 1
traefik_router_request_duration_seconds_count{code="200",method="GET",protocol="http",router="api@internal",service="api@internal"} 9
"#;

// --- [FIXTURES] ------------------------------------------------------------------------

fn totals(metrics: &[Metric]) -> HashMap<(String, u64), f64> {
    let readings = metrics.iter().flat_map(points).flat_map(Point::readings);
    readings.map(|reading| ((reading.name.into_owned(), reading.point.start_time_unix_nano), reading.value.unwrap_or_default())).into_grouping_map().sum()
}

fn counted(start: i64, [requests, errors, seconds]: [f64; 3]) -> HashMap<(String, u64), f64> {
    let named = [("route.requests", requests), ("route.errors", errors), ("route.request.duration_count", requests), ("route.request.duration_sum", seconds)];
    named.into_iter().map(|(name, value)| ((name.to_owned(), start.unsigned_abs() * 1_000_000_000), value)).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::from_the_start_of_the_proxy("shop_v1", None, PROXY_STARTED, [4.0, 1.0, 1.75])]
#[case::from_its_release("shop_v2", Some(RELEASED), RELEASED, [2.0, 0.0, 0.125])]
#[case::before_its_first_request("shop_v3", Some(RELEASED), RELEASED, [0.0, 0.0, 0.0])]
fn each_release_of_a_route_counts_its_own_requests(#[case] service: &str, #[case] released: Option<i64>, #[case] start: i64, #[case] want: [f64; 3]) -> Result<(), jiff::Error> {
    let traffic = Traffic::read(format!("{STARTED}{REQUESTS}").as_bytes(), Timestamp::from_second(READ)?);
    assert_eq!(traffic.services("shop").collect::<Vec<_>>(), ["shop_v1", "shop_v2"], "the services Traefik measured behind the route");
    assert_eq!(traffic.services("api").count(), 0, "a router of Traefik's own is no route");
    let released = released.map(Timestamp::from_second).transpose()?;
    assert_eq!(totals(&traffic.metrics("shop", service, released)), counted(start, want), "{service} released at {released:?}");
    Ok(())
}

#[rstest]
#[case::start_of_the_proxy(REQUESTS.to_owned())]
#[case::one_family(format!("{STARTED}traefik_router_request_duration_seconds_count{{router=\"shop@file\" 3\n"))]
fn a_service_without_requests_has_no_count_while_part_of_the_metrics_is_unread(#[case] exposition: String) -> Result<(), jiff::Error> {
    let traffic = Traffic::read(exposition.as_bytes(), Timestamp::from_second(READ)?);
    assert_eq!((traffic.failures.is_empty(), traffic.metrics("shop", "shop_v3", None)), (false, Vec::new()), "read from {exposition}");
    Ok(())
}
