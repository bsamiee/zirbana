use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::{Either, Itertools};
use jiff::{SignedDuration, Timestamp};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, DataPointFlags, Histogram, HistogramDataPoint, Metric, NumberDataPoint, Summary, SummaryDataPoint, metric, summary_data_point};
use opentelemetry_proto::{tonic::trace::v1::Span, tonic::trace::v1::span::Event};
use proptest::arbitrary::any;
use proptest::collection::{btree_map, vec};
use proptest::{option, prop_assert_eq, property_test, sample::select, strategy::Strategy};
use rstest::rstest;
use uuid::Uuid;
use zirbana_faults::ran;
use zirbana_telemetry::metrics::{Instrument, Series, number};
use zirbana_telemetry::storage::{Latency, LatencyChange, Query, Severity, StoreError};
use zirbana_telemetry::{Batch, Signal};

use crate::fixtures::{Failure, INSTRUMENTS, SECOND, at, attributes, empty_store, line, logs, metrics, request, temporary_store, traces};

// --- [FIXTURES] ------------------------------------------------------------------------

const END: u64 = 60;
const ROUTES: [&str; 2] = ["/cart", "/mail"];
const RELEASES: [&str; 2] = ["before", "after"];
const SERVICES: [&str; 2] = ["shop", "mail"];
const KINDS: [&str; 2] = ["Declined", "Timeout"];

fn everything() -> Query { Query { since: Some(Timestamp::UNIX_EPOCH), ..Query::default() } }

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
        Ok(store.series(&Query { since: Some(at(since.into())), until: Some(at(until.into())), step, limit, ..Query::default() }, at(END)).await?)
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
    prop_assert_eq!(page.omitted.map_or(0, NonZero::get), expected.len().saturating_sub(limit) as u64);
}

#[tokio::test]
async fn a_distribution_reads_as_its_population_and_quantiles() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let quantile_values = vec![summary_data_point::ValueAtQuantile { quantile: 0.5, value: 7.0 }];
    let point = SummaryDataPoint { time_unix_nano: SECOND, count: 3, sum: 21.0, quantile_values, ..SummaryDataPoint::default() };
    let data = Some(metric::Data::Summary(Summary { data_points: vec![point] }));
    store.record(&metrics(&[], vec![Metric { name: "size".to_owned(), unit: "s".to_owned(), data, ..Metric::default() }]), at(2), None, &[]).await?;
    let read = async |name: &str| {
        let page = store.series(&Query { metric: Some(name.to_owned()), ..everything() }, at(2)).await?;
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
    let query = Query { deployment: Some("after".to_owned()), baseline: Some("before".to_owned()), ..everything() };
    let page = store.routes(&query, at(5)).await?;
    let [route] = page.records.as_slice() else { return Err(format!("{page:?}").into()) };
    let before = route.baseline.ok_or("missing baseline")?;
    assert_eq!((before.requests, before.failed, route.latency), (8, 8, Some(before)));
    let first = store.routes(&Query { limit: Some(NonZero::<u32>::MIN), ..everything() }, at(5)).await?;
    let [selected] = first.records.as_slice() else { return Err(format!("{first:?}").into()) };
    assert_eq!((&selected.service.deployment, selected.latency, first.omitted), (&query.deployment, Some(before), NonZero::new(1)));
    Ok(())
}

#[tokio::test]
async fn ingress_orders_overlapping_samples_by_time_after_resolving_corrections() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let record = async |received, samples: &[(u64, &str, u64)]| store.record(&ingress("live", 1, samples), at(received), None, &[]).await;
    record(6, &[(5, "200", 12), (2, "200", 10), (3, "200", 14)]).await?;
    record(8, &[(4, "200", 2), (4, "503", 1)]).await?;
    record(7, &[(4, "200", 30)]).await?;
    let query = Query { since: Some(at(2)), ..Query::default() };
    let page = store.routes(&query, at(8)).await?;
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
    let query = Query { since: Some(at(2)), route: Some("shop/cart".to_owned()), deployment: Some("after".to_owned()), baseline: Some("before".to_owned()), ..Query::default() };
    let page = store.routes(&query, at(4)).await?;
    let [route] = page.records.as_slice() else { return Err(format!("{page:?}").into()) };
    assert_eq!(route.latency.map(|held| (held.requests, held.failed)), Some((4, 0)));
    assert_eq!(route.baseline.map(|held| (held.requests, held.failed)), Some((8, 2)));
    assert_eq!(route.change.map(|change| change.error_rate), Some(-0.25));
    let same = Query { baseline: query.deployment.clone(), ..query };
    let repeated = store.routes(&same, at(4)).await?;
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
        let asked = Query { deployment: Some(after.to_owned()), baseline: Some(before.to_owned()), ..everything() };
        Ok((store.latencies(&everything(), at(END)).await?.records, store.latencies(&asked, at(END)).await?.records))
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
        Ok(store.errors(&everything(), at(END)).await?.records)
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

// --- [RECORDS]

#[tokio::test]
async fn refreshing_retention_preserves_the_time_of_an_undated_log() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let identity = Some(Uuid::from_u128(1));
    let undated = line(0, "interrupted");
    let batch = logs(&[], vec![line(4, "started"), undated.clone(), line(12, "resumed")]);
    let (first, repeated, now) = (at(10), at(20), at(24));
    store.record(&batch, first, identity, &[]).await?;
    store.record(&batch, repeated, identity, &[]).await?;
    store.retain(Signal::Logs, core::time::Duration::from_secs(12), now).await?;
    let window = async |time| store.batches(&Query { since: Some(time), until: Some(time), ..Query::default() }, now).await;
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
        let mut query = Query {
            since: Some(at(since)),
            until: Some(at(until)),
            service: owned.0.map(str::to_owned),
            severity: owned.1,
            contains: contains.map(str::to_owned),
            trace: trace.map(|byte| hex::encode([byte; 16])),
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
                break Ok(names);
            }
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
#[case::words_in_a_series(Query { contains: Some("card".to_owned()), ..everything() })]
#[case::page_of_a_series(Query { before: Some(1), ..everything() })]
#[case::end_before_start(Query { since: Some(at(9)), until: Some(at(8)), ..Query::default() })]
#[case::step_of_nothing(Query { step: Some(SignedDuration::ZERO), ..everything() })]
#[tokio::test]
async fn a_filter_a_report_cannot_apply_is_refused(#[case] query: Query) -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    core::assert_matches!(store.series(&query, at(END)).await, Err(StoreError::Query(_)));
    Ok(())
}
