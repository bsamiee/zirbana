use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::io;

use jiff::{SignedDuration, Timestamp};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs, SeverityNumber};
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, Histogram, HistogramDataPoint, Metric, metric};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::span::{Event, SpanKind};
use opentelemetry_proto::tonic::trace::v1::status::StatusCode;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span, Status};
use tempfile::TempDir;
use tiny_http::{Response, Server};
use uuid::Uuid;
use zirbana_telemetry::export::{Destination, Destinations};
use zirbana_telemetry::signals::resource_metrics;
use zirbana_telemetry::storage::{ErrorGroup, Evidence, Query, RouteStatistics, StoreError};
use zirbana_telemetry::{Batch, OtlpExporter, Signal, TelemetryStore};

use crate::fixtures::{DEADLINE, attribute, gauge, header};

// --- [FIXTURES] ------------------------------------------------------------------------

const SECOND: u64 = 1_000_000_000;

fn traces(resource: Vec<KeyValue>, spans: Vec<Span>) -> Batch {
    let resource = Some(Resource { attributes: resource, ..Resource::default() });
    Batch::Traces(ExportTraceServiceRequest { resource_spans: vec![ResourceSpans { resource, scope_spans: vec![ScopeSpans { spans, ..ScopeSpans::default() }], ..ResourceSpans::default() }] })
}

fn logs(resource: Vec<KeyValue>, log_records: Vec<LogRecord>) -> Batch {
    let resource = Some(Resource { attributes: resource, ..Resource::default() });
    Batch::Logs(ExportLogsServiceRequest { resource_logs: vec![ResourceLogs { resource, scope_logs: vec![ScopeLogs { log_records, ..ScopeLogs::default() }], ..ResourceLogs::default() }] })
}

fn request(id: u64, millis: u64) -> Span {
    Span {
        trace_id: u128::from(id).to_be_bytes().into(),
        span_id: id.to_be_bytes().into(),
        kind: SpanKind::Server.into(),
        attributes: vec![attribute("http.request.method", "GET"), attribute("http.route", "/cart")],
        start_time_unix_nano: 20 * SECOND,
        end_time_unix_nano: 20 * SECOND + millis * 1_000_000,
        ..Span::default()
    }
}

fn failed(span: Span) -> Span { Span { status: Some(Status { code: StatusCode::Error.into(), message: String::new() }), ..span } }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn reading_leaves_an_absent_history_absent_and_observes_what_another_store_commits() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let path = directory.path().join("events.sqlite");
    let at = Timestamp::from_second(24)?;
    let query = Query { signal: Some(Signal::Metrics), since: Some(Timestamp::from_second(19)?), until: Some(at), ..Query::default() };
    let [writer, reader] = [(); 2].map(|()| TelemetryStore::new(&path));
    let empty_page = reader.batches(&query, at).await?;
    assert_matches!((empty_page.before, empty_page.records.as_slice()), (None, []));
    assert_matches!(fs_err::read_dir(directory.path())?.next(), None, "reading an absent history created files");

    let request = gauge("cart", [(20_000_000_000, 13)]);
    let retained = writer.record(&Batch::Metrics(request.clone()), at, None, &[]).await?;

    let committed_page = reader.batches(&query, at).await?;
    assert_matches!(committed_page.records.as_slice(), [record] if Some(record.sequence) == retained && record.received == at && matches!(&record.batch, Batch::Metrics(batch) if *batch == request));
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
    let history = TelemetryStore::new(&path);
    history.retain(Signal::Metrics, Duration::from_secs(60), Timestamp::from_second(30)?).await?;
    let identity = Some(Uuid::from_u128(31));
    let at = Timestamp::from_second;
    let original = history.record(&Batch::Metrics(first.clone()), at(30)?, identity, &[]).await?;
    let replay = history.record(&Batch::Metrics(first), at(31)?, identity, &[]).await?;
    assert_matches!((original, replay), (Some(_), None));

    let mail = history.record(&Batch::Metrics(unrelated), at(32)?, None, &[]).await?;
    let current = history.record(&Batch::Metrics(changed.clone()), at(33)?, identity, &[]).await?;
    assert!(current > mail && mail > original);
    let arrival = at(34)?;
    let shipped = history.record(&Batch::Metrics(newer.clone()), arrival, None, &[]).await?;
    history.retain(Signal::Metrics, Duration::from_secs(1), arrival).await?;
    let kept = history.batches(&Query { since: Some(Timestamp::UNIX_EPOCH), ..Query::default() }, arrival).await?;
    assert_eq!(kept.records.iter().map(|record| Some(record.sequence)).collect::<Vec<_>>(), [shipped, current]);
    history.retain(Signal::Metrics, Duration::from_secs(60), arrival).await?;
    drop(history);

    let reopened = TelemetryStore::new(&path);
    let time = at(20)?;
    let filter = Query { signal: Some(Signal::Metrics), since: Some(time), until: Some(time), limit: Some(NonZero::<u32>::MIN), ..Query::default() };
    let first_page = reopened.batches(&filter, arrival).await?;
    assert_eq!((first_page.since, first_page.until, first_page.before), (time, time, shipped));
    assert_matches!(first_page.records.as_slice(), [record] if record.received == arrival && matches!(&record.batch, Batch::Metrics(metrics) if *metrics == newer));
    let filter = Query { before: first_page.before, ..filter };
    let earlier = reopened.batches(&filter, arrival).await?;
    assert_matches!(reopened.latencies(&filter, arrival).await, Err(StoreError::Query(_)));
    let remaining = gauge("cart", [(20_000_000_000, 13)]);
    assert_eq!(earlier.before, None);
    assert_matches!(earlier.records.as_slice(), [record] if Some(record.sequence) == current && matches!(&record.batch, Batch::Metrics(metrics) if *metrics == remaining));

    let selected = Query { before: None, service: Some("cart".to_owned()), ..filter.clone() };
    let cart_page = reopened.batches(&selected, arrival).await?;
    assert_matches!(cart_page.records.as_slice(), [record] if Some(record.sequence) == current);

    let later = at(95)?;
    let refreshed = reopened.record(&Batch::Metrics(changed), later, None, &[]).await?;
    assert!(refreshed > shipped);
    let refreshed_page = reopened.batches(&selected, later).await?;
    assert_matches!(refreshed_page.records.as_slice(), [record] if Some(record.sequence) == refreshed && record.received == later);
    Ok(())
}

#[tokio::test]
async fn an_owed_batch_outlives_its_age_while_its_destination_is_still_named() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let history = TelemetryStore::new(&directory.path().join("events.sqlite"));
    let at = Timestamp::from_second;
    history.retain(Signal::Metrics, Duration::from_secs(60), at(0)?).await?;
    let owed = history.record(&Batch::Metrics(gauge("cart", [(20 * SECOND, 1)])), at(20)?, None, &["shop/production"]).await?;
    history.record(&Batch::Metrics(gauge("cart", [(21 * SECOND, 1)])), at(21)?, None, &["shop/removed"]).await?;
    history.record(&Batch::Metrics(gauge("cart", [(22 * SECOND, 1)])), at(22)?, None, &[]).await?;
    let named = history.record(&Batch::Metrics(gauge("cart", [(200 * SECOND, 1)])), at(200)?, None, &["shop/production"]).await?;
    history.record(&Batch::Metrics(gauge("cart", [(201 * SECOND, 1)])), at(201)?, None, &[]).await?;

    let page = history.batches(&Query { since: Some(at(0)?), until: Some(at(200)?), ..Query::default() }, at(201)?).await?;
    let held = page.records.iter().map(|batch| Some(batch.sequence)).collect::<Vec<_>>();
    assert_eq!(held, [named, owed]);
    Ok(())
}

#[tokio::test]
async fn history_correlates_a_spanning_trace_with_only_its_logs_in_the_measurement_window() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let history = TelemetryStore::new(&directory.path().join("events.sqlite"));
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
    let recorded_logs = history.record(&Batch::Logs(log_batch), at(23)?, None, &[]).await?;
    let selected_logs = logs(vec![selected]);
    let span = Span { trace_id: trace_id.into(), span_id: [0x26; 8].into(), name: "checkout".to_owned(), start_time_unix_nano: 19_000_000_000, end_time_unix_nano: 23_000_000_000, ..Span::default() };
    let spans = |spans| ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans { resource: resource.clone(), scope_spans: vec![ScopeSpans { spans, ..ScopeSpans::default() }], ..ResourceSpans::default() }],
    };
    let span_batch = spans(vec![span.clone(), Span { trace_id: vec![0x32; 16], span_id: vec![0x24; 8], ..span.clone() }]);
    let recorded_trace = history.record(&Batch::Traces(span_batch), at(24)?, None, &[]).await?;
    let selected_trace = spans(vec![span]);

    let query = Query { since: Some(at(20)?), until: Some(at(22)?), service: Some("cart".to_owned()), trace: Some(hex::encode(trace_id)), ..Query::default() };
    let as_of_logs = history.batches(&query, at(23)?).await?;
    assert_matches!(as_of_logs.records.as_slice(), [record] if Some(record.sequence) == recorded_logs && matches!(&record.batch, Batch::Logs(matched_logs) if *matched_logs == selected_logs));
    let later = history.batches(&query, at(24)?).await?;
    assert_matches!(later.records.as_slice(), [trace_record, log_record]
        if (Some(trace_record.sequence), Some(log_record.sequence)) == (recorded_trace, recorded_logs)
        && matches!((&trace_record.batch, &log_record.batch), (Batch::Traces(matched_trace), Batch::Logs(matched_logs)) if (matched_trace, matched_logs) == (&selected_trace, &selected_logs)));
    Ok(())
}

#[tokio::test]
async fn latencies_count_each_request_once_and_compare_deployments_within_a_hundredth() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let store = TelemetryStore::new(&directory.path().join("events.sqlite"));
    let now = Timestamp::from_second(30)?;
    let resource = |deployment: &str| vec![attribute("service.name", "cart"), attribute("deployment.id", deployment)];
    let spans = (1..=100).map(|millis| if millis > 90 { failed(request(millis, millis)) } else { request(millis, millis) }).collect::<Vec<_>>();
    store.record(&traces(resource("before"), spans.clone()), now, None, &[]).await?;
    store.record(&traces(resource("before"), spans), now, None, &[]).await?;
    store.record(&traces(resource("after"), (1..=100).map(|millis| request(1_000 + millis, 2 * millis)).collect()), now, None, &[]).await?;

    let latencies = async |deployment: &str| store.latencies(&Query { deployment: Some(deployment.to_owned()), since: Some(Timestamp::UNIX_EPOCH), ..Query::default() }, now).await;
    let before = latencies("before").await?;
    let [RouteStatistics { route, method, latency: Some(latency), .. }] = before.records.as_slice() else {
        return Err(io::Error::other(format!("expected one route, found {:?}", before.records)).into());
    };
    assert_eq!((route.as_deref(), method.as_deref(), latency.requests, latency.failed), (Some("/cart"), Some("GET"), 100, 10));
    for (measured, millis) in [(latency.p50_ns, 50), (latency.p95_ns, 95), (latency.p99_ns, 99)] {
        let exact = millis * 1_000_000;
        assert!((exact..=exact + exact / 100).contains(&measured), "{measured} for {exact}");
    }
    let after = Query { deployment: Some("after".to_owned()), baseline: Some("before".to_owned()), since: Some(Timestamp::UNIX_EPOCH), ..Query::default() };
    let comparison = store.latencies(&after, now).await?;
    let [RouteStatistics { latency: Some(current), baseline: Some(baseline), change: Some(change), .. }] = comparison.records.as_slice() else {
        return Err(io::Error::other("expected one compared route").into());
    };
    assert_eq!((*baseline, current.requests, current.failed), (*latency, 100, 0));
    assert!((94_000_000..=97_000_000).contains(&change.p95_ns), "{current:?}");
    assert!((change.error_rate + 0.1).abs() < 1.0e-9, "{change:?}");
    Ok(())
}

#[tokio::test]
async fn errors_group_exceptions_and_return_the_newest_failures_with_their_record() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let store = TelemetryStore::new(&directory.path().join("events.sqlite"));
    let now = Timestamp::from_second(40)?;
    let exception = |message: &str| vec![attribute("exception.type", "Declined"), attribute("exception.message", message), attribute("code.function.name", "charge")];
    let declined = Span { events: vec![Event { time_unix_nano: 21 * SECOND, name: "exception".to_owned(), attributes: exception("card expired"), ..Event::default() }], ..failed(request(1, 5)) };
    let resource = |deployment: &str| vec![attribute("service.name", "cart"), attribute("deployment.id", deployment)];
    let timeout = failed(request(2, 10));
    store.record(&traces(resource("first"), vec![request(3, 1), declined.clone(), timeout.clone()]), now, None, &[]).await?;
    let record = |second: u64, severity: SeverityNumber, attributes| LogRecord { time_unix_nano: second * SECOND, severity_number: severity.into(), attributes, ..LogRecord::default() };
    let refused = record(25, SeverityNumber::Error, vec![]);
    let written = vec![record(24, SeverityNumber::Info, vec![]), record(30, SeverityNumber::Error, exception("no funds")), refused.clone()];
    store.record(&logs(resource("second"), written), now, None, &[]).await?;

    let query = Query { since: Some(Timestamp::UNIX_EPOCH), ..Query::default() };
    let page = store.errors(&query, now).await?;
    let [
        group @ ErrorGroup { evidence: Evidence::Exception, .. },
        ErrorGroup { evidence: Evidence::ErrorLog { log }, .. },
        ErrorGroup { evidence: Evidence::FailedSpan { span }, resource: described, .. },
    ] = page.records.as_slice()
    else {
        return Err(io::Error::other(format!("unexpected failures {:?}", page.records)).into());
    };
    assert_eq!((group.exception.kind.as_deref(), group.exception.function.as_deref(), group.span_events, group.log_records), (Some("Declined"), Some("charge"), 1, 1));
    assert_eq!((group.first, group.last), (Timestamp::from_second(21)?, Timestamp::from_second(30)?));
    assert_eq!((group.exception.message.as_deref(), group.first_deployment.as_deref()), (Some("no funds"), Some("first")));
    assert_eq!((&**log, &**span, described.get("deployment.id")), (&refused, &timeout, Some(&"first".into())));

    let newest = store.errors(&Query { limit: Some(NonZero::<u32>::MIN), ..query.clone() }, now).await?;
    assert_matches!((newest.records.as_slice(), newest.omitted.map(NonZero::get)), ([ErrorGroup { evidence: Evidence::Exception, .. }], Some(2)));
    let traced = store.errors(&Query { trace: Some(hex::encode(&declined.trace_id)), ..query }, now).await?;
    assert_matches!(traced.records.as_slice(), [ErrorGroup { evidence: Evidence::Exception, log_records: 0, .. }]);
    Ok(())
}

#[tokio::test]
async fn a_histogram_reads_as_series_whose_rate_survives_a_reset() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let store = TelemetryStore::new(&directory.path().join("events.sqlite"));
    let at = Timestamp::from_second;
    let histogram = |second: u64, route: &str, count, sum| {
        let point = HistogramDataPoint { time_unix_nano: second * SECOND, count, sum: Some(sum), attributes: vec![attribute("http.route", route)], ..HistogramDataPoint::default() };
        let data = Histogram { data_points: vec![point], aggregation_temporality: AggregationTemporality::Cumulative.into() };
        let metric = Metric { name: "wait".to_owned(), unit: "s".to_owned(), data: Some(metric::Data::Histogram(data)), ..Metric::default() };
        Batch::Metrics(ExportMetricsServiceRequest { resource_metrics: vec![resource_metrics([], vec![metric])] })
    };
    for (second, count, sum) in [(10, 4, 2.0), (20, 24, 5.0), (30, 10, 1.0)] {
        store.record(&histogram(second, "/cart", count, sum), at(30)?, None, &[]).await?;
    }
    store.record(&histogram(30, "/mail", 7, 1.0), at(30)?, None, &[]).await?;
    store.record(&Batch::Metrics(gauge("cart", [(30 * SECOND, 1)])), at(30)?, None, &[]).await?;

    let query = |metric: &str| Query { metric: Some(metric.to_owned()), since: Some(Timestamp::UNIX_EPOCH), ..Query::default() };
    let read = async |asked: Query| {
        let page = store.series(&asked, at(30)?).await?;
        let series =
            page.records.into_iter().map(|series| (series.to_string(), series.unit, series.samples.into_iter().map(|sample| (sample.at.as_second(), sample.value, sample.rate)).collect::<Vec<_>>()));
        Ok::<_, Box<dyn Error>>(series.collect::<Vec<_>>())
    };
    let cart = "wait_count http.route=\"/cart\"".to_owned();
    let mail = "wait_count http.route=\"/mail\"".to_owned();
    assert_eq!(read(query("wait_count")).await?, [(cart.clone(), String::new(), vec![(30, Some(10.0), Some(1.5))]), (mail.clone(), String::new(), vec![(30, Some(7.0), None)])]);
    let stepped = read(Query { step: Some(SignedDuration::from_secs(10)), limit: Some(NonZero::<u32>::MIN), ..query("wait_count") }).await?;
    assert_eq!(stepped, [(cart, String::new(), vec![(10, Some(4.0), None), (20, Some(24.0), Some(2.0)), (30, Some(10.0), Some(1.0))])]);
    let family = read(query("wait")).await?;
    assert_eq!(
        family.iter().map(|(name, unit, _)| (name.split(' ').next(), unit.as_str())).collect::<Vec<_>>(),
        [(Some("wait_count"), ""), (Some("wait_count"), ""), (Some("wait_sum"), "s"), (Some("wait_sum"), "s")]
    );
    assert_eq!(store.batches(&query("wait_sum"), at(30)?).await?.records.len(), 4, "a derived name finds the batches of its histogram");
    for refused in [Query { contains: Some("card".to_owned()), ..query("wait") }, Query { before: Some(1), ..query("wait") }] {
        assert_matches!(store.series(&refused, at(30)?).await, Err(StoreError::Query(_)));
    }
    Ok(())
}

#[tokio::test]
async fn an_unreachable_signal_waits_while_the_others_are_delivered() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let store = TelemetryStore::new(&directory.path().join("events.sqlite"));
    let at = Timestamp::from_second(30)?;
    let metrics = |value| Batch::Metrics(gauge("cart", [(20 * SECOND, value)]));
    for batch in [metrics(1), metrics(2), logs(vec![], vec![LogRecord { time_unix_nano: 21 * SECOND, ..LogRecord::default() }])] {
        store.record(&batch, at, None, &["collector"]).await?;
    }
    let server = Server::http((Ipv4Addr::LOCALHOST, 0)).map_err(io::Error::other)?;
    let destination = Destination { endpoint: format!("http://{}", server.server_addr()).parse()?, protocol: None };
    let exporter = OtlpExporter::new(&Destinations { timeout: DEADLINE, ..destination.into() }, [])?;
    let later = header("Retry-After", "60")?;
    let peer = tokio::task::spawn_blocking(move || {
        [503, 400, 200, 200].map(|status| {
            let request = server.recv_timeout(DEADLINE)?.ok_or_else(|| io::Error::other("missing OTLP export"))?;
            let path = request.url().to_owned();
            request.respond(Response::empty(status).with_header(later.clone()))?;
            Ok::<_, io::Error>(path)
        })
    });
    let first = store.deliver(&exporter, "collector").await?;
    let second = store.deliver(&exporter, "collector").await?;
    let paths = peer.await?.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_eq!(paths, ["/v1/metrics", "/v1/logs", "/v1/metrics", "/v1/metrics"]);
    assert_eq!((first.accepted, first.pending, first.failures.len()), (0, 2, 1));
    assert_matches!(first.refused.as_slice(), [refused] if (refused.signal, refused.records) == (Signal::Logs, 1));
    assert_eq!((second.accepted, second.pending, second.is_complete()), (2, 0, true));
    Ok(())
}
