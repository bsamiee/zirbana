use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;
use std::io;

use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, metric};
use opentelemetry_proto::tonic::resource::v1::Resource;
use reqwest::{Client, Url};
use tiny_http::{Method, Response, Server};
use zirbana_telemetry::Batch;
use zirbana_telemetry::prometheus::{ScrapeError, scrape};

use crate::fixtures::{DEADLINE, OPENMETRICS, attribute, media, request_header};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn openmetrics_histogram_preserves_scope_labels_and_bucket_population_at_the_byte_limit() -> Result<(), Box<dyn Error>> {
    let exposition = br#"# TYPE checkout_duration_seconds histogram
# UNIT checkout_duration_seconds seconds
checkout_duration_seconds_bucket{route="/cart",otel_scope_name="checkout",otel_scope_version="2",le="0.25"} 2 25.5
checkout_duration_seconds_bucket{route="/cart",otel_scope_name="checkout",otel_scope_version="2",le="1.0"} 7 25.5
checkout_duration_seconds_bucket{route="/cart",otel_scope_name="checkout",otel_scope_version="2",le="+Inf"} 11 25.5
checkout_duration_seconds_count{route="/cart",otel_scope_name="checkout",otel_scope_version="2"} 11 25.5
checkout_duration_seconds_sum{route="/cart",otel_scope_name="checkout",otel_scope_version="2"} 17.5 25.5
# EOF
"#;
    let server = Server::http((Ipv4Addr::LOCALHOST, 0)).map_err(io::Error::other)?;
    let endpoint: Url = format!("http://{}/custom/metrics?view=cart", server.server_addr()).parse()?;
    let peer = tokio::task::spawn_blocking(move || {
        core::iter::repeat_with(|| {
            let exchange = server.recv_timeout(DEADLINE)?.ok_or_else(|| io::Error::other("missing Prometheus scrape"))?;
            let request = (exchange.method().clone(), exchange.url().to_owned(), request_header(&exchange, "Accept"));
            exchange.respond(Response::from_data(exposition.as_slice()).with_header(media(OPENMETRICS)?))?;
            Ok::<_, io::Error>(request)
        })
        .take(2)
        .collect::<Result<Vec<_>, _>>()
    });
    let client = Client::new();
    let resource = Resource { attributes: vec![attribute("service.name", "storefront")], ..Resource::default() };
    let bytes = u64::try_from(exposition.len())?;
    let accepted = scrape(&client, &endpoint, DEADLINE, bytes.try_into()?, resource.clone()).await;
    let refused = scrape(&client, &endpoint, DEADLINE, (bytes - 1).try_into()?, resource.clone()).await;
    let requests = peer.await??;
    let offers = requests
        .into_iter()
        .map(|(method, path, accept)| {
            let accept = accept.unwrap_or_default();
            let openmetrics = accept.split(',').next().and_then(|entry| entry.split(';').next()) == Some("application/openmetrics-text");
            let prometheus = accept.split(',').any(|entry| entry.trim_start().starts_with("text/plain;"));
            (method, path, openmetrics, prometheus)
        })
        .collect::<Vec<_>>();
    assert_eq!(offers, vec![(Method::Get, "/custom/metrics?view=cart".to_owned(), true, true); 2]);
    assert_matches!(refused, Err(ScrapeError::Size(limit)) if limit == bytes - 1);

    let Batch::Metrics(request) = accepted? else { return Err(io::Error::other("scrape produced a non-metric signal").into()) };
    let [group] = request.resource_metrics.as_slice() else { return Err(io::Error::other("expected one scraped resource").into()) };
    let [scope] = group.scope_metrics.as_slice() else { return Err(io::Error::other("expected one scraped instrumentation scope").into()) };
    let [metric] = scope.metrics.as_slice() else { return Err(io::Error::other("expected one scraped histogram").into()) };
    assert_eq!(group.resource.as_ref(), Some(&resource));
    assert_eq!(scope.scope.as_ref().map(|scope| (scope.name.as_str(), scope.version.as_str())), Some(("checkout", "2")));
    assert_eq!((metric.name.as_str(), metric.unit.as_str()), ("checkout_duration_seconds", "s"));
    let Some(metric::Data::Histogram(histogram)) = metric.data.as_ref() else { return Err(io::Error::other("scrape produced a non-histogram metric").into()) };
    let [point] = histogram.data_points.as_slice() else { return Err(io::Error::other("expected one histogram series for the route").into()) };
    assert_eq!(histogram.aggregation_temporality(), AggregationTemporality::Cumulative);
    assert_eq!((point.start_time_unix_nano, point.time_unix_nano, point.count, point.sum), (0, 25_500_000_000, 11, Some(17.5)));
    assert_eq!(((&*point.attributes), (&*point.explicit_bounds), (&*point.bucket_counts)), (&[attribute("route", "/cart")][..], &[0.25, 1.0][..], &[2, 5, 4][..]));
    Ok(())
}
