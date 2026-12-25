use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, DataPointFlags, Histogram, HistogramDataPoint, Metric, NumberDataPoint, Summary, SummaryDataPoint, metric, summary_data_point};
use opentelemetry_proto::tonic::trace::v1::span::{Event, SpanKind};
use opentelemetry_proto::tonic::trace::v1::status::StatusCode;
use opentelemetry_proto::tonic::trace::v1::{Span, Status};
use proptest::collection::{btree_map, vec};
use proptest::prelude::*;
use proptest::sample::select;
use proptest::{option, property_test};
use rstest::rstest;
use zirbana_telemetry::metrics::{Instrument, Series, number};
use zirbana_telemetry::storage::{Latency, Query, Severity, StoreError};

use crate::fixtures::{Failure, RUNTIME, SECOND, at, attributes, history, line, logs, metrics, traces};

// --- [FIXTURES] ------------------------------------------------------------------------

const END: u64 = 60;

fn everything() -> Query { Query { since: Some(Timestamp::UNIX_EPOCH), ..Query::default() } }

fn request(id: u64, route: &str, millis: u64, is_failed: bool) -> Span {
    Span {
        trace_id: u128::from(id + 1).to_be_bytes().into(),
        span_id: (id + 1).to_be_bytes().into(),
        kind: SpanKind::Server.into(),
        attributes: attributes(&[("http.request.method", "GET"), ("http.route", route)]),
        start_time_unix_nano: SECOND,
        end_time_unix_nano: SECOND + millis * 1_000_000,
        status: is_failed.then(|| Status { code: StatusCode::Error.into(), message: String::new() }),
        ..Span::default()
    }
}

fn percentile(sorted: &[u64], percent: usize) -> u64 { sorted[(sorted.len() * percent).div_ceil(100) - 1] * 1_000_000 }

fn latency(requests: &[(u64, bool)]) -> Option<Latency> {
    let mut sorted = requests.iter().map(|(millis, _)| *millis).collect::<Vec<_>>();
    sorted.sort_unstable();
    let failed = requests.iter().filter(|(_, is_failed)| *is_failed).count() as u64;
    (!sorted.is_empty()).then(|| Latency { requests: sorted.len() as u64, failed, p50_ns: percentile(&sorted, 50), p95_ns: percentile(&sorted, 95), p99_ns: percentile(&sorted, 99) })
}

// --- [SERIES] --------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(40))]
fn a_series_reads_as_its_samples_do_by_hand(
    #[strategy = btree_map((0..2_usize, 1..END), option::weighted(0.8, 0..100_u32), 1..24)] samples: BTreeMap<(usize, u64), Option<u32>>,
    #[strategy = select(vec![Instrument::Counter, Instrument::Delta, Instrument::Gauge, Instrument::UpDownCounter])] instrument: Instrument,
    #[strategy = (0..END, 0..END)] period: (u64, u64),
    #[strategy = option::of(1..30_u64)] step: Option<u64>,
    #[strategy = 1..5_usize] size: usize,
) {
    let (since, until) = (period.0.min(period.1), period.0.max(period.1));
    let read = RUNTIME.block_on(async {
        let (_folder, store) = history()?;
        for held in samples.iter().collect::<Vec<_>>().chunks(size) {
            let points = held.iter().map(|((series, second), value)| {
                let point =
                    Series { time: at(*second), start: None, name: "jobs", unit: "" }.point(number(value.unwrap_or_default().into()), [opentelemetry::KeyValue::new("queue", series.to_string())]);
                if value.is_none() { NumberDataPoint { value: None, flags: DataPointFlags::NoRecordedValueMask as u32, ..point } } else { point }
            });
            let metric = Series { time: at(END), start: None, name: "jobs", unit: "" }.metric(points.collect(), instrument).ok_or("a metric")?;
            for _ in 0..2 {
                store.record(&metrics(&[], vec![metric.clone()]), at(END), None, &[]).await?;
            }
        }
        let step = step.map(|step| SignedDuration::from_secs(step.cast_signed()));
        Ok::<_, Failure>(store.series(&Query { since: Some(at(since)), until: Some(at(until)), step, ..Query::default() }, at(END)).await?.records)
    });
    let read = read.map_err(|failure| TestCaseError::fail(failure.to_string()))?;
    let read = read
        .into_iter()
        .map(|series| (series.attributes["queue"].as_str().map(str::to_owned), series.samples.iter().map(|held| (held.at.as_second().cast_unsigned(), held.value, held.rate)).collect::<Vec<_>>()));

    let expected = (0..2_usize).filter_map(|series| {
        let held = samples.iter().filter(|((owner, second), _)| *owner == series && (since..=until).contains(second)).map(|((_, second), value)| (*second, value.map(f64::from))).collect::<Vec<_>>();
        let mut slots = BTreeMap::<u64, (u64, Option<f64>, f64, u64)>::new();
        for (index, &(second, value)) in held.iter().enumerate() {
            let slot = slots.entry(step.map_or(0, |step| (second - since) / step)).or_default();
            (slot.0, slot.1) = (second, value);
            let grown = index.checked_sub(1).map(|before| held[before]).and_then(|(earlier, before)| {
                let grown = match instrument {
                    Instrument::Delta => value?,
                    Instrument::Counter if value? < before? => value?,
                    Instrument::Counter => value? - before?,
                    Instrument::Gauge | Instrument::UpDownCounter => return None,
                };
                Some((grown, second - earlier))
            });
            grown.into_iter().for_each(|(grown, elapsed)| (slot.2, slot.3) = (slot.2 + grown, slot.3 + elapsed));
        }
        let slots =
            slots.into_values().map(|(second, value, grown, elapsed)| (second, value, (elapsed > 0).then(|| grown / f64::from(u32::try_from(elapsed).unwrap_or(u32::MAX))))).collect::<Vec<_>>();
        (!slots.is_empty()).then(|| (Some(series.to_string()), slots))
    });
    prop_assert_eq!(read.collect::<Vec<_>>(), expected.collect::<Vec<_>>());
}

#[tokio::test]
async fn a_distribution_reads_as_its_population_and_quantiles() -> Result<(), Failure> {
    let (_folder, store) = history()?;
    let time_unix_nano = SECOND;
    let histogram = Histogram {
        data_points: vec![HistogramDataPoint { time_unix_nano, count: 4, sum: Some(2.5), ..HistogramDataPoint::default() }],
        aggregation_temporality: AggregationTemporality::Cumulative.into(),
    };
    let quantile_values = vec![summary_data_point::ValueAtQuantile { quantile: 0.5, value: 7.0 }];
    let summary = Summary { data_points: vec![SummaryDataPoint { time_unix_nano, count: 3, sum: 21.0, quantile_values, ..SummaryDataPoint::default() }] };
    let named = |name: &str, data| Metric { name: name.to_owned(), unit: "s".to_owned(), data: Some(data), ..Metric::default() };
    store.record(&metrics(&[], vec![named("wait", metric::Data::Histogram(histogram)), named("size", metric::Data::Summary(summary))]), at(2), None, &[]).await?;
    let read = async |name: &str| {
        let page = store.series(&Query { metric: Some(name.to_owned()), ..everything() }, at(2)).await?;
        Ok::<_, StoreError>(page.records.into_iter().map(|series| (series.to_string(), series.unit, series.samples[0].value)).collect::<Vec<_>>())
    };
    let row = |name: &str, unit: &str, value| (name.to_owned(), unit.to_owned(), Some(value));
    assert_eq!(read("wait").await?, [row("wait_count", "", 4.0), row("wait_sum", "s", 2.5)]);
    assert_eq!(read("size_sum").await?, [row("size_sum", "s", 21.0)]);
    assert_eq!(read("size").await?, [row("size quantile=0.5", "s", 7.0), row("size_count", "", 3.0), row("size_sum", "s", 21.0)]);
    Ok(())
}

// --- [REQUESTS] ------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(40))]
fn latencies_are_the_percentiles_of_the_requests_last_reported(
    #[strategy = vec((0..40_u64, 1..200_u64, any::<bool>(), 0..2_usize, 0..2_usize), 1..60)] spans: Vec<(u64, u64, bool, usize, usize)>,
    #[strategy = 1..20_usize] size: usize,
) {
    let (routes, releases) = (["/cart", "/mail"], ["before", "after"]);
    let read = RUNTIME.block_on(async {
        let (_folder, store) = history()?;
        for sent in spans.chunks(size).flat_map(|held| held.chunk_by(|left, right| left.4 == right.4)) {
            let requests = sent.iter().map(|&(id, millis, is_failed, route, _)| request(id, routes[route], millis, is_failed)).collect();
            store.record(&traces(&[("deployment.id", releases[sent[0].4])], requests), at(END), None, &[]).await?;
        }
        let compared = Query { deployment: Some(releases[1].to_owned()), baseline: Some(releases[0].to_owned()), ..everything() };
        Ok::<_, Failure>((store.latencies(&everything(), at(END)).await?.records, store.latencies(&compared, at(END)).await?.records))
    });
    let (each, compared) = read.map_err(|failure| TestCaseError::fail(failure.to_string()))?;

    let last = spans.iter().map(|span| (span.0, span)).collect::<BTreeMap<_, _>>();
    let held = |route: usize, release: usize| latency(&last.values().filter(|span| (span.3, span.4) == (route, release)).map(|span| (span.1, span.2)).collect::<Vec<_>>());
    let every = (0..2).flat_map(|route| [1, 0].map(|release| (Some(routes[route].to_owned()), Some(releases[release].to_owned()), held(route, release)))).filter(|(.., latency)| latency.is_some());
    prop_assert_eq!(each.into_iter().map(|row| (row.route, row.deployment, row.latency)).collect::<Vec<_>>(), every.collect::<Vec<_>>());

    let both = (0..2).map(|route| (Some(routes[route].to_owned()), held(route, 1), held(route, 0))).filter(|(_, after, before)| after.is_some() || before.is_some());
    prop_assert_eq!(compared.iter().map(|row| (row.route.clone(), row.latency, row.baseline)).collect::<Vec<_>>(), both.collect::<Vec<_>>());
    for (row, change) in compared.iter().filter_map(|row| Some((row, row.change?))) {
        let (after, before) = (row.latency.unwrap(), row.baseline.unwrap());
        prop_assert_eq!(
            [change.p50_ns, change.p95_ns, change.p99_ns],
            [(after.p50_ns, before.p50_ns), (after.p95_ns, before.p95_ns), (after.p99_ns, before.p99_ns)].map(|(after, before)| after.cast_signed() - before.cast_signed())
        );
        let rate = |held: Latency| held.failed as f64 / held.requests as f64;
        prop_assert!((change.error_rate - (rate(after) - rate(before))).abs() < 1.0e-12);
    }
}

#[tokio::test]
async fn a_percentile_is_the_least_time_that_covers_its_share() -> Result<(), Failure> {
    let (_folder, store) = history()?;
    store.record(&traces(&[], (1..=100).map(|millis| request(millis, "/cart", millis, millis > 90)).collect()), at(END), None, &[]).await?;
    let read = store.latencies(&everything(), at(END)).await?.records.into_iter().filter_map(|row| row.latency).collect::<Vec<_>>();
    assert_eq!(read, [Latency { requests: 100, failed: 10, p50_ns: 50_000_000, p95_ns: 95_000_000, p99_ns: 99_000_000 }]);
    Ok(())
}

// --- [ERRORS] --------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(40))]
fn exceptions_group_by_kind_beside_every_other_failure(#[strategy = btree_map(1..END, (0..2_usize, 0..4_usize), 1..16)] failures: BTreeMap<u64, (usize, usize)>) {
    let kinds = ["Declined", "Timeout"];
    let read = RUNTIME.block_on(async {
        let (_folder, store) = history()?;
        for (&second, &(kind, form)) in &failures {
            let thrown = attributes(&[("exception.type", kinds[kind]), ("exception.message", &second.to_string())]);
            let severity_number = SeverityNumber::Error.into();
            let ended = Span { end_time_unix_nano: second * SECOND, ..request(second, "/cart", 0, true) };
            let batch = match form {
                0 => traces(&[], vec![Span { events: vec![Event { time_unix_nano: second * SECOND, name: "exception".to_owned(), attributes: thrown, ..Event::default() }], ..ended }]),
                1 => logs(&[], vec![line(second, "fine"), LogRecord { attributes: thrown, ..line(second, "thrown") }]),
                2 => traces(&[], vec![ended]),
                _ => logs(&[], vec![LogRecord { severity_number, ..line(second, "refused") }]),
            };
            for _ in 0..=usize::from(form % 2 == 0) {
                store.record(&batch, at(END), None, &[]).await?;
            }
        }
        Ok::<_, Failure>(store.errors(&everything(), at(END)).await?.records)
    });
    let read = read.map_err(|failure| TestCaseError::fail(failure.to_string()))?;
    let groups = kinds.into_iter().enumerate().filter_map(|(index, kind)| {
        let seconds = |forms: &[usize]| failures.iter().filter(|(_, (held, form))| *held == index && forms.contains(form)).map(|(second, _)| *second).collect::<Vec<_>>();
        let (all, spans) = (seconds(&[0, 1]), seconds(&[0]));
        let last = *all.last()?;
        Some((last, Some(kind.to_owned()), Some(last.to_string()), all[0], spans.len() as u64, (all.len() - spans.len()) as u64))
    });
    let alone = failures.iter().filter(|(_, (_, form))| *form >= 2).map(|(&second, (_, form))| (second, None, None, second, u64::from(*form == 2), u64::from(*form == 3)));
    let mut expected = groups.chain(alone).collect::<Vec<_>>();
    expected.sort_unstable_by_key(|group| core::cmp::Reverse(group.0));
    let second = |time: Timestamp| time.as_second().cast_unsigned();
    prop_assert_eq!(
        read.into_iter().map(|group| (second(group.last), group.exception.kind, group.exception.message, second(group.first), group.span_events, group.log_records)).collect::<Vec<_>>(),
        expected
    );
}

// --- [RECORDS] -------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Line {
    second: u64,
    severity: Severity,
    text: &'static str,
    trace: Option<u8>,
}

fn lines() -> impl Strategy<Value = Vec<(usize, Vec<Line>)>> {
    let severity = select(vec![Severity::Info, Severity::Warn, Severity::Error]);
    let text = select(vec!["card declined", "card expired", "the card declined twice", "declined"]);
    let line = (1..END, severity, text, option::of(1..3_u8)).prop_map(|(second, severity, text, trace)| Line { second, severity, text, trace });
    vec((0..2_usize, vec(line, 1..5)), 1..8)
}

#[property_test(config = ProptestConfig::with_cases(40))]
fn pages_hold_every_record_a_filter_matches_once(
    #[strategy = lines()] sent: Vec<(usize, Vec<Line>)>,
    #[strategy = (option::of(0..2_usize), option::of(select(vec![Severity::Info, Severity::Warn, Severity::Error])))] owned: (Option<usize>, Option<Severity>),
    #[strategy = option::of(select(vec!["card", "card dec", "declined", "declined tw", "ard"]))] contains: Option<&'static str>,
    #[strategy = option::of(1..3_u8)] trace: Option<u8>,
    #[strategy = (0..END, 0..END)] period: (u64, u64),
    #[strategy = 1..4_u32] limit: u32,
) {
    let (since, until, services) = (period.0.min(period.1), period.0.max(period.1), ["shop", "mail"]);
    let identified = |batch: usize, index: usize| format!("{batch}.{index}");
    let read = RUNTIME.block_on(async {
        let (_folder, store) = history()?;
        for (batch, (service, held)) in sent.iter().enumerate() {
            let records = held.iter().enumerate().map(|(index, held)| LogRecord {
                severity_number: held.severity as i32,
                trace_id: held.trace.map_or_else(Vec::new, |trace| vec![trace; 16]),
                event_name: identified(batch, index),
                ..line(held.second, held.text)
            });
            store.record(&logs(&[("service.name", services[*service])], records.collect()), at(END), None, &[]).await?;
        }
        let mut query = Query {
            since: Some(at(since)),
            until: Some(at(until)),
            service: owned.0.map(|service| services[service].to_owned()),
            severity: owned.1,
            contains: contains.map(str::to_owned),
            trace: trace.map(|trace| hex::encode([trace; 16])),
            limit: NonZero::new(limit),
            ..Query::default()
        };
        let (mut names, total) = (Vec::new(), sent.iter().map(|(_, held)| held.len()).sum());
        loop {
            (names.len() <= total).ok_or("pages without an end")?;
            let page = store.batches(&query, at(END)).await?;
            (page.records.len() <= limit as usize && page.records.is_sorted_by_key(|held| core::cmp::Reverse(held.sequence))).ok_or("a page out of order or over its limit")?;
            names.extend(page.records.iter().flat_map(|held| held.batch.log_records()).map(|(_, record)| record.event_name.clone()));
            query.before = page.before;
            if page.before.is_none() {
                break Ok::<_, Failure>(names);
            }
        }
    });
    let mut read = read.map_err(|failure| TestCaseError::fail(failure.to_string()))?;
    let matches = |service: usize, held: &Line| {
        (since..=until).contains(&held.second)
            && owned.0.is_none_or(|asked| asked == service)
            && owned.1.is_none_or(|least| held.severity as i32 >= least as i32)
            && contains.is_none_or(|asked| format!(" {}", held.text).contains(&format!(" {asked}")))
            && trace.is_none_or(|asked| held.trace == Some(asked))
    };
    let expected = sent.iter().enumerate().flat_map(|(batch, (service, held))| held.iter().enumerate().filter(|(_, held)| matches(*service, held)).map(move |(index, _)| identified(batch, index)));
    let count = read.len();
    read.sort_unstable();
    read.dedup();
    prop_assert_eq!(count, read.len(), "a record is on two pages");
    prop_assert_eq!(read.into_iter().collect::<BTreeSet<_>>(), expected.collect::<BTreeSet<_>>());
}

#[rstest]
#[case::words_in_a_series(Query { contains: Some("card".to_owned()), ..everything() })]
#[case::page_of_a_series(Query { before: Some(1), ..everything() })]
#[case::end_before_start(Query { since: Some(at(9)), until: Some(at(8)), ..Query::default() })]
#[case::more_samples_than_a_page_holds(Query { step: Some(SignedDuration::from_nanos(1)), ..everything() })]
#[tokio::test]
async fn a_filter_a_report_cannot_apply_is_refused(#[case] query: Query) -> Result<(), Failure> {
    let (_folder, store) = history()?;
    core::assert_matches!(store.series(&query, at(END)).await, Err(StoreError::Query(_)));
    Ok(())
}
