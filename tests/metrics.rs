use core::assert_matches;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeMap;
use core::time::Duration;
use std::error::Error;
use std::io;

use reqwest::Client;
use reqwest::header::HeaderMap;
use tempfile::TempDir;
use tiny_http::{Method, Response, Server};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use zirbana_deployment::observation::{open, retention};
use zirbana_metrics::receiver::{Limits, serve};
use zirbana_metrics::error::ExportError;
use zirbana_metrics::otlp::{Batch, Collector, Delivery, Destination, Protocol, Signal};

#[tokio::test]
async fn prometheus_accepts_otlp_with_an_empty_protobuf_reply_but_an_untyped_error_body_is_not_a_receipt() -> Result<(), Box<dyn Error>> {
    let http = Server::http((Ipv4Addr::LOCALHOST, 0)).map_err(io::Error::other)?;
    let url = format!("http://{}/api/v1/otlp", http.server_addr());
    let destination = Destination { endpoint: url.parse()?, protocol: Some(Protocol::HttpProtobuf) };
    let limit = Duration::from_secs(8);
    let receiver = tokio::task::spawn_blocking(move || {
        [b"".as_slice(), b"upstream unavailable"].into_iter().try_for_each(|body| {
            let mut request = http.recv_timeout(limit)?.ok_or_else(|| io::Error::other("missing export"))?;
            assert_eq!((request.method(), request.url()), (&Method::Post, "/api/v1/otlp/v1/metrics"));
            let mut sample = Vec::new();
            request.as_reader().read_to_end(&mut sample)?;
            assert!(!Batch::decode(Signal::Metrics, &sample)?.is_empty());
            request.respond(Response::from_data(body))
        })
    });
    let points = br#"{"resourceMetrics":[{"scopeMetrics":[{"metrics":[{"name":"requests","gauge":{"dataPoints":[{"asInt":"23","timeUnixNano":"1000000000"}]}}]}]}]}"#;
    let batch = Batch::decode_json(Signal::Metrics, points)?;
    let collector = Collector::new(Client::new(), destination, HeaderMap::new(), limit);
    let accepted = collector.send(&batch).await;
    let untyped = collector.send(&batch).await;
    receiver.await??;
    assert_eq!(accepted?, Delivery::Accepted { warning: None });
    assert_matches!(untyped, Err(ExportError::ContentType { actual: None, .. }));
    Ok(())
}

#[tokio::test]
async fn receiver_reports_accepted_points_refused_batches_and_evictions_separately() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let mut keep = retention();
    keep.batches = NonZero::<u32>::MIN;
    let history = open(&directory.path().join("events.sqlite"), keep).await?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let base = format!("http://{}", listener.local_addr()?);
    let (shutdown, closed) = oneshot::channel();
    let limits = Limits { body_bytes: 4096.try_into()?, requests: 2.try_into()?, body_timeout: Duration::from_secs(4) };
    let receiver = tokio::spawn(serve(listener, history, limits, async move { let _ = closed.await; }));
    let client = Client::builder().timeout(limits.body_timeout).build()?;
    let endpoint = format!("{base}/v1/metrics");
    let points = serde_json::json!({"resourceMetrics":[{"scopeMetrics":[{"metrics":[{"name":"orders","gauge":{"dataPoints":[{"asInt":"5"},{"asInt":"8"}]}}]}]}]});
    let batch = Batch::decode_json(Signal::Metrics, &serde_json::to_vec(&points)?)?;
    client.post(&endpoint).json(&points).send().await?.error_for_status()?;
    let refusal = client.post(&endpoint).header("content-type", "application/x-protobuf").body([0xff].to_vec()).send().await?;
    let collector = Collector::new(client.clone(), Destination { endpoint: base.parse()?, protocol: None }, HeaderMap::new(), limits.body_timeout);
    let accepted = collector.send(&batch).await;
    let response = client.get(format!("{base}/metrics")).send().await?;
    shutdown.send(()).unwrap();
    receiver.await??;
    assert_eq!(accepted?, Delivery::Accepted { warning: None });
    assert_eq!(refusal.status(), reqwest::StatusCode::BAD_REQUEST);
    let scrape = response.error_for_status()?.text().await?;
    let values = scrape.lines().filter(|line| !line.starts_with('#')).filter_map(|line| line.rsplit_once(' ')).map(|(metric, value)| value.parse::<u64>().map(|n| (metric, n))).collect::<Result<BTreeMap<_,_>,_>>()?;
    assert_eq!(values.get(r#"otlp_receiver_accepted_records_total{signal="metrics"}"#), Some(&4));
    assert_eq!(values.get(r#"otlp_receiver_refused_batches_total{signal="metrics"}"#), Some(&1));
    assert_eq!(values.get("otlp_receiver_evicted_batches_total"), Some(&1));
    Ok(())
}
