use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;

use jiff::Timestamp;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::metrics_service_client::MetricsServiceClient;
use opentelemetry_proto::tonic::collector::metrics::v1::{ExportMetricsPartialSuccess, ExportMetricsServiceRequest, ExportMetricsServiceResponse};
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, Gauge, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, metric, number_data_point};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span};
use prost::Message;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, VARY};
use reqwest::{Client, StatusCode, Url};
use tempfile::TempDir;
use tiny_http::{Header, Method, Response, Server};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::time::timeout;
use tonic_types::Status;
use uuid::Uuid;
use zirbana_monitoring::MonitoringStore;
use zirbana_telemetry::export::{Delivery, DeliveryError, Destination, Destinations, Protocol};
use zirbana_telemetry::metrics::prometheus::{ScrapeError, scrape};
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::storage::{Query, QueryKind, Retention, StoreError};
use zirbana_telemetry::{Batch, OtlpExporter, OtlpReceiver, TelemetryStore};

const DEADLINE: Duration = Duration::from_secs(8);
const PROTOBUF: &str = "application/x-protobuf";
const JSON: &str = "application/json";
const OPENMETRICS: &str = "application/openmetrics-text; version=1.0.0; charset=utf-8";
const PROMETHEUS: &str = "text/plain; version=0.0.4; charset=utf-8";

// --- [OTLP] ------------------------------------------------------------------------------

#[tokio::test]
async fn exporter_preserves_the_request_and_distinguishes_collector_receipts() -> Result<(), Box<dyn Error>> {
    let server = Server::http((Ipv4Addr::LOCALHOST, 0)).map_err(io::Error::other)?;
    let endpoint = format!("http://{}/api/v1/otlp", server.server_addr()).parse()?;
    let request = gauge("cart", [(11_250_000_000, 23), (19_500_000_000, 41)]);
    let batch = Batch::Metrics(request.clone());
    let partial = |rejected_data_points, error_message: &str| {
        ExportMetricsServiceResponse { partial_success: Some(ExportMetricsPartialSuccess { rejected_data_points, error_message: error_message.to_owned() }) }.encode_to_vec()
    };
    let replies = [
        Response::from_data(Vec::new()).with_status_code(429).with_header(header("Retry-After", "0")?),
        Response::from_data(Vec::new()),
        Response::from_data(b"upstream unavailable".to_vec()),
        Response::from_data(partial(0, "retention shortened")).with_header(media(PROTOBUF)?),
        Response::from_data(partial(1, "series limit")).with_header(media(PROTOBUF)?),
        Response::from_data(partial(3, "inconsistent receipt")).with_header(media(PROTOBUF)?),
        Response::from_data(Vec::new()).with_status_code(503).with_header(header("Retry-After", "60")?),
    ];
    let peer = tokio::task::spawn_blocking(move || {
        replies
            .into_iter()
            .map(|reply| {
                let mut exchange = server.recv_timeout(DEADLINE)?.ok_or_else(|| io::Error::other("missing OTLP export"))?;
                let mut body = Vec::new();
                exchange.as_reader().read_to_end(&mut body)?;
                let sent = (exchange.method().clone(), exchange.url().to_owned(), request_header(&exchange, "Content-Type"), ExportMetricsServiceRequest::decode(body.as_slice()));
                exchange.respond(reply)?;
                Ok::<_, io::Error>(sent)
            })
            .collect::<Result<Vec<_>, _>>()
    });
    let collector = OtlpExporter::new(Client::new(), &Destinations::from(Destination { endpoint, protocol: Some(Protocol::HttpProtobuf) }), HeaderMap::new(), DEADLINE);
    let accepted = collector.send(&batch).await;
    let untyped = collector.send(&batch).await;
    let warning = collector.send(&batch).await;
    let rejected = collector.send(&batch).await;
    let impossible = collector.send(&batch).await;
    let unavailable = collector.send(&batch).await;
    let sent = peer.await??.into_iter().map(|(method, path, media, body)| Ok((method, path, media, body?))).collect::<Result<Vec<_>, prost::DecodeError>>()?;
    assert_eq!(sent, vec![(Method::Post, "/api/v1/otlp/v1/metrics".to_owned(), Some(PROTOBUF.to_owned()), request); 7]);
    assert_eq!(
        (accepted?, warning?, rejected?),
        (Delivery::Accepted { warning: None }, Delivery::Accepted { warning: Some("retention shortened".to_owned()) }, Delivery::Rejected { records: 1, reason: "series limit".to_owned() },),
    );
    assert_matches!(untyped, Err(DeliveryError::ContentType { actual: None, expected: PROTOBUF }));
    assert_matches!(impossible, Err(DeliveryError::Count { reported: 3, sent: 2 }));
    assert_matches!(unavailable, Err(DeliveryError::Status { status: StatusCode::SERVICE_UNAVAILABLE, retry_after: Some(value), message: None }) if value == Duration::from_secs(60));
    Ok(())
}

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

// --- [HISTORY] ---------------------------------------------------------------------------

#[tokio::test]
async fn read_only_history_observes_commits_and_leaves_an_absent_database_absent() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let path = directory.path().join("events.sqlite");
    let at = Timestamp::from_second(24)?;
    let query = Query { since: Some(Timestamp::from_second(19)?), until: Some(at), ..Query::default() };
    let absent = TelemetryStore::open_read_only(&path).await?;
    let empty_page = absent.batches(&query, QueryKind::Metrics.signals(), at).await?;
    assert_matches!((empty_page.before, empty_page.records.as_slice()), (None, []));
    assert_matches!(fs_err::read_dir(directory.path())?.next(), None, "reading an absent history created files");

    let writer = TelemetryStore::open(&path, retention()).await?;
    let reader = TelemetryStore::open_read_only(&path).await?;
    let request = gauge("cart", [(20_000_000_000, 13)]);
    let retained = writer.record(&Batch::Metrics(request.clone()), at, None).await?;

    let changed = gauge("cart", [(20_000_000_000, 21)]);
    assert_matches!(reader.record(&Batch::Metrics(changed), at, None).await, Err(StoreError::ReadOnly));

    let committed_page = reader.batches(&query, QueryKind::Metrics.signals(), at).await?;
    assert_matches!(committed_page.records.as_slice(), [record] if Some(record.sequence) == retained.sequence && record.received == at && matches!(&record.batch, Batch::Metrics(batch) if *batch == request));
    Ok(())
}

#[tokio::test]
async fn an_alert_change_queues_one_notification_until_it_is_acknowledged() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let path = directory.path().join("checks.sqlite");
    let at = Timestamp::from_second(24)?;
    let alert = "cart/availability";
    assert_matches!(MonitoringStore::open_read_only(&path).await?.pending_notification(alert).await?, None);
    assert_matches!(fs_err::read_dir(directory.path())?.next(), None, "reading an absent store created files");

    let writer = MonitoringStore::open(&path).await?;
    let reader = MonitoringStore::open_read_only(&path).await?;
    let payload = r#"{"status":"firing"}"#;
    writer.record_alert(alert, at, true, payload).await?;
    writer.record_alert(alert, Timestamp::from_second(25)?, true, r#"{"status":"still firing"}"#).await?;
    let notification = reader.pending_notification(alert).await?.ok_or_else(|| io::Error::other("committed notification missing from reader"))?;
    assert_eq!(notification.payload, payload);
    assert_matches!(reader.record_alert(alert, Timestamp::from_second(26)?, false, r#"{"status":"resolved"}"#).await, Err(zirbana_monitoring::storage::StoreError::ReadOnly));
    assert_matches!(reader.acknowledge_notification(notification.sequence).await, Err(zirbana_monitoring::storage::StoreError::ReadOnly));
    assert_matches!(reader.pending_notification(alert).await?, Some(pending) if pending.sequence == notification.sequence && pending.delivery == notification.delivery && pending.payload == payload);
    writer.acknowledge_notification(notification.sequence).await?;
    assert_matches!(reader.pending_notification(alert).await?, None);
    Ok(())
}

#[tokio::test]
async fn history_replays_identity_without_duplicates_and_pages_surviving_measurements() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let path = directory.path().join("events.sqlite");
    let first = gauge("cart", [(10_000_000_000, 5), (20_000_000_000, 8)]);
    let changed = gauge("cart", [(10_000_000_000, 5), (20_000_000_000, 13)]);
    let unrelated = gauge("mail", [(20_000_000_000, 21)]);
    let mut newer = gauge("ship", [(20_000_000_000, 34)]);
    newer.resource_metrics.first_mut().and_then(|metric| metric.resource.as_mut()).ok_or_else(|| io::Error::other("missing resource on fixture"))?.attributes.push(attribute("host.name", "cart"));
    let keep = Retention { bytes: u64::try_from(changed.encoded_len() + newer.encoded_len())?.try_into()?, ..retention() };
    let history = TelemetryStore::open(&path, keep).await?;
    let identity = Some(Uuid::from_u128(31));
    let at = Timestamp::from_second;
    let original = history.record(&Batch::Metrics(first.clone()), at(30)?, identity).await?;
    let replay = history.record(&Batch::Metrics(first), at(31)?, identity).await?;
    assert_matches!((original.sequence, original.evicted, replay.sequence, replay.evicted), (Some(_), 0, None, 0));

    let mail = history.record(&Batch::Metrics(unrelated), at(32)?, None).await?;
    let current = history.record(&Batch::Metrics(changed.clone()), at(33)?, identity).await?;
    assert_eq!((mail.evicted, current.evicted), (0, 0));
    assert!(current.sequence > mail.sequence && mail.sequence > original.sequence);
    let arrival = at(34)?;
    let shipped = history.record(&Batch::Metrics(newer.clone()), arrival, None).await?;
    assert_eq!(shipped.evicted, 1);
    drop(history);

    let reopened = TelemetryStore::open(&path, keep).await?;
    let time = at(20)?;
    let filter = Query { since: Some(time), until: Some(time), limit: Some(NonZero::<u32>::MIN), ..Query::default() };
    let first_page = reopened.batches(&filter, QueryKind::Metrics.signals(), arrival).await?;
    assert_eq!((first_page.since, first_page.until, first_page.before), (time, time, shipped.sequence));
    assert_matches!(first_page.records.as_slice(), [record] if record.received == arrival && matches!(&record.batch, Batch::Metrics(metrics) if *metrics == newer));
    let filter = Query { before: first_page.before, ..filter };
    let earlier = reopened.batches(&filter, QueryKind::Metrics.signals(), arrival).await?;
    assert_matches!(reopened.latencies(&filter, arrival).await, Err(StoreError::Cursor(sequence)) if Some(sequence) == shipped.sequence);
    let remaining = gauge("cart", [(20_000_000_000, 13)]);
    assert_eq!(earlier.before, None);
    assert_matches!(earlier.records.as_slice(), [record] if Some(record.sequence) == current.sequence && matches!(&record.batch, Batch::Metrics(metrics) if *metrics == remaining));

    let selected = Query { before: None, service: Some("cart".to_owned()), ..filter.clone() };
    let cart_page = reopened.batches(&selected, QueryKind::Metrics.signals(), arrival).await?;
    assert_matches!(cart_page.records.as_slice(), [record] if Some(record.sequence) == current.sequence);

    let later = at(95)?;
    let oversized = gauge("cart", [(20_000_000_000, 55); 16]);
    let bytes = oversized.encoded_len();
    assert_matches!(reopened.record(&Batch::Metrics(oversized), later, identity).await, Err(StoreError::TooLarge { bytes: found, limit }) if found == bytes && limit == keep.bytes.get());
    let survivors = reopened.batches(&Query { limit: None, before: None, ..filter }, QueryKind::Metrics.signals(), arrival).await?;
    assert_matches!(survivors.records.as_slice(), [ship, cart] if [Some(ship.sequence), Some(cart.sequence)] == [shipped.sequence, current.sequence]);
    let refreshed = reopened.record(&Batch::Metrics(changed), later, None).await?;
    assert_eq!(refreshed.evicted, 2);
    assert!(refreshed.sequence > shipped.sequence);
    let refreshed_page = reopened.batches(&selected, QueryKind::Metrics.signals(), later).await?;
    assert_matches!(refreshed_page.records.as_slice(), [record] if Some(record.sequence) == refreshed.sequence && record.received == later);
    Ok(())
}

#[tokio::test]
async fn history_correlates_a_spanning_trace_with_only_its_logs_in_the_measurement_window() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let history = TelemetryStore::open(&directory.path().join("events.sqlite"), retention()).await?;
    let trace_id = [0x13; 16];
    let resource = Some(Resource { attributes: vec![attribute("service.name", "cart")], ..Resource::default() });
    let log = |trace: [u8; 16], time_unix_nano, observed_time_unix_nano, event: &str| LogRecord {
        trace_id: trace.into(),
        time_unix_nano,
        observed_time_unix_nano,
        event_name: event.to_owned(),
        ..LogRecord::default()
    };
    let selected = log(trace_id, 0, 21_000_000_000, "accepted");
    let logs = |log_records| ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs { resource: resource.clone(), scope_logs: vec![ScopeLogs { log_records, ..ScopeLogs::default() }], ..ResourceLogs::default() }],
    };
    let log_batch = logs(vec![log(trace_id, 18_000_000_000, 20_000_000_000, "earlier"), selected.clone(), log([0x32; 16], 21_000_000_000, 0, "another request")]);
    let at = Timestamp::from_second;
    let recorded_logs = history.record(&Batch::Logs(log_batch), at(23)?, None).await?;
    let selected_logs = logs(vec![selected]);
    let span = Span { trace_id: trace_id.into(), span_id: [0x26; 8].into(), name: "checkout".to_owned(), start_time_unix_nano: 19_000_000_000, end_time_unix_nano: 23_000_000_000, ..Span::default() };
    let spans = |spans| ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans { resource: resource.clone(), scope_spans: vec![ScopeSpans { spans, ..ScopeSpans::default() }], ..ResourceSpans::default() }],
    };
    let span_batch = spans(vec![span.clone(), Span { trace_id: vec![0x32; 16], span_id: vec![0x24; 8], ..span.clone() }]);
    let recorded_trace = history.record(&Batch::Traces(span_batch), at(24)?, None).await?;
    let selected_trace = spans(vec![span]);

    let query = Query { since: Some(at(20)?), until: Some(at(22)?), service: Some("cart".to_owned()), trace: Some(hex::encode(trace_id)), ..Query::default() };
    let as_of_logs = history.batches(&query, QueryKind::All.signals(), at(23)?).await?;
    assert_matches!(as_of_logs.records.as_slice(), [record] if Some(record.sequence) == recorded_logs.sequence && matches!(&record.batch, Batch::Logs(matched_logs) if *matched_logs == selected_logs));
    let later = history.batches(&query, QueryKind::All.signals(), at(24)?).await?;
    assert_matches!(later.records.as_slice(), [trace_record, log_record]
        if (Some(trace_record.sequence), Some(log_record.sequence)) == (recorded_trace.sequence, recorded_logs.sequence)
        && matches!((&trace_record.batch, &log_record.batch), (Batch::Traces(matched_trace), Batch::Logs(matched_logs)) if (matched_trace, matched_logs) == (&selected_trace, &selected_logs)));
    Ok(())
}

// --- [EXPOSITION] ------------------------------------------------------------------------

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

// --- [FIXTURES] --------------------------------------------------------------------------

fn header(name: &str, value: &str) -> io::Result<Header> { Header::from_bytes(name.as_bytes(), value.as_bytes()).map_err(|()| io::Error::other(format!("invalid {name} fixture header: {value}"))) }

fn media(value: &str) -> io::Result<Header> { header("Content-Type", value) }

fn request_header(request: &tiny_http::Request, name: &'static str) -> Option<String> {
    request.headers().iter().find(|header| header.field.equiv(name)).map(|header| header.value.as_str().to_owned())
}

fn attribute(key: &str, value: &str) -> KeyValue { KeyValue { key: key.to_owned(), value: Some(AnyValue { value: Some(Value::StringValue(value.to_owned())) }), ..KeyValue::default() } }

fn gauge(service: &str, points: impl IntoIterator<Item = (u64, i64)>) -> ExportMetricsServiceRequest {
    let data_points = points.into_iter().map(|(time_unix_nano, value)| NumberDataPoint { time_unix_nano, value: Some(number_data_point::Value::AsInt(value)), ..NumberDataPoint::default() }).collect();
    ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            resource: Some(Resource { attributes: vec![attribute("service.name", service)], ..Resource::default() }),
            scope_metrics: vec![ScopeMetrics {
                metrics: vec![Metric { name: "orders.pending".to_owned(), unit: "{order}".to_owned(), data: Some(metric::Data::Gauge(Gauge { data_points })), ..Metric::default() }],
                ..ScopeMetrics::default()
            }],
            ..ResourceMetrics::default()
        }],
    }
}

fn retention() -> Retention { Retention { age: Duration::from_secs(60), batches: NonZero::<u32>::MAX, bytes: NonZero::<u64>::MAX } }
