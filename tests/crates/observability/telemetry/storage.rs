use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::io;

use jiff::Timestamp;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs, SeverityNumber};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::span::{Event, SpanKind};
use opentelemetry_proto::tonic::trace::v1::status::StatusCode;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span, Status};
use prost::Message;
use tempfile::TempDir;
use uuid::Uuid;
use zirbana_telemetry::storage::{ErrorEvent, Query, Retention, RouteComparison, RouteStatistics, StoreError};
use zirbana_telemetry::{Batch, Signal, TelemetryStore};

use crate::fixtures::{RETENTION, attribute, gauge};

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
async fn read_only_history_observes_commits_and_leaves_an_absent_database_absent() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let path = directory.path().join("events.sqlite");
    let at = Timestamp::from_second(24)?;
    let query = Query { since: Some(Timestamp::from_second(19)?), until: Some(at), ..Query::default() };
    let absent = TelemetryStore::open_read_only(&path).await?;
    let empty_page = absent.batches(&query, Some(Signal::Metrics), at).await?;
    assert_matches!((empty_page.before, empty_page.records.as_slice()), (None, []));
    assert_matches!(fs_err::read_dir(directory.path())?.next(), None, "reading an absent history created files");

    let writer = TelemetryStore::open(&path).await?;
    let reader = TelemetryStore::open_read_only(&path).await?;
    let request = gauge("cart", [(20_000_000_000, 13)]);
    let retained = writer.record(&Batch::Metrics(request.clone()), at, None, &[]).await?;

    let changed = gauge("cart", [(20_000_000_000, 21)]);
    assert_matches!(reader.record(&Batch::Metrics(changed), at, None, &[]).await, Err(StoreError::ReadOnly));

    let committed_page = reader.batches(&query, Some(Signal::Metrics), at).await?;
    assert_matches!(committed_page.records.as_slice(), [record] if Some(record.sequence) == retained.sequence && record.received == at && matches!(&record.batch, Batch::Metrics(batch) if *batch == request));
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
    let keep = Retention { bytes: u64::try_from(changed.encoded_len() + newer.encoded_len())?.try_into()?, ..RETENTION };
    let history = TelemetryStore::open(&path).await?;
    history.retain(Signal::Metrics, keep, Timestamp::from_second(30)?).await?;
    let identity = Some(Uuid::from_u128(31));
    let at = Timestamp::from_second;
    let original = history.record(&Batch::Metrics(first.clone()), at(30)?, identity, &[]).await?;
    let replay = history.record(&Batch::Metrics(first), at(31)?, identity, &[]).await?;
    assert_matches!((original.sequence, original.evicted, replay.sequence, replay.evicted), (Some(_), 0, None, 0));

    let mail = history.record(&Batch::Metrics(unrelated), at(32)?, None, &[]).await?;
    let current = history.record(&Batch::Metrics(changed.clone()), at(33)?, identity, &[]).await?;
    assert_eq!((mail.evicted, current.evicted), (0, 0));
    assert!(current.sequence > mail.sequence && mail.sequence > original.sequence);
    let arrival = at(34)?;
    let shipped = history.record(&Batch::Metrics(newer.clone()), arrival, None, &[]).await?;
    assert_eq!(shipped.evicted, 1);
    drop(history);

    let reopened = TelemetryStore::open(&path).await?;
    let time = at(20)?;
    let filter = Query { since: Some(time), until: Some(time), limit: Some(NonZero::<u32>::MIN), ..Query::default() };
    let first_page = reopened.batches(&filter, Some(Signal::Metrics), arrival).await?;
    assert_eq!((first_page.since, first_page.until, first_page.before), (time, time, shipped.sequence));
    assert_matches!(first_page.records.as_slice(), [record] if record.received == arrival && matches!(&record.batch, Batch::Metrics(metrics) if *metrics == newer));
    let filter = Query { before: first_page.before, ..filter };
    let earlier = reopened.batches(&filter, Some(Signal::Metrics), arrival).await?;
    assert_matches!(reopened.latencies(&filter, arrival).await, Err(StoreError::Query(_)));
    let remaining = gauge("cart", [(20_000_000_000, 13)]);
    assert_eq!(earlier.before, None);
    assert_matches!(earlier.records.as_slice(), [record] if Some(record.sequence) == current.sequence && matches!(&record.batch, Batch::Metrics(metrics) if *metrics == remaining));

    let selected = Query { before: None, service: Some("cart".to_owned()), ..filter.clone() };
    let cart_page = reopened.batches(&selected, Some(Signal::Metrics), arrival).await?;
    assert_matches!(cart_page.records.as_slice(), [record] if Some(record.sequence) == current.sequence);

    let later = at(95)?;
    let oversized = gauge("cart", [(20_000_000_000, 55); 16]);
    let bytes = oversized.encoded_len();
    assert_matches!(reopened.record(&Batch::Metrics(oversized), later, identity, &[]).await, Err(StoreError::TooLarge { bytes: found, limit }) if found == bytes && limit == keep.bytes.get());
    let survivors = reopened.batches(&Query { limit: None, before: None, ..filter }, Some(Signal::Metrics), arrival).await?;
    assert_matches!(survivors.records.as_slice(), [ship, cart] if [Some(ship.sequence), Some(cart.sequence)] == [shipped.sequence, current.sequence]);
    let refreshed = reopened.record(&Batch::Metrics(changed), later, None, &[]).await?;
    assert_eq!(refreshed.evicted, 2);
    assert!(refreshed.sequence > shipped.sequence);
    let refreshed_page = reopened.batches(&selected, Some(Signal::Metrics), later).await?;
    assert_matches!(refreshed_page.records.as_slice(), [record] if Some(record.sequence) == refreshed.sequence && record.received == later);
    Ok(())
}

#[tokio::test]
async fn history_correlates_a_spanning_trace_with_only_its_logs_in_the_measurement_window() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let history = TelemetryStore::open(&directory.path().join("events.sqlite")).await?;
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
    let as_of_logs = history.batches(&query, None, at(23)?).await?;
    assert_matches!(as_of_logs.records.as_slice(), [record] if Some(record.sequence) == recorded_logs.sequence && matches!(&record.batch, Batch::Logs(matched_logs) if *matched_logs == selected_logs));
    let later = history.batches(&query, None, at(24)?).await?;
    assert_matches!(later.records.as_slice(), [trace_record, log_record]
        if (Some(trace_record.sequence), Some(log_record.sequence)) == (recorded_trace.sequence, recorded_logs.sequence)
        && matches!((&trace_record.batch, &log_record.batch), (Batch::Traces(matched_trace), Batch::Logs(matched_logs)) if (matched_trace, matched_logs) == (&selected_trace, &selected_logs)));
    Ok(())
}

#[tokio::test]
async fn latencies_count_each_request_once_and_compare_deployments_within_a_hundredth() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let store = TelemetryStore::open(&directory.path().join("events.sqlite")).await?;
    let now = Timestamp::from_second(30)?;
    let resource = |deployment: &str| vec![attribute("service.name", "cart"), attribute("deployment.id", deployment)];
    let spans = (1..=100).map(|millis| if millis > 90 { failed(request(millis, millis)) } else { request(millis, millis) }).collect::<Vec<_>>();
    store.record(&traces(resource("before"), spans.clone()), now, None, &[]).await?;
    store.record(&traces(resource("before"), spans), now, None, &[]).await?;
    store.record(&traces(resource("after"), (1..=100).map(|millis| request(1_000 + millis, 2 * millis)).collect()), now, None, &[]).await?;

    let latencies = async |deployment: &str| store.latencies(&Query { deployment: Some(deployment.to_owned()), since: Some(Timestamp::UNIX_EPOCH), ..Query::default() }, now).await;
    let before = latencies("before").await?;
    let [RouteStatistics { route, latency, .. }] = before.records.as_slice() else { return Err(io::Error::other(format!("expected one route, found {:?}", before.records)).into()) };
    assert_eq!((route.endpoint.as_deref(), route.method.as_deref(), latency.requests, latency.failed), (Some("/cart"), Some("GET"), 100, 10));
    for (measured, millis) in [(latency.p50_ns, 50), (latency.p95_ns, 95), (latency.p99_ns, 99)] {
        let exact = millis * 1_000_000;
        assert!((exact..=exact + exact / 100).contains(&measured), "{measured} for {exact}");
    }
    let after = Query { deployment: Some("after".to_owned()), since: Some(Timestamp::UNIX_EPOCH), ..Query::default() };
    let comparison = store.compare(&after, "before", now).await?;
    let [RouteComparison { current: Some(current), baseline: Some(baseline), .. }] = comparison.records.as_slice() else { return Err(io::Error::other("expected one compared route").into()) };
    assert_eq!((*baseline, current.requests, current.failed), (*latency, 100, 0));
    assert!((94_000_000..=97_000_000).contains(&(current.p95_ns - baseline.p95_ns)), "{current:?}");
    Ok(())
}

#[tokio::test]
async fn errors_group_exceptions_and_return_the_newest_failures_with_their_record() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let store = TelemetryStore::open(&directory.path().join("events.sqlite")).await?;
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
    let [ErrorEvent::Exception(group), ErrorEvent::ErrorLog { log, .. }, ErrorEvent::FailedSpan { span, resource: described, .. }] = page.records.as_slice() else {
        return Err(io::Error::other(format!("unexpected failures {:?}", page.records)).into());
    };
    assert_eq!((group.origin.kind.as_deref(), group.origin.function.as_deref(), group.span_events, group.log_records), (Some("Declined"), Some("charge"), 1, 1));
    assert_eq!((group.first, group.last), (Timestamp::from_second(21)?, Timestamp::from_second(30)?));
    assert_eq!((group.message.as_deref(), group.first_deployment.as_deref()), (Some("no funds"), Some("first")));
    assert_eq!((&**log, &**span, described.as_slice()), (&refused, &timeout, resource("first").as_slice()));

    let newest = store.errors(&Query { limit: Some(NonZero::<u32>::MIN), ..query.clone() }, now).await?;
    assert_matches!((newest.records.as_slice(), newest.omitted.map(NonZero::get)), ([ErrorEvent::Exception(_)], Some(2)));
    let traced = store.errors(&Query { trace: Some(hex::encode(&declined.trace_id)), ..query }, now).await?;
    assert_matches!(traced.records.as_slice(), [ErrorEvent::Exception(raised)] if raised.log_records == 0);
    Ok(())
}
