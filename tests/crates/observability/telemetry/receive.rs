use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::io;

use jiff::Timestamp;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceResponse;
use opentelemetry_proto::tonic::collector::metrics::v1::metrics_service_client::MetricsServiceClient;
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, metric, number_data_point};
use opentelemetry_proto::tonic::resource::v1::Resource;
use prost::Message;
use reqwest::header::{ACCEPT, CONTENT_TYPE, VARY};
use reqwest::{Client, StatusCode, Url};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::time::timeout;
use tonic_types::Status;
use zirbana_telemetry::prometheus::scrape;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::storage::{Query, QueryKind, Retention};
use zirbana_telemetry::{Batch, OtlpReceiver, TelemetryStore};

use crate::fixtures::{DEADLINE, OPENMETRICS, PROTOBUF, attribute, gauge, retention};

// --- [VALUES] --------------------------------------------------------------------------

const JSON: &str = "application/json";
const PROMETHEUS: &str = "text/plain; version=0.0.4; charset=utf-8";

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn receiver_scrape_distinguishes_accepted_points_refused_batches_and_evictions() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let history = TelemetryStore::open(&directory.path().join("events.sqlite"), Retention { batches: NonZero::<u32>::MIN, ..retention() }).await?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let base = format!("http://{}", listener.local_addr()?);
    let (shutdown, closed) = oneshot::channel::<()>();
    let limits = Limits { body_bytes: 4096.try_into()?, requests: NonZero::<u16>::MIN, body_timeout: DEADLINE };
    let receiver = OtlpReceiver::new(history.clone(), limits).serve(listener, async move { closed.await.unwrap_or_default() });
    let observe = async {
        let _shutdown = shutdown;
        let client = Client::builder().timeout(DEADLINE).build()?;
        let ingest = format!("{base}/v1/metrics");
        let cart = gauge("cart", [(12_000_000_000, 5), (13_000_000_000, 8)]);
        let json = client.post(&ingest).json(&cart).send().await?;
        assert_eq!((json.status(), json.headers()[CONTENT_TYPE].to_str()?), (StatusCode::OK, JSON));
        assert_eq!(json.json::<ExportMetricsServiceResponse>().await?, ExportMetricsServiceResponse::default());

        let refusal = client.post(&ingest).header(CONTENT_TYPE, PROTOBUF).body([0x0F].to_vec()).send().await?;
        assert_eq!((refusal.status(), refusal.headers()[CONTENT_TYPE].to_str()?), (StatusCode::BAD_REQUEST, PROTOBUF));
        let reason = Status::decode(refusal.bytes().await?)?;
        assert_eq!(reason.code, 3);
        assert!(reason.message.contains("invalid wire type"), "{}", reason.message);

        let mail = gauge("mail", [(14_000_000_000, 11)]);
        let binary = client.post(&ingest).header(CONTENT_TYPE, PROTOBUF).body(mail.encode_to_vec()).send().await?;
        assert_eq!((binary.status(), binary.headers()[CONTENT_TYPE].to_str()?), (StatusCode::OK, PROTOBUF));
        assert_eq!(ExportMetricsServiceResponse::decode(binary.bytes().await?)?, ExportMetricsServiceResponse::default());

        let latest = gauge("ship", [(15_000_000_000, 13), (16_000_000_000, 21), (17_000_000_000, 32)]);
        let mut grpc = MetricsServiceClient::connect(base.clone()).await?;
        assert_eq!(grpc.export(latest.clone()).await?.into_inner(), ExportMetricsServiceResponse::default());
        drop(grpc);

        let scrape_url: Url = format!("{base}/metrics").parse()?;
        let exposition = async |accept: &str| {
            let response = client.get(scrape_url.clone()).header(ACCEPT, accept).send().await?.error_for_status()?;
            let content_type = response.headers()[CONTENT_TYPE].to_str()?.to_owned();
            assert_eq!(response.headers()[VARY], "Accept");
            Ok::<_, Box<dyn Error>>((content_type, response.text().await?))
        };
        let (prometheus_type, prometheus) = exposition("application/openmetrics-text;version=1.0.0;q=0.3,text/plain;version=0.0.4;q=0.8").await?;
        let (openmetrics_type, openmetrics) = exposition("text/plain;q=0,application/openmetrics-text;version=1.0.0").await?;
        let refused_format = client.get(scrape_url.clone()).header(ACCEPT, "application/openmetrics-text;q=0,text/plain;q=0,*/*;q=0.5").send().await?;
        assert_eq!(refused_format.status(), StatusCode::NOT_ACCEPTABLE);
        assert_eq!((prometheus_type.as_str(), prometheus.ends_with("# EOF\n"), openmetrics_type.as_str(), openmetrics.ends_with("# EOF\n")), (PROMETHEUS, false, OPENMETRICS, true),);
        let counters = prometheus
            .lines()
            .filter_map(|line| line.rsplit_once(' '))
            .filter(|(series, _)| !series.starts_with('#') && series.split('{').next().is_some_and(|name| name.ends_with("_total")))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            counters,
            BTreeMap::from([
                (r#"otlp_receiver_accepted_records_total{signal="metrics"}"#, "6"),
                ("otlp_receiver_evicted_batches_total", "2"),
                (r#"otlp_receiver_refused_batches_total{signal="metrics"}"#, "1"),
            ])
        );

        let resource = Resource { attributes: vec![attribute("service.name", "observation-receiver")], ..Resource::default() };
        let scrape_started = Timestamp::now();
        let batch = scrape(&client, &scrape_url, DEADLINE, NonZero::<u64>::MAX, resource.clone()).await?;
        let scrape_window = scrape_started.as_nanosecond()..=Timestamp::now().as_nanosecond();
        let Batch::Metrics(scraped) = batch else { return Err(io::Error::other("receiver scrape returned a non-metric signal").into()) };
        let [group] = scraped.resource_metrics.as_slice() else { return Err(io::Error::other("expected one resource for receiver metrics").into()) };
        let [scope] = group.scope_metrics.as_slice() else { return Err(io::Error::other("expected one scope for receiver metrics").into()) };
        assert_eq!(group.resource.as_ref(), Some(&resource));
        let mut metrics = scope.metrics.iter().collect::<Vec<_>>();
        metrics.sort_unstable_by(|left, right| left.name.cmp(&right.name));
        let [accepted, evicted, duration, refused] = metrics.as_slice() else {
            return Err(io::Error::other(format!("expected four receiver metrics, found {metrics:?}")).into());
        };
        for (metric, name, labels, value) in [
            (*accepted, "otlp_receiver_accepted_records", vec![attribute("signal", "metrics")], 6),
            (*evicted, "otlp_receiver_evicted_batches", vec![], 2),
            (*refused, "otlp_receiver_refused_batches", vec![attribute("signal", "metrics")], 1),
        ] {
            assert_eq!(metric.name, name);
            assert_matches!(metric.data.as_ref(), Some(metric::Data::Sum(sum))
                if sum.is_monotonic && sum.aggregation_temporality() == AggregationTemporality::Cumulative
                && matches!(sum.data_points.as_slice(), [point]
                    if point.value == Some(number_data_point::Value::AsInt(value)) && point.attributes == labels
                        && point.start_time_unix_nano == 0 && scrape_window.contains(&i128::from(point.time_unix_nano))), "{name}");
        }
        assert_eq!((duration.name.as_str(), duration.unit.as_str()), ("otlp_receiver_ingest_duration_seconds", "s"));
        assert_matches!(duration.data.as_ref(), Some(metric::Data::Histogram(histogram))
            if histogram.aggregation_temporality() == AggregationTemporality::Cumulative
            && matches!(histogram.data_points.as_slice(), [point]
                if point.count == 3 && point.attributes == [attribute("signal", "metrics")]
                    && point.start_time_unix_nano == 0 && scrape_window.contains(&i128::from(point.time_unix_nano))
                    && point.bucket_counts.len() == point.explicit_bounds.len() + 1
                    && point.bucket_counts.iter().sum::<u64>() == 3
                    && point.sum.is_some_and(|sum| sum.is_finite() && sum >= 0.0)));

        let report = history.batches(&Query { since: Some(Timestamp::UNIX_EPOCH), ..Query::default() }, QueryKind::Metrics.signals(), Timestamp::now()).await?;
        assert_matches!(report.records.as_slice(), [record] if matches!(&record.batch, Batch::Metrics(stored) if *stored == latest));
        Ok::<_, Box<dyn Error>>(())
    };
    let (receiver, observed) = timeout(DEADLINE, async { tokio::join!(receiver, observe) }).await?;
    receiver?;
    observed
}
