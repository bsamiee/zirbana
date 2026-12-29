use core::{num::NonZero, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::StreamExt;
use itertools::{Either, Itertools};
use jiff::{SignedDuration, Timestamp};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, DataPointFlags, Histogram, HistogramDataPoint, Metric, NumberDataPoint, Summary, SummaryDataPoint, metric, summary_data_point};
use opentelemetry_proto::{tonic::trace::v1::Span, tonic::trace::v1::span::Event};
use proptest::arbitrary::any;
use proptest::collection::{btree_map, vec};
use proptest::{option, prop_assert, prop_assert_eq, property_test, sample::select, strategy::Strategy};
use rstest::rstest;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_faults::ran;
use zirbana_telemetry::metrics::{Instrument, Series, number};
use zirbana_telemetry::signals::{OutputStream, Severity, output_record, text};
use zirbana_telemetry::storage::{BatchFilter, ErrorFilter, ErrorGroup, JournalEntry, Latency, LatencyChange, Omitted, Query, RouteFilter, SeriesFilter, ServiceFilter, StoreError, TraceFilter};
use zirbana_telemetry::{Batch, ServiceIdentity, Signal, TelemetryStore};

use crate::fixtures::{Failure, INSTRUMENTS, SECOND, at, attributes, empty_store, everything, line, logs, metrics, request, temporary_store, traces};

// --- [FIXTURES] ------------------------------------------------------------------------

const END: u64 = 60;
const ROUTES: [&str; 2] = ["/cart", "/mail"];
const RELEASES: [&str; 2] = ["before", "after"];
const SERVICES: [&str; 2] = ["shop", "mail"];
const KINDS: [&str; 2] = ["Declined", "Timeout"];

fn revision(deployment: &str) -> ServiceIdentity { ServiceIdentity { deployment: Some(deployment.to_owned()), ..ServiceIdentity::default() } }

#[expect(clippy::cast_precision_loss, reason = "A count of at most 120 requests is exact in a double")]
const fn share(side: Latency) -> f64 { side.failed as f64 / side.requests as f64 }

const fn rounded(rate: f64) -> f64 { (rate * 1.0e9).round() }

fn latency(requests: &[(u64, bool)]) -> Option<Latency> {
    let sorted = requests.iter().map(|(millis, _)| *millis).sorted_unstable().collect::<Vec<_>>();
    let percentile = |percent: usize| sorted.get((sorted.len() * percent).div_ceil(100).checked_sub(1)?).map(|millis| millis * 1_000_000);
    let failed = requests.iter().filter(|(_, is_failed)| *is_failed).count() as u64;
    Some(Latency { requests: sorted.len() as u64, failed, p50_ns: percentile(50)?, p95_ns: percentile(95)?, p99_ns: percentile(99)? })
}

fn ingress(release: &str, start: u64, samples: &[(u64, &str, u64)]) -> Batch {
    let data_points = samples
        .iter()
        .map(|&(second, code, count)| HistogramDataPoint {
            attributes: attributes(&[("code", code), ("method", "GET")]),
            start_time_unix_nano: start * SECOND,
            time_unix_nano: second * SECOND,
            count,
            bucket_counts: vec![count, 0],
            explicit_bounds: vec![1.0],
            ..HistogramDataPoint::default()
        })
        .collect();
    let data = Some(metric::Data::Histogram(Histogram { aggregation_temporality: AggregationTemporality::Cumulative.into(), data_points }));
    let duration = Metric { name: "route.request.duration".to_owned(), unit: "s".to_owned(), data, ..Metric::default() };
    metrics(&[("http.route", "/cart"), ("server.address", "shop"), ("deployment.id", release)], vec![duration])
}

#[derive(Debug, Clone)]
struct LogFixture {
    second: u64,
    severity: Severity,
    text: &'static str,
    trace: Option<u8>,
}

fn lines() -> impl Strategy<Value = Vec<(&'static str, Vec<LogFixture>)>> {
    let severity = select(vec![Severity::Info, Severity::Warn, Severity::Error]);
    let text = select(vec!["card declined", "card expired", "the card declined twice", "declined"]);
    let line = (1..END, severity, text, option::of(1..3_u8)).prop_map(|(second, severity, text, trace)| LogFixture { second, severity, text, trace });
    vec((select(SERVICES.to_vec()), vec(line, 1..5)), 1..8)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SERIES]

#[property_test]
fn a_series_reads_as_its_samples_do_by_hand(
    #[strategy = btree_map((0..4_usize, 1..60_u32), (option::weighted(0.8, 0..9_u32), option::of(0..60_u32)), 1..16)] samples: BTreeMap<(usize, u32), (Option<u32>, Option<u32>)>,
    #[strategy = select(INSTRUMENTS.to_vec())] instrument: Instrument,
    #[strategy = (0..60_u32, 0..60_u32)] period: (u32, u32),
    #[strategy = option::of(1..30_u32)] step: Option<u32>,
    #[strategy = (3..9_usize, 1..5_usize)] sizes: (usize, usize),
) {
    let ((since, until), (size, limit)) = ((period.0.min(period.1), period.0.max(period.1)), sizes);
    let page = ran(async {
        let store = empty_store().await?;
        for held in samples.iter().collect::<Vec<_>>().chunks(size) {
            let points = held.iter().map(|((series, second), (value, start))| {
                let (whole, point) = Series { time: at((*second).into()), start: start.map(|start| at(start.into())), name: "jobs", unit: "", instrument }
                    .point(number(value.unwrap_or_default().into()), [opentelemetry::KeyValue::new("queue", series.to_string())]);
                (whole, if value.is_none() { NumberDataPoint { value: None, flags: DataPointFlags::NoRecordedValueMask as u32, ..point } } else { point })
            });
            let sent = metrics(&[], zirbana_telemetry::metrics::metrics(points));
            for _ in 0..2 {
                store.record(&sent, at(END), None, &[]).await?;
            }
        }
        let (step, limit) = (step.map(|step| SignedDuration::from_secs(step.into())), NonZero::new(u32::try_from(limit)?));
        Ok(store.read(&Query { since: Some(at(since.into())), until: Some(at(until.into())), limit, ..Query::from(SeriesFilter { metric: None, step }) }, at(END)).await?)
    })?;

    let grown = |(began, (before, _)): (u32, (Option<u32>, Option<u32>)), (second, (value, start)): (u32, (Option<u32>, Option<u32>))| match instrument {
        Instrument::Delta => value,
        Instrument::Counter if start.is_some_and(|start| began < start && start <= second) => value.and(before).and(value),
        Instrument::Counter => value.zip(before).map(|(value, before)| value.checked_sub(before).unwrap_or(value)),
        Instrument::Gauge | Instrument::UpDownCounter | Instrument::UpDownDelta => None,
    };
    let slot = |second: u32| step.map_or(0, |step| (second - since) / step);
    let expected = (0..4_usize).map(|series| {
        let held = samples.range((series, since)..=(series, until)).map(|((_, second), sample)| (*second, *sample)).collect::<Vec<_>>();
        let changes = held.iter().tuple_windows().filter_map(|(then, now)| Some((slot(now.0), grown(*then, *now)?, now.0 - then.0))).collect::<Vec<_>>();
        let last = held.iter().map(|&(second, (value, _))| (slot(second), (second, value))).collect::<BTreeMap<_, _>>();
        let read = last.into_iter().map(|(index, (second, value))| {
            let (growth, elapsed) = changes.iter().filter(|change| change.0 == index).fold((0, 0), |(growth, elapsed), change| (growth + change.1, elapsed + change.2));
            (at(second.into()), value.map(f64::from), (elapsed > 0).then(|| f64::from(growth) / f64::from(elapsed)))
        });
        (format!("jobs queue=\"{series}\""), read.collect::<Vec<_>>())
    });
    let expected = expected.filter(|(_, read)| !read.is_empty()).collect::<Vec<_>>();
    let read = page.records.iter().map(|series| (series.to_string().lines().take(1).collect::<String>(), series.samples.iter().map(|held| (held.at, held.value, held.rate)).collect::<Vec<_>>()));
    prop_assert_eq!(read.collect::<Vec<_>>(), expected.iter().take(limit).cloned().collect::<Vec<_>>());
    prop_assert_eq!(page.omitted, NonZero::new(expected.len().saturating_sub(limit) as u64).map(Omitted::Records));
}

#[tokio::test]
async fn a_distribution_reads_as_its_population_and_quantiles() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let quantile_values = vec![summary_data_point::ValueAtQuantile { quantile: 0.5, value: 7.0 }];
    let point = SummaryDataPoint { time_unix_nano: SECOND, count: 3, sum: 21.0, quantile_values, ..SummaryDataPoint::default() };
    let data = Some(metric::Data::Summary(Summary { data_points: vec![point] }));
    store.record(&metrics(&[], vec![Metric { name: "size".to_owned(), unit: "s".to_owned(), data, ..Metric::default() }]), at(2), None, &[]).await?;
    let read = async |name: &str| {
        let page = store.read(&everything(SeriesFilter { metric: Some(name.to_owned()), ..SeriesFilter::default() }), at(2)).await?;
        Ok::<_, StoreError>(page.records.iter().map(ToString::to_string).collect::<Vec<_>>())
    };
    let row = |name: &str, value: &str| format!("{name}\n    {} (age {:#}) · {value}", at(1), SignedDuration::from_secs(1));
    assert_eq!(read("size_sum").await?, [row("size_sum", "21 s")]);
    assert_eq!(read("size").await?, [row("size quantile=0.5", "7 s"), row("size_count", "3"), row("size_sum", "21 s")]);
    Ok(())
}

// --- [REQUESTS]

#[tokio::test]
async fn ingress_uses_the_latest_measurement_when_the_proxy_start_is_corrected() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    for (release, start, second, count) in [("after", 1, 3, 5), ("after", 1, 4, 12), ("before", 1, 4, 8), ("after", 2, 4, 8)] {
        store.record(&ingress(release, start, &[(second, "503", count)]), at(5), None, &[]).await?;
    }
    let query = Query { origin: revision("after"), ..everything(RouteFilter { baseline: Some("before".to_owned()) }) };
    let page = store.read(&query, at(5)).await?;
    let [route] = page.records.as_slice() else { return Err(format!("{page:?}").into()) };
    let before = route.baseline.ok_or("missing baseline")?;
    assert_eq!((before.requests, before.failed, route.latency), (8, 8, Some(before)));
    let first = store.read(&Query { limit: Some(NonZero::<u32>::MIN), ..everything(RouteFilter::default()) }, at(5)).await?;
    let [selected] = first.records.as_slice() else { return Err(format!("{first:?}").into()) };
    assert_eq!((&selected.service.deployment, selected.latency, first.omitted), (&query.origin.deployment, Some(before), NonZero::new(1).map(Omitted::Records)));
    Ok(())
}

#[tokio::test]
async fn ingress_orders_overlapping_samples_by_time_after_resolving_corrections() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let record = async |received, samples: &[(u64, &str, u64)]| store.record(&ingress("live", 1, samples), at(received), None, &[]).await;
    record(6, &[(5, "200", 12), (2, "200", 10), (3, "200", 14)]).await?;
    record(8, &[(4, "200", 2), (4, "503", 1)]).await?;
    record(7, &[(4, "200", 30)]).await?;
    let query = Query { since: Some(at(2)), ..Query::from(RouteFilter::default()) };
    let page = store.read(&query, at(8)).await?;
    let [route] = page.records.as_slice() else { return Err(format!("{page:?}").into()) };
    assert_eq!(route.latency.map(|latency| (latency.requests, latency.failed)), Some((17, 1)));
    Ok(())
}

#[tokio::test]
async fn ingress_compares_measured_increases_per_release_and_status_code() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    for (release, ok, failed) in [("before", 6, 2), ("after", 4, 0)] {
        let samples = [(3, "200", 30 + ok - 1), (2, "200", 30), (4, "200", 1), (3, "503", 4 + failed), (2, "503", 4)];
        store.record(&ingress(release, 1, &samples), at(4), None, &[]).await?;
    }
    let filter = RouteFilter { baseline: Some("before".to_owned()) };
    let query = Query { origin: revision("after"), route: Some("shop/cart".to_owned()), since: Some(at(2)), ..Query::from(filter) };
    let page = store.read(&query, at(4)).await?;
    let [route] = page.records.as_slice() else { return Err(format!("{page:?}").into()) };
    assert_eq!(route.latency.map(|held| (held.requests, held.failed)), Some((4, 0)));
    assert_eq!(route.baseline.map(|held| (held.requests, held.failed)), Some((8, 2)));
    assert_eq!(route.change.map(|change| change.error_rate), Some(-0.25));
    let same = Query { filter: RouteFilter { baseline: query.origin.deployment.clone() }, ..query };
    let repeated = store.read(&same, at(4)).await?;
    let [comparison] = repeated.records.as_slice() else { return Err(format!("{repeated:?}").into()) };
    assert_eq!((comparison.latency, comparison.baseline), (route.latency, route.latency));
    Ok(())
}

#[property_test]
fn latencies_are_the_percentiles_of_the_requests_last_reported(
    #[strategy = vec((select(RELEASES.to_vec()), vec((0..120_u64, 1..200_u64, any::<bool>(), select(ROUTES.to_vec())), 1..40)), 1..7)] sent: Vec<(&'static str, Vec<(u64, u64, bool, &'static str)>)>,
) {
    let [before, after] = RELEASES;
    let (each, compared) = ran(async {
        let store = empty_store().await?;
        for (release, spans) in &sent {
            let requests = spans.iter().map(|&(id, millis, is_failed, route)| request(id, route, millis, is_failed)).collect();
            store.record(&traces(&[("deployment.id", release)], requests), at(END), None, &[]).await?;
        }
        let compared = Query { origin: revision(after), ..everything(ServiceFilter { baseline: Some(before.to_owned()), ..ServiceFilter::default() }) };
        Ok((store.read(&everything(ServiceFilter::default()), at(END)).await?.records, store.read(&compared, at(END)).await?.records))
    })?;

    let last = sent.iter().flat_map(|(release, spans)| spans.iter().map(move |span| (span.0, (span, *release)))).collect::<BTreeMap<_, _>>();
    let held = |route: &str, release: &str| latency(&last.values().filter(|(span, owner)| (span.3, *owner) == (route, release)).map(|(span, _)| (span.1, span.2)).collect::<Vec<_>>());
    let every = ROUTES.into_iter().cartesian_product([after, before]).filter_map(|(route, release)| Some((Some(route.to_owned()), Some(release.to_owned()), Some(held(route, release)?))));
    prop_assert_eq!(each.into_iter().map(|row| (row.route, row.service.deployment, row.latency)).collect::<Vec<_>>(), every.collect::<Vec<_>>());

    let change = |(now, then): (Latency, Latency)| {
        let [p50_ns, p95_ns, p99_ns] = [(now.p50_ns, then.p50_ns), (now.p95_ns, then.p95_ns), (now.p99_ns, then.p99_ns)].map(|(later, earlier)| later.cast_signed() - earlier.cast_signed());
        LatencyChange { p50_ns, p95_ns, p99_ns, error_rate: rounded(share(now) - share(then)) }
    };
    let both = ROUTES.into_iter().map(|route| (Some(route.to_owned()), held(route, after), held(route, before))).filter(|(_, now, then)| now.is_some() || then.is_some());
    let both = both.map(|(route, now, then)| (route, now, then, now.zip(then).map(change))).collect::<Vec<_>>();
    let read = compared.into_iter().map(|row| (row.route, row.latency, row.baseline, row.change.map(|moved| LatencyChange { error_rate: rounded(moved.error_rate), ..moved })));
    prop_assert_eq!(read.collect::<Vec<_>>(), both);
}

// --- [ERRORS]

#[property_test]
fn exceptions_group_by_kind_beside_every_other_failure(#[strategy = btree_map(1..END, (select(KINDS.to_vec()), 0..5_usize), 1..10)] failures: BTreeMap<u64, (&'static str, usize)>) {
    let read = ran(async {
        let store = empty_store().await?;
        for sent in &failures.iter().chunks(5) {
            let (spans, records) = sent.partition_map::<Vec<_>, Vec<_>, _, _, _>(|(&second, &(kind, form))| {
                let message = second.to_string();
                let (typed, untyped) = (attributes(&[("exception.type", kind), ("exception.message", &message)]), attributes(&[("exception.message", &message)]));
                let thrown = |stated| vec![Event { time_unix_nano: second * SECOND, name: "exception".to_owned(), attributes: stated, ..Event::default() }];
                let ended = Span { end_time_unix_nano: second * SECOND, ..request(second, "/cart", 0, true) };
                match form {
                    0 => Either::Left(Span { events: thrown(typed), ..ended }),
                    1 => Either::Right(LogRecord { attributes: typed, ..line(second, "thrown") }),
                    2 => Either::Left(ended),
                    3 => Either::Right(LogRecord { severity_number: SeverityNumber::Error.into(), ..line(second, "refused") }),
                    _ => Either::Left(Span { events: thrown(untyped), status: None, ..ended }),
                }
            });
            let records = records.into_iter().chain([line(END, "fine")]).collect();
            for batch in [traces(&[], spans.clone()), traces(&[], spans), logs(&[], records)] {
                store.record(&batch, at(END), None, &[]).await?;
            }
        }
        Ok(store.read(&everything(ErrorFilter::default()), at(END)).await?.records)
    })?;
    let row = |seconds: &[u64], kind: Option<&str>| {
        let (&first, &last) = seconds.first().zip(seconds.last())?;
        let forms = seconds.iter().filter_map(|second| failures.get(second)).map(|(_, form)| *form).collect::<Vec<_>>();
        let (spans, latest) = (forms.iter().filter(|form| *form % 2 == 0).count(), *forms.last()?);
        let message = match latest {
            2 => None,
            3 => Some("refused".to_owned()),
            _ => Some(last.to_string()),
        };
        Some((at(last), kind.map(str::to_owned), (latest % 2 == 0).then(|| "GET /cart".to_owned()), message, at(first), spans as u64, (forms.len() - spans) as u64))
    };
    let groups = KINDS.into_iter().filter_map(|kind| row(&failures.iter().filter(|(_, (held, form))| *held == kind && *form < 2).map(|(second, _)| *second).collect::<Vec<_>>(), Some(kind)));
    let alone = failures.iter().filter(|(_, (_, form))| *form >= 2).filter_map(|(second, _)| row(&[*second], None));
    let expected = groups.chain(alone).sorted_unstable_by_key(|group| core::cmp::Reverse(group.0)).collect::<Vec<_>>();
    let read = read.into_iter().map(|group| (group.last, group.exception.kind, group.name, group.exception.message, group.first, group.span_events, group.log_records));
    prop_assert_eq!(read.collect::<Vec<_>>(), expected);
}

#[tokio::test]
async fn a_failure_new_to_a_revision_has_none_in_its_baseline_and_none_of_another_checkout() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let thrown = |id: u64, kind: &str| {
        let exception = Event { time_unix_nano: id * SECOND, name: "exception".to_owned(), attributes: attributes(&[("exception.type", kind)]), ..Event::default() };
        Span { events: vec![exception], ..request(id, "/cart", 1, true) }
    };
    for (checkout, deployment, spans) in
        [("one", "r1", vec![thrown(1, "Declined"), thrown(2, "Declined")]), ("one", "r2", vec![thrown(3, "Declined"), thrown(4, "Timeout")]), ("two", "r1", vec![thrown(5, "Timeout")])]
    {
        store.record(&traces(&[("zirbana.checkout", checkout), ("deployment.id", deployment)], spans), at(END), None, &[]).await?;
    }
    let origin = ServiceIdentity { checkout: Some("one".to_owned()), ..revision("r2") };
    let query = Query { origin, ..everything(ErrorFilter { baseline: Some("r1".to_owned()), ..ErrorFilter::default() }) };
    let groups = store.read(&query, at(END)).await?.records.into_iter().map(|group| (group.exception.kind, group.span_events, group.baseline)).collect::<Vec<_>>();
    assert_eq!(groups, [(Some("Timeout".to_owned()), 1, Some(0)), (Some("Declined".to_owned()), 1, Some(2))]);
    let unnamed = Query { filter: query.filter, ..everything(ErrorFilter::default()) };
    core::assert_matches!(store.read(&unnamed, at(END)).await, Err(StoreError::Query(_)));
    Ok(())
}

#[tokio::test]
async fn a_follower_is_told_of_every_failure_of_its_session_that_arrives() -> Result<(), Failure> {
    let (folder, store) = temporary_store()?;
    let failure = |session: &str, message: &str, second| {
        let record = LogRecord { attributes: attributes(&[("exception.type", "Declined"), ("exception.message", message)]), trace_id: vec![7; 16], ..line(second, message) };
        logs(&[("session.id", session)], vec![record])
    };
    store.record(&failure("mine", "before", 0), Timestamp::now(), None, &[]).await?;
    let origin = ServiceIdentity { session: Some("mine".to_owned()), ..ServiceIdentity::default() };
    let mut pages = pin!(store.follow(Query { origin, ..Query::from(ErrorFilter::default()) }));
    let mut told = async || {
        let page = timeout(Duration::from_secs(8), pages.next()).await?.ok_or("the follower ended")??;
        Ok::<_, Failure>(page.records.into_iter().map(|group| (group.exception.message, group.latest_trace)).collect::<Vec<_>>())
    };
    let trace = Some("07".repeat(16));
    assert_eq!(told().await?, [(Some("before".to_owned()), trace.clone())]);
    let other = TelemetryStore::new(&folder.path().join("history.sqlite"));
    other.record(&failure("theirs", "elsewhere", 0), Timestamp::now(), None, &[]).await?;
    other.record(&failure("mine", "after", 0), Timestamp::now(), None, &[]).await?;
    assert_eq!(told().await?, [(Some("after".to_owned()), trace.clone())]);
    store.record(&failure("mine", "long ago", 1), Timestamp::now(), None, &[]).await?;
    assert_eq!(told().await?, [(Some("long ago".to_owned()), trace)], "what arrives is told whatever its own time says");
    Ok(())
}

// --- [TRACES]

#[property_test]
fn a_trace_lists_every_span_once_below_its_parent(#[strategy = vec((option::of(0..9_u64), 0..9_u64, 0..3_usize), 1..9)] spans: Vec<(Option<u64>, u64, usize)>) {
    let sent = (0..).zip(&spans).map(|(id, &(parent, millis, batch))| {
        let parent_span_id = parent.map_or_else(Vec::new, |parent| (parent + 1).to_be_bytes().into());
        (batch, Span { trace_id: vec![7; 16], parent_span_id, start_time_unix_nano: SECOND + millis * 1_000_000, end_time_unix_nano: 2 * SECOND, ..request(id, "/cart", 0, false) })
    });
    let batches = sent.into_group_map();
    let page = ran(async {
        let store = empty_store().await?;
        for batch in batches.into_values() {
            for _ in 0..2 {
                store.record(&traces(&[], batch.clone()), at(END), None, &[]).await?;
            }
        }
        Ok(store.read(&everything(TraceFilter::default()), at(END)).await?)
    })?;
    let [trace] = page.records.as_slice() else { return Err(proptest::test_runner::TestCaseError::fail(format!("{page:?}"))) };
    let name = |id: u64| hex::encode((id + 1).to_be_bytes());
    let known = (0..spans.len() as u64).map(name).collect::<BTreeSet<_>>();
    prop_assert_eq!(trace.spans.iter().map(|span| span.id.clone()).sorted_unstable().collect::<Vec<_>>(), known.iter().cloned().collect::<Vec<_>>());
    for (position, span) in trace.spans.iter().enumerate() {
        let above = trace.spans.iter().take(position).rfind(|earlier| earlier.depth < span.depth).map(|parent| (Some(&parent.id), parent.depth + 1));
        let expected = if span.depth == 0 { None } else { Some((span.parent.as_ref(), span.depth)) };
        prop_assert_eq!(above, expected, "{:?}", trace.spans);
    }
    let roots = (0..).zip(&spans).filter(|(_, (parent, ..))| parent.is_none_or(|parent| parent >= spans.len() as u64)).map(|(id, _)| name(id)).collect::<BTreeSet<_>>();
    let listed = trace.spans.iter().filter(|span| span.depth == 0).map(|span| span.id.clone()).collect::<BTreeSet<_>>();
    prop_assert!(roots.is_subset(&listed), "{:?} are roots of {:?}", roots, trace.spans);
}

#[tokio::test]
async fn a_failed_request_leads_to_the_exception_and_logs_at_the_span_they_belong_to() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let trace = Uuid::from_u128(1);
    let stack = "Declined: card\n    at pay (cart.ts:12:3)";
    let exception = Event { time_unix_nano: 2 * SECOND, name: "exception".to_owned(), attributes: attributes(&[("exception.stacktrace", stack)]), ..Event::default() };
    let outer = request(0, "/cart", 2_000, true);
    let inner = Span { trace_id: outer.trace_id.clone(), parent_span_id: outer.span_id.clone(), events: vec![exception], ..request(1, "/pay", 1_500, true) };
    let log = |second, span_id: Vec<u8>, text| LogRecord { trace_id: outer.trace_id.clone(), span_id, ..line(second, text) };
    store.record(&logs(&[("service.name", "mail")], vec![log(3, inner.span_id.clone(), "refunded"), log(1, Vec::new(), "queued"), line(1, "unrelated")]), at(4), None, &[]).await?;
    store.record(&traces(&[("service.name", "pay")], vec![inner]), at(4), None, &[]).await?;
    let untraced = LogRecord { attributes: attributes(&[("exception.stacktrace", stack)]), ..line(4, "declined") };
    store.record(&logs(&[("service.name", "pay")], vec![untraced]), at(4), None, &[]).await?;
    store.record(&traces(&[("service.name", "shop")], vec![outer]), at(4), None, &[]).await?;

    let errors = store.read(&everything(ErrorFilter { contains: Some("cart.ts:12".to_owned()), ..ErrorFilter::default() }), at(5)).await?.records;
    let [failure] = errors.as_slice() else { return Err(format!("{errors:?}").into()) };
    let found = (failure.exception.kind.as_deref(), failure.exception.message.as_deref(), failure.span_events, failure.log_records);
    assert_eq!(found, (Some("Declined"), Some("card"), 1, 1));
    assert_eq!(failure.latest_trace.as_deref().map(Uuid::try_parse).transpose()?, Some(trace), "a record without a trace hides none");
    let much_later = at(100_000);
    let page = store.read(&Query::from(TraceFilter { trace: Some(trace) }), much_later).await?;
    let [found] = page.records.as_slice() else { return Err(format!("{page:?}").into()) };
    let spans = found.spans.iter().map(|span| {
        let events = span.events.iter().map(|event| (event.service.name.as_deref(), event.body.as_deref(), event.exception.as_ref().and_then(|thrown| thrown.frame.as_deref()))).collect::<Vec<_>>();
        (span.depth, span.service.name.as_deref(), span.failed, events)
    });
    let events = vec![(Some("pay"), None, Some("at pay (cart.ts:12:3)")), (Some("mail"), Some("refunded"), None)];
    assert_eq!(spans.collect::<Vec<_>>(), [(0, Some("shop"), true, Vec::new()), (1, Some("pay"), true, events)]);
    assert_eq!(found.events.iter().map(|event| event.body.as_deref()).collect::<Vec<_>>(), [Some("queued")]);
    assert_eq!((found.start, found.duration_ns), (at(1), 2 * SECOND));
    Ok(())
}

// --- [RECORDS]

#[rstest]
#[case::pino(r#"{"level":50,"time":1,"msg":"declined","trace_id":"07070707070707070707070707070707","err":{"type":"Declined","message":"card"}}"#, SeverityNumber::Error, "declined", Some("Declined"))]
#[case::structlog(r#"{"event":"declined","level":"warning","trace_id":"07070707070707070707070707070707"}"#, SeverityNumber::Warn, "declined", None)]
#[case::dotnet(r#"{"LogLevel":"Information","Message":"declined","Scopes":[{"TraceId":"07070707070707070707070707070707"}]}"#, SeverityNumber::Info, "declined", None)]
#[case::tracing(r#"{"level":"DEBUG","fields":{"message":"declined"},"traceId":"07070707070707070707070707070707"}"#, SeverityNumber::Debug, "declined", None)]
#[case::opentelemetry(r#"{"severity_number":17,"body":"declined","trace_id":"07070707070707070707070707070707"}"#, SeverityNumber::Error, "declined", None)]
fn a_structured_line_keeps_the_severity_trace_and_exception_it_states(#[case] output: &str, #[case] severity: SeverityNumber, #[case] body: &str, #[case] exception: Option<&str>) {
    let record = output_record(at(1), OutputStream::Stdout, output);
    let LogRecord { trace_id, attributes, .. } = &record;
    assert_eq!((record.severity_number(), &record.body, trace_id, text(attributes, "exception.type")), (severity, &line(1, body).body, &vec![7; 16], exception), "{output}");
}

#[rstest]
#[case::plain("GET /cart 200", SeverityNumber::Unspecified)]
#[case::cut_json(r#"{"level":50,"msg":"#, SeverityNumber::Unspecified)]
#[case::another_shape("[1, 2]", SeverityNumber::Unspecified)]
#[case::uvicorn("INFO:     Started server process [1]", SeverityNumber::Info)]
#[case::postgres("2026-12-29 10:00:00.123 UTC [1] LOG:  database system is ready", SeverityNumber::Info)]
#[case::python_warning("/app/cart.py:3: DeprecationWarning: use pay", SeverityNumber::Warn)]
#[case::colored("2026-12-29T10:00:00Z \u{1b}[31mERROR\u{1b}[0m shop: declined", SeverityNumber::Error)]
fn a_line_without_structure_is_its_own_body_and_claims_the_severity_it_states(#[case] output: &str, #[case] severity: SeverityNumber) {
    let record = output_record(at(1), OutputStream::Stderr, output);
    assert_eq!((record.severity_number(), &record.body, text(&record.attributes, "log.iostream")), (severity, &line(1, output).body, Some("stderr")), "{output}");
}

#[rstest]
#[case::python(
    "ERROR:shop:payment failed\nTraceback (most recent call last):\n  File \"/app/cart.py\", line 12, in pay\n  File \"/venv/site-packages/bank.py\", line 80, in charge\nbank.Declined: card",
    "bank.Declined",
    "File \"/app/cart.py\", line 12, in pay"
)]
#[case::node(
    "/app/node_modules/bank.js:80\n    throw declined\n    ^\n\nDeclinedError: card\n    at charge (/app/node_modules/bank.js:80:9)\n    at pay (/app/cart.js:12:3)\n\nNode.js v27.0.0",
    "DeclinedError",
    "at pay (/app/cart.js:12:3)"
)]
#[case::dotnet(
    "Unhandled exception. Bank.DeclinedException: card\n   at System.ThrowHelper.Throw()\n   at Shop.Cart.Pay() in /app/Cart.cs:line 12",
    "Bank.DeclinedException",
    "at Shop.Cart.Pay() in /app/Cart.cs:line 12"
)]
#[case::rust("thread 'main' (7) panicked at src/cart.rs:12:3:\ncard\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace", "panic", "src/cart.rs:12:3")]
#[tokio::test]
async fn a_printed_exception_is_one_failure_at_the_frame_of_the_app(#[case] output: &str, #[case] kind: &str, #[case] frame: &str) -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let (first, rest) = output.split_once('\n').ok_or("a trace of one line")?;
    let printed = [(OutputStream::Stderr, first), (OutputStream::Stdout, "GET /cart 500")].into_iter().chain(rest.lines().map(|next| (OutputStream::Stderr, next)));
    let entries =
        printed.enumerate().map(|(position, (stream, text))| JournalEntry { position: Some(position.to_string()), records: vec![(ServiceIdentity::default(), output_record(at(1), stream, text))] });
    store.record_journal("journal", &entries.collect::<Vec<_>>(), at(1), &[], |_| (ServiceIdentity::default(), line(1, "refused"))).await?;
    let failures = store.read(&everything(ErrorFilter::default()), at(2)).await?.records;
    let failures = failures.iter().map(|ErrorGroup { exception, log_records, .. }| (exception.kind.as_deref(), exception.message.as_deref(), exception.frame.as_deref(), *log_records));
    assert_eq!(failures.collect::<Vec<_>>(), [(Some(kind), Some("card"), Some(frame), 1)]);
    Ok(())
}

#[tokio::test]
async fn a_line_without_a_level_is_a_failure_on_standard_error_alone() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let printed = [(OutputStream::Stderr, "declined"), (OutputStream::Stdout, "paid"), (OutputStream::Stderr, "INFO: started")];
    let records = printed.map(|(stream, text)| (ServiceIdentity::default(), output_record(at(1), stream, text)));
    store.record_journal("journal", &[JournalEntry { position: None, records: records.into() }], at(1), &[], |_| (ServiceIdentity::default(), line(1, "refused"))).await?;
    let failures = store.read(&everything(ErrorFilter::default()), at(2)).await?.records;
    assert_eq!(failures.into_iter().map(|group| (group.exception.message, group.severity)).collect::<Vec<_>>(), [(Some("declined".to_owned()), Some(17))]);
    Ok(())
}

#[tokio::test]
async fn refreshing_retention_preserves_the_time_of_an_undated_log() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let identity = Some(Uuid::from_u128(1));
    let undated = line(0, "interrupted");
    let batch = logs(&[], vec![line(4, "started"), undated.clone(), line(12, "resumed")]);
    let (first, repeated, now) = (at(10), at(20), at(24));
    store.record(&batch, first, identity, &[]).await?;
    store.record(&batch, repeated, identity, &[]).await?;
    store.retain(Signal::Logs, Duration::from_secs(12), now).await?;
    let window = async |time| store.read(&Query { since: Some(time), until: Some(time), ..Query::from(BatchFilter::default()) }, now).await;
    let original = window(first).await?;
    let retry = window(repeated).await?;
    let found = original.records.iter().flat_map(|stored| stored.batch.log_records().map(|(_, log)| log)).collect::<Vec<_>>();
    assert_eq!(found, [&undated]);
    core::assert_matches!(retry.records.as_slice(), []);
    Ok(())
}

#[property_test]
fn pagination_returns_each_matching_record_once(
    #[strategy = lines()] sent: Vec<(&'static str, Vec<LogFixture>)>,
    #[strategy = (option::of(select(SERVICES.to_vec())), option::of(select(vec![Severity::Info, Severity::Warn, Severity::Error])))] owned: (Option<&'static str>, Option<Severity>),
    #[strategy = option::of(select(vec!["card", "card dec", "declined", "declined tw", "ard"]))] contains: Option<&'static str>,
    #[strategy = option::of(1..3_u8)] trace: Option<u8>,
    #[strategy = (0..END, 0..END)] period: (u64, u64),
    #[strategy = 1..4_u32] limit: u32,
) {
    let (since, until) = (period.0.min(period.1), period.0.max(period.1));
    let identified = |batch: usize, index: usize| format!("{batch}.{index}");
    let read = ran(async {
        let store = empty_store().await?;
        for (batch, (service, held)) in sent.iter().enumerate() {
            let records = held.iter().enumerate().map(|(index, held)| LogRecord {
                severity_number: held.severity as i32,
                trace_id: held.trace.map_or_else(Vec::new, |byte| vec![byte; 16]),
                event_name: identified(batch, index),
                ..line(held.second, held.text)
            });
            store.record(&logs(&[("service.name", service)], records.collect()), at(END), None, &[]).await?;
        }
        let filter = BatchFilter { trace: trace.map(|byte| Uuid::from_bytes([byte; 16])), severity: owned.1, contains: contains.map(str::to_owned), ..BatchFilter::default() };
        let mut query = Query {
            origin: ServiceIdentity { name: owned.0.map(str::to_owned), ..ServiceIdentity::default() },
            since: Some(at(since)),
            until: Some(at(until)),
            limit: NonZero::new(limit),
            ..Query::from(filter)
        };
        let (mut names, total) = (Vec::new(), sent.iter().map(|(_, held)| held.len()).sum());
        loop {
            (names.len() <= total).ok_or("pages without an end")?;
            let page = store.read(&query, at(END)).await?;
            (page.records.len() <= limit as usize && page.records.is_sorted_by_key(|held| core::cmp::Reverse(held.sequence))).ok_or("a page out of order or over its limit")?;
            names.extend(page.records.iter().flat_map(|held| held.batch.log_records()).map(|(_, record)| record.event_name.clone()));
            let Some(Omitted::Before(sequence)) = page.omitted else { break Ok(names) };
            query.filter.before = Some(sequence);
        }
    })?;
    let matches = |service: &str, held: &LogFixture| {
        (since..=until).contains(&held.second)
            && owned.0.is_none_or(|asked| asked == service)
            && owned.1.is_none_or(|least| held.severity as i32 >= least as i32)
            && contains.is_none_or(|asked| format!(" {}", held.text).contains(&format!(" {asked}")))
            && trace.is_none_or(|asked| held.trace == Some(asked))
    };
    let expected = sent.iter().enumerate().flat_map(|(batch, (service, held))| held.iter().enumerate().filter(|(_, held)| matches(service, held)).map(move |(index, _)| identified(batch, index)));
    prop_assert_eq!(read.into_iter().sorted_unstable().collect::<Vec<_>>(), expected.sorted_unstable().collect::<Vec<_>>());
}

#[rstest]
#[case::end_before_start(Query { since: Some(at(9)), until: Some(at(8)), ..Query::from(SeriesFilter::default()) })]
#[case::step_of_nothing(everything(SeriesFilter { step: Some(SignedDuration::ZERO), ..SeriesFilter::default() }))]
#[tokio::test]
async fn a_period_or_step_that_covers_nothing_is_refused(#[case] query: Query<SeriesFilter>) -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    core::assert_matches!(store.read(&query, at(END)).await, Err(StoreError::Query(_)));
    Ok(())
}
