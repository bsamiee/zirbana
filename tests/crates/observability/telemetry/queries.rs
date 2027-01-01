use core::{iter, num::NonZero, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use itertools::{Either, Itertools, chain};
use jiff::{SignedDuration, Timestamp};
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::tonic::metrics::v1::{
    AggregationTemporality, DataPointFlags, ExponentialHistogram, ExponentialHistogramDataPoint, Histogram, HistogramDataPoint, Metric, NumberDataPoint, Summary, SummaryDataPoint,
    exponential_histogram_data_point::Buckets, metric, summary_data_point,
};
use opentelemetry_proto::{tonic::trace::v1::Span, tonic::trace::v1::span::Event, transform::common::tonic::Attributes};
use proptest::arbitrary::any;
use proptest::collection::{btree_map, vec};
use proptest::{option, prop_assert, prop_assert_eq, property_test, sample::select, strategy::Strategy};
use rstest::rstest;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_faults::block_on;
use zirbana_telemetry::metrics::{Instrument, Observation, number};
use zirbana_telemetry::signals::{OutputStream, Severity, output_record, text};
use zirbana_telemetry::storage::{
    BatchFilter, CopyFilter, ErrorFilter, ErrorGroup, JournalEntry, Latency, Omitted, Query, ReleaseFilter, ReleaseStatistics, RequestPeriod, RequestSource, Retention, RouteFilter, SeriesFilter,
    ServiceFilter, StoreError, TraceFilter,
};
use zirbana_telemetry::{Batch, Estimate, Outcomes, ServiceIdentity, Signal, TelemetryStore, Traffic};

use crate::fixtures::{Failure, SECOND, at, attributes, empty_store, everything, line, logs, metrics, only, request, temporary_store, traces};

// --- [VALUES] --------------------------------------------------------------------------

const END: u64 = 60;
const ROUTES: [&str; 2] = ["/cart", "/mail"];
const RELEASES: [&str; 2] = ["before", "after"];
const SERVICES: [&str; 2] = ["shop", "mail"];
const KINDS: [&str; 2] = ["Declined", "Timeout"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Counted<'fixture> {
    second: u64,
    status: Option<i64>,
    protocol: &'fixture str = "http",
    buckets: [u64; 3],
}

#[derive(Clone, Copy)]
struct Scraped {
    release: &'static str = "after",
    start: u64 = 1,
    received: u64,
    samples: &'static [(u64, i64, u64)],
}

#[derive(Debug, Clone)]
struct LogFixture {
    second: u64,
    severity: Severity,
    text: &'static str,
    trace: Option<u8>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn latency(requests: &[(u64, bool)]) -> Option<Latency> {
    let sorted = requests.iter().map(|(millis, _)| *millis).sorted_unstable().collect::<Vec<_>>();
    let percentile = |percent: usize| {
        let value = Duration::from_millis(*sorted.get((sorted.len() * percent).div_ceil(100).checked_sub(1)?)?).as_secs_f64();
        Some(Estimate { value, low: Some(value), high: Some(value) })
    };
    let failed = requests.iter().filter(|(_, is_failed)| *is_failed).count() as u64;
    let outcomes = Outcomes { succeeded: sorted.len() as u64 - failed, failed, .. };
    (!sorted.is_empty()).then(|| Latency { outcomes, p50: percentile(50), p95: percentile(95), p99: percentile(99) })
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn revision(deployment: &str) -> ServiceIdentity { ServiceIdentity { deployment: Some(deployment.to_owned()), ..ServiceIdentity::default() } }

fn requests(metric: &str, resource: &[(&'static str, &str)], start: u64, samples: &[Counted<'_>]) -> Batch {
    let judged = |status: Option<i64>| status.map_or_else(|| KeyValue::new("rpc.system.name", "grpc"), |status| KeyValue::new("http.response.status_code", status));
    let points = samples.iter().map(|&Counted { second, status, protocol, buckets }| HistogramDataPoint {
        attributes: Attributes::from([judged(status), KeyValue::new("http.request.method", "GET"), KeyValue::new("network.protocol.name", protocol.to_owned())]).0,
        start_time_unix_nano: start * SECOND,
        time_unix_nano: second * SECOND,
        count: buckets.iter().sum(),
        bucket_counts: buckets.to_vec(),
        explicit_bounds: vec![1.0, 2.0],
        ..HistogramDataPoint::default()
    });
    let data = Some(metric::Data::Histogram(Histogram { aggregation_temporality: AggregationTemporality::Cumulative.into(), data_points: points.collect() }));
    metrics(resource, vec![Metric { name: metric.to_owned(), unit: "s".to_owned(), data, ..Metric::default() }])
}

fn ingress(release: &str, start: u64, samples: &[(u64, i64, u64)]) -> Batch {
    let samples = samples.iter().map(|&(second, status, count)| Counted { second, status: Some(status), buckets: [count, 0, 0], .. }).collect::<Vec<_>>();
    requests("http.client.request.duration", &[("http.route", "/cart"), ("server.address", "shop"), ("route.target", "app:shop"), ("deployment.id", release)], start, &samples)
}

fn lines() -> impl Strategy<Value = Vec<(&'static str, Vec<LogFixture>)>> {
    let severity = select(vec![Severity::Info, Severity::Warn, Severity::Error]);
    let text = select(vec!["card declined", "card expired", "the card declined twice", "declined"]);
    let line = (1..END, severity, text, option::of(1..3_u8)).prop_map(|(second, severity, text, trace)| LogFixture { second, severity, text, trace });
    vec((select(SERVICES.to_vec()), vec(line, 1..5)), 1..8)
}

fn read_period(first: u64, since: u64, outcomes: Outcomes, millis: &[u64]) -> (Timestamp, RequestPeriod) {
    let latencies = millis.iter().map(|millis| Duration::from_millis(*millis)).collect();
    (at(since), RequestPeriod { through: at(since + 10), counted_after: at(first) - Duration::from_mins(1), traffic: Traffic { outcomes, latencies } })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SERIES]

#[property_test]
fn a_series_reads_as_its_samples_do_by_hand(
    #[strategy = btree_map((0..4_usize, 1..60_u32), (option::weighted(0.8, 0..9_u32), option::of(0..60_u32)), 1..16)] samples: BTreeMap<(usize, u32), (Option<u32>, Option<u32>)>,
    #[strategy = select(vec![Instrument::Counter, Instrument::UpDownCounter, Instrument::Gauge, Instrument::Delta, Instrument::UpDownDelta])] instrument: Instrument,
    #[strategy = (0..60_u32, 0..60_u32)] period: (u32, u32),
    #[strategy = option::of(1..30_u32)] step: Option<u32>,
    #[strategy = (3..9_usize, 1..5_usize)] sizes: (usize, usize),
) {
    let ((since, until), (size, limit)) = ((period.0.min(period.1), period.0.max(period.1)), sizes);
    let page = block_on(async {
        let store = empty_store().await?;
        for held in samples.iter().collect::<Vec<_>>().chunks(size) {
            let points = held.iter().flat_map(|((series, second), (value, start))| {
                let observation = Observation { time: at((*second).into()), start: start.map(|start| at(start.into())) };
                let points = observation.points([KeyValue::new("queue", series.to_string())], [("jobs", "", instrument, Some(number(value.unwrap_or_default().into())))]);
                points.map(move |(whole, point)| (whole, if value.is_none() { NumberDataPoint { value: None, flags: DataPointFlags::NoRecordedValueMask as u32, ..point } } else { point }))
            });
            let sent = metrics(&[], zirbana_telemetry::metrics::metrics(points));
            for _ in 0..2 {
                store.record(&sent, at(END), Some(Uuid::now_v7()), &[]).await?;
            }
        }
        let (step, limit) = (step.map(|step| SignedDuration::from_secs(step.into())), NonZero::new(u32::try_from(limit)?));
        Ok(store.read(&Query { since: Some(at(since.into())), until: Some(at(until.into())), limit, ..Query::from(SeriesFilter { metric: None, step }) }, at(END)).await?)
    })?;

    let grown = |prior: Option<(u32, u32)>, (second, value, start): (u32, u32, Option<u32>)| {
        let begun = start.filter(|start| 0 < *start && (since..=second).contains(start));
        let increase = match instrument {
            Instrument::Delta => Some(value),
            Instrument::Counter if begun > prior.map(|(began, _)| began) => Some(value),
            Instrument::Counter => prior.map(|(_, before)| value.checked_sub(before).unwrap_or(value)),
            Instrument::Gauge | Instrument::UpDownCounter | Instrument::UpDownDelta => None,
        };
        Some((increase?, second - prior.map(|(began, _)| began).or(begun)?))
    };
    let slot = |second: u32| step.map_or(0, |step| (second - since) / step);
    let expected = (0..4_usize).map(|series| {
        let held = samples.range((series, since)..=(series, until)).map(|((_, second), sample)| (*second, *sample)).collect::<Vec<_>>();
        let valued = held.iter().filter_map(|&(second, (value, start))| Some((second, value?, start))).collect::<Vec<_>>();
        let priors = iter::once(None).chain(valued.iter().map(|&(second, value, _)| Some((second, value))));
        let changes = valued.iter().zip(priors).filter_map(|(now, prior)| grown(prior, *now).map(|(growth, elapsed)| (slot(now.0), growth, elapsed))).collect::<Vec<_>>();
        let last = held.iter().map(|&(second, (value, _))| (slot(second), (second, value))).collect::<BTreeMap<_, _>>();
        let read = last.into_iter().map(|(index, (second, value))| {
            let (growth, elapsed) = changes.iter().filter(|change| change.0 == index).fold((0, 0), |(growth, elapsed), change| (growth + change.1, elapsed + change.2));
            (at(second.into()), value.map(f64::from), (elapsed > 0).then(|| f64::from(growth) / f64::from(elapsed)))
        });
        (BTreeMap::from([("queue".to_owned(), serde_json::Value::from(series.to_string()))]), read.collect::<Vec<_>>())
    });
    let expected = expected.filter(|(_, read)| !read.is_empty()).collect::<Vec<_>>();
    let read = page.records.iter().map(|series| (series.attributes.clone(), series.samples.iter().map(|held| (held.at, held.value, held.rate)).collect::<Vec<_>>()));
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
        let series = page.records.into_iter().map(|series| {
            (series.name, series.unit, series.attributes.get("quantile").and_then(serde_json::Value::as_f64), series.samples.iter().map(|sample| (sample.at, sample.value)).collect::<Vec<_>>())
        });
        Ok::<_, StoreError>(series.collect::<Vec<_>>())
    };
    let row = |name: &str, unit: &str, quantile, value| (name.to_owned(), unit.to_owned(), quantile, vec![(at(1), Some(value))]);
    assert_eq!(read("size_sum").await?, [row("size_sum", "s", None, 21.0)]);
    assert_eq!(read("size").await?, [row("size", "s", Some(0.5), 7.0), row("size_count", "", None, 3.0), row("size_sum", "s", None, 21.0)]);
    Ok(())
}

// --- [REQUESTS]

#[rstest]
#[case::by_status_code(2, &[
    Scraped { release: "before", received: 4, samples: &[(3, 200, 35), (2, 200, 30), (4, 200, 1), (3, 503, 6), (2, 503, 4)], .. },
    Scraped { received: 4, samples: &[(3, 200, 33), (2, 200, 30), (4, 200, 1), (3, 503, 4), (2, 503, 4)], .. },
], [4, 0], Some([6, 2]))]
#[case::since_the_start_the_proxy_stated_last(0, &[
    Scraped { received: 5, samples: &[(3, 503, 5)], .. },
    Scraped { received: 5, samples: &[(4, 503, 12)], .. },
    Scraped { release: "before", received: 5, samples: &[(4, 503, 8)], .. },
    Scraped { start: 2, received: 5, samples: &[(4, 503, 8)], .. },
], [0, 8], Some([0, 8]))]
#[case::in_the_order_of_their_time_after_corrections(2, &[
    Scraped { received: 6, samples: &[(5, 200, 12), (2, 200, 10), (3, 200, 14)], .. },
    Scraped { received: 8, samples: &[(4, 200, 2), (4, 503, 1)], .. },
    Scraped { received: 7, samples: &[(4, 200, 30)], .. },
], [16, 1], None)]
#[tokio::test]
async fn a_release_is_compared_by_the_requests_its_proxy_counted(#[case] since: u64, #[case] sent: &[Scraped], #[case] expected: [u64; 2], #[case] baseline: Option<[u64; 2]>) -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    for &Scraped { release, start, received, samples } in sent {
        store.record(&ingress(release, start, samples), at(received), None, &[]).await?;
    }
    let query = Query { origin: revision("after"), route: Some("shop/cart".to_owned()), since: Some(at(since)), ..Query::from(RouteFilter { baseline: Some("before".to_owned()) }) };
    let route = only(store.read(&query, at(8)).await?)?;
    let counted = |[succeeded, failed]: [u64; 2]| Outcomes { succeeded, failed, .. };
    assert_eq!([route.latency, route.baseline].map(|side| side.map(|latency| latency.outcomes)), [Some(counted(expected)), baseline.map(counted)]);
    Ok(())
}

#[tokio::test]
async fn a_route_counts_what_visitors_sent_and_a_release_what_the_proxy_passed_on() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let counted = |buckets| Counted { second: 2, status: Some(200), buckets, .. };
    let session = Counted { second: 2, status: Some(101), protocol: "websocket", buckets: [0, 0, 100] };
    for (route, samples) in [("/cart", vec![counted([90, 10, 0]), session]), ("/pay", vec![counted([1, 0, 0])])] {
        store.record(&requests("http.server.request.duration", &[("http.route", route), ("server.address", "shop")], 1, &samples), at(3), None, &[]).await?;
    }
    store.record(&ingress("live", 1, &[(2, 200, 4)]), at(3), None, &[]).await?;
    store.record(&requests("http.client.request.duration", &[("server.address", "bank"), ("deployment.id", "live")], 1, &[counted([9, 0, 0])]), at(3), None, &[]).await?;
    let read = async |query: Query<RouteFilter>| {
        let rows = store.read(&query, at(3)).await?.records.into_iter();
        Ok::<_, StoreError>(rows.map(|row| (row.route, row.latency.map(|latency| latency.outcomes.total()))).collect::<Vec<_>>())
    };
    let row = |route: &str, count| (Some(route.to_owned()), Some(count));
    assert_eq!(read(everything(RouteFilter::default())).await?, [row("shop/cart", 200), row("shop/pay", 1)]);
    assert_eq!(read(Query { origin: revision("live"), ..everything(RouteFilter::default()) }).await?, [row("shop/cart", 4)], "a call of an app to another service is no route");
    let page = store.read(&Query { limit: Some(NonZero::<u32>::MIN), ..everything(RouteFilter::default()) }, at(3)).await?;
    assert_eq!(page.omitted, NonZero::new(1).map(Omitted::Records));
    let latency = only(page)?.latency.ok_or("requests were measured")?;
    assert_eq!(latency.p95, Some(Estimate { value: 1.5, low: Some(1.0), high: Some(2.0) }), "a session is no slow request");
    Ok(())
}

#[property_test]
fn latencies_are_the_percentiles_of_the_requests_last_reported(
    #[strategy = vec((select(RELEASES.to_vec()), vec((0..120_u64, 1..200_u64, any::<bool>(), select(ROUTES.to_vec())), 1..40)), 1..7)] sent: Vec<(&'static str, Vec<(u64, u64, bool, &'static str)>)>,
) {
    let [before, after] = RELEASES;
    let (each, compared) = block_on(async {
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
    let both = ROUTES.into_iter().map(|route| (Some(route.to_owned()), held(route, after), held(route, before))).filter(|(_, now, then)| now.is_some() || then.is_some());
    prop_assert_eq!(compared.into_iter().map(|row| (row.route, row.latency, row.baseline)).collect::<Vec<_>>(), both.collect::<Vec<_>>());
}

// --- [RELEASES]

#[tokio::test]
async fn two_releases_are_read_by_period_in_the_buckets_of_their_sources() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let resource = |release| [("http.route", "/cart"), ("server.address", "shop"), ("route.target", "app:shop"), ("deployment.id", release)];
    let counted = |second, status, buckets| Counted { second, status: Some(status), buckets, .. };
    let before = [counted(10, 200, [5, 0, 0]), counted(70, 200, [15, 2, 0]), counted(70, 503, [0, 1, 0]), counted(130, 200, [15, 2, 0])];
    store.record(&requests("http.client.request.duration", &resource("before"), 1, &before), at(200), None, &[]).await?;
    let buckets = Buckets { offset: -1, bucket_counts: vec![3, 4, 1] };
    let point = ExponentialHistogramDataPoint { start_time_unix_nano: 65 * SECOND, time_unix_nano: 70 * SECOND, count: 8, positive: Some(buckets), ..ExponentialHistogramDataPoint::default() };
    let data = Some(metric::Data::ExponentialHistogram(ExponentialHistogram { data_points: vec![point], aggregation_temporality: AggregationTemporality::Cumulative.into() }));
    let after = vec![Metric { name: "http.client.request.duration".to_owned(), unit: "s".to_owned(), data, ..Metric::default() }];
    store.record(&metrics(&resource("after"), after), at(200), None, &[]).await?;
    let sampled = traces(&[("service.name", "shop"), ("deployment.id", "after")], vec![request(1, "/cart", 5, false)]);
    store.record(&sampled, at(200), None, &[]).await?;
    let restarts = [(20, 3), (80, 5)].into_iter().flat_map(|(second, count)| {
        let reading = ("container.restarts", "{restart}", Instrument::Counter, Some(number(count)));
        Observation { time: at(second), start: None }.points([], [reading])
    });
    store.record(&metrics(&[("service.name", "shop"), ("deployment.id", "after")], zirbana_telemetry::metrics::metrics(restarts)), at(200), None, &[]).await?;

    let filter = |baseline: &str| ReleaseFilter { baseline: Some(baseline.to_owned()), target: Some("app:shop".to_owned()), ..ReleaseFilter::default() };
    let origin = ServiceIdentity { name: Some("shop".to_owned()), ..revision("after") };
    let query = Query { origin, since: Some(at(10)), ..Query::from(filter("before")) };
    let page = store.read(&query, at(200)).await?;
    let [current, former] = page.records.as_slice() else { return Err(format!("{page:?}").into()) };
    let outcomes = |succeeded, failed| Some(Outcomes { succeeded, failed, .. });
    let periods = |release: &ReleaseStatistics| {
        let periods =
            release.periods.values().map(|period| (period.through, period.traffic.outcomes.known(), period.traffic.latencies.buckets().filter(|(_, requests)| *requests > 0).collect::<Vec<_>>()));
        periods.collect::<Vec<_>>()
    };
    assert_eq!((current.deployment.as_deref(), current.latest, &current.restarts), (Some("after"), Some(at(80)), &BTreeMap::from([(at(70), 2)])));
    assert_eq!(periods(current), [(at(70), outcomes(8, 0), vec![(1.0, 3), (2.0, 4), (4.0, 1)])], "a release counts from its start, and its spans count no request again");
    assert_eq!((former.deployment.as_deref(), former.latest, &former.restarts), (Some("before"), Some(at(130)), &BTreeMap::new()));
    assert_eq!(periods(former), [(at(70), outcomes(12, 1), vec![(1.0, 10), (2.0, 2)]), (at(130), outcomes(0, 0), Vec::new())], "a period without requests is a period");

    let page = store.read(&Query { filter: filter("unknown"), ..query }, at(200)).await?;
    let unread = page.records.last().ok_or("a release nobody read is named")?;
    assert_eq!((unread.deployment.as_deref(), unread.latest, &unread.restarts, unread.periods.len()), (Some("unknown"), None, &BTreeMap::new(), 0));
    Ok(())
}

#[tokio::test]
async fn calls_whose_status_the_proxy_missed_take_it_from_the_spans_of_the_app() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let calls = requests("http.client.request.duration", &[("http.route", "/pay"), ("deployment.id", "live")], 1, &[Counted { second: 2, status: None, buckets: [2, 1, 0], .. }]);
    let spans = traces(&[("deployment.id", "live")], vec![request(1, "/pay", 5, false), request(2, "/pay", 5, true)]);
    for batch in [calls, spans] {
        store.record(&batch, at(3), None, &[]).await?;
    }
    let release = only(store.read(&Query { origin: revision("live"), since: Some(at(1)), ..Query::from(ReleaseFilter::default()) }, at(3)).await?)?;
    let periods = release.periods.iter().map(|(since, period)| (*since, period.through, period.traffic.outcomes.known(), period.traffic.latencies.count()));
    assert_eq!(periods.collect::<Vec<_>>(), [(at(1), at(2), Some(Outcomes { succeeded: 1, failed: 1, .. }), 3)], "the proxy still says how long they took");
    Ok(())
}

#[rstest]
#[case::every_minute(&[30, 90, 150], &[(30, 5, 0), (90, 105, 0), (150, 109, 1)], &[(0, Some([5, 0])), (60, Some([100, 0])), (120, Some([4, 1]))])]
#[case::from_the_judged_minute_on(&[30, 90, 150], &[(90, 105, 0), (150, 110, 0)], &[(0, None), (60, Some([100, 0])), (120, Some([5, 0]))])]
#[case::before_the_judged_minute_and_behind_it(&[30, 90, 150], &[(30, 5, 0), (150, 110, 0)], &[(0, Some([5, 0])), (60, Some([100, 0])), (120, None)])]
#[case::behind_the_judged_minute_alone(&[30, 90, 150], &[(150, 110, 0)], &[(0, None), (60, Some([100, 0])), (120, None)])]
#[case::every_minute_where_the_proxy_missed_one(&[30, 150], &[(30, 5, 0), (90, 102, 3), (150, 106, 4)], &[(0, Some([5, 0])), (120, Some([101, 4]))])]
#[case::not_to_the_end_of_what_the_proxy_missed(&[30, 150], &[(30, 5, 0), (90, 105, 0)], &[(0, Some([5, 0])), (120, None)])]
#[tokio::test]
async fn what_the_proxy_could_not_judge_has_each_call_the_app_was_read_with_once(
    #[case] proxied: &[u64],
    #[case] own: &[(u64, u64, u64)],
    #[case] expected: &[(u64, Option<[u64; 2]>)],
) -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let (proxy, app) = ([("http.route", "/pay"), ("deployment.id", "live")], [("service.name", "shop"), ("deployment.id", "live")]);
    let counted = |second, status, count| Counted { second, status, buckets: [count, 0, 0], .. };
    let answers = [(30, None, 5), (90, None, 5), (90, Some(200), 100), (150, None, 10), (150, Some(200), 100)];
    let passed_on = answers.into_iter().filter(|(second, ..)| proxied.contains(second)).map(|(second, status, count)| counted(second, status, count)).collect::<Vec<_>>();
    let answered = own.iter().flat_map(|&(second, succeeded, failed)| [counted(second, Some(200), succeeded), counted(second, Some(500), failed)]);
    let answered = answered.filter(|sample| sample.buckets != [0; 3]).collect::<Vec<_>>();
    let sent = [requests("http.client.request.duration", &proxy, 1, &passed_on), requests("http.server.request.duration", &app, 1, &answered)];
    for batch in sent {
        store.record(&batch, at(180), None, &[]).await?;
    }
    let page = store.read(&Query { origin: revision("live"), ..everything(ReleaseFilter::default()) }, at(180)).await?;
    let read = page.records.iter().flat_map(|release| &release.periods).map(|(since, period)| (*since, period.traffic.outcomes.known().map(|outcomes| [outcomes.succeeded, outcomes.failed])));
    assert_eq!(read.collect::<Vec<_>>(), expected.iter().map(|&(second, outcomes)| (at(second), outcomes)).collect::<Vec<_>>());
    Ok(())
}

#[test]
fn what_several_stores_know_of_a_release_adds_up() {
    let period = |since, failed: Option<u64>, millis: &[u64]| {
        let outcomes = failed.map_or(Outcomes { unknown: 1, .. }, |failed| Outcomes { succeeded: millis.len() as u64, failed, .. });
        read_period(since, since, outcomes, millis)
    };
    let restarts = |counts: &[(u64, u64)]| counts.iter().map(|&(since, count)| (at(since), count)).collect::<BTreeMap<_, _>>();
    let release = |deployment: &str, latest, periods: Vec<(Timestamp, RequestPeriod)>, counts: &[(u64, u64)]| {
        let (source, periods) = ((!periods.is_empty()).then_some(RequestSource::Proxy), periods.into_iter().collect());
        ReleaseStatistics { deployment: Some(deployment.to_owned()), latest: Some(at(latest)), source, periods, restarts: restarts(counts), ..ReleaseStatistics::default() }
    };
    let entrance = [release("after", 130, vec![period(0, Some(1), &[100]), period(60, Some(0), &[200, 900])], &[]), release("before", 60, vec![period(0, Some(0), &[100])], &[(0, 0), (60, 1)])];
    let machine = [release("before", 90, Vec::new(), &[(60, 2)]), release("after", 140, vec![period(60, Some(2), &[300]), period(120, None, &[400])], &[(120, 3)])];
    let joined = ReleaseStatistics::joined(entrance.into_iter().chain(machine));
    let read = joined.iter().map(|release| {
        (
            release.deployment.as_deref(),
            release.latest,
            release.restarts.clone(),
            release.periods.iter().map(|(since, period)| (*since, period.traffic.outcomes.known(), period.traffic.latencies.count())).collect::<Vec<_>>(),
        )
    });
    let outcomes = |succeeded, failed| Some(Outcomes { succeeded, failed, .. });
    let after = vec![(at(0), outcomes(1, 1), 1), (at(60), outcomes(3, 2), 3), (at(120), None, 1)];
    assert_eq!(read.collect::<Vec<_>>(), [
        (Some("after"), Some(at(140)), restarts(&[(120, 3)]), after),
        (Some("before"), Some(at(90)), restarts(&[(0, 0), (60, 3)]), vec![(at(0), outcomes(1, 0), 1)])
    ]);
}

#[test]
fn requests_that_two_stores_saw_in_two_places_count_once() {
    let part = |deployment: &str, source, outcomes, millis: &[u64]| ReleaseStatistics {
        deployment: Some(deployment.to_owned()),
        source: Some(source),
        periods: BTreeMap::from([read_period(0, 0, outcomes, millis)]),
        ..ReleaseStatistics::default()
    };
    let outcomes = Outcomes { succeeded: 2, failed: 1, .. };
    let parts =
        [part("after", RequestSource::App, outcomes, &[90, 190]), part("before", RequestSource::App, outcomes, &[90]), part("after", RequestSource::Proxy, Outcomes { unknown: 3, .. }, &[100, 200])];
    let joined = ReleaseStatistics::joined(parts);
    let read = joined.iter().map(|release| (release.source, release.periods.values().map(|period| (period.traffic.outcomes, period.traffic.latencies.count())).collect::<Vec<_>>()));
    let expected = [(Some(RequestSource::Proxy), vec![(outcomes, 2)]), (None, Vec::new())];
    assert_eq!(read.collect::<Vec<_>>(), expected, "releases compare by what the proxy saw, and the app states what the proxy missed");
}

#[rstest]
#[case::the_app_was_down(&[(0, 0, Some([0, 1_000])), (1, 1, None)], &[(1, 1, Some([1, 0]))], &[Some([0, 1_000]), Some([1, 0])])]
#[case::the_app_started_behind_the_gap(&[(0, 0, None), (1, 1, None)], &[(1, 1, Some([1, 0]))], &[None, Some([1, 0])])]
#[case::the_next_reading_has_the_calls_of_the_gap(&[(0, 0, None), (1, 1, None), (2, 2, None)], &[(0, 1, Some([3, 1]))], &[Some([0, 0]), Some([3, 1]), None])]
#[case::one_copy_was_read_and_another_later(&[(0, 0, None), (1, 1, None)], &[(0, 0, Some([2, 0])), (0, 1, Some([3, 1]))], &[Some([2, 0]), Some([3, 1])])]
#[case::the_app_restarted_within_the_period(&[(0, 2, None)], &[(0, 0, Some([5, 0])), (2, 2, Some([5, 0]))], &[None])]
fn a_period_the_proxy_missed_has_what_is_known_of_its_calls(#[case] proxy: &[(u64, u64, Option<[u64; 2]>)], #[case] own: &[(u64, u64, Option<[u64; 2]>)], #[case] expected: &[Option<[u64; 2]>]) {
    let part = |source, periods: &[(u64, u64, Option<[u64; 2]>)]| {
        let periods = periods.iter().map(|&(first, minute, counts)| {
            let outcomes = counts.map_or(Outcomes { unknown: 1, .. }, |[succeeded, failed]| Outcomes { succeeded, failed, .. });
            read_period(60 * first, 60 * minute, outcomes, &[])
        });
        ReleaseStatistics { source: Some(source), periods: periods.collect(), ..ReleaseStatistics::default() }
    };
    let read = ReleaseStatistics::joined([part(RequestSource::Proxy, proxy), part(RequestSource::App, own)])
        .into_iter()
        .flat_map(|release| release.periods.into_values())
        .map(|period| period.traffic.outcomes.known().map(|outcomes| [outcomes.succeeded, outcomes.failed]));
    assert_eq!(read.collect::<Vec<_>>(), expected);
}

#[tokio::test]
async fn without_a_deployment_the_periods_have_what_visitors_got_from_every_release() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let proxy = [("service.name", "ingress"), ("http.route", "/cart"), ("server.address", "shop"), ("route.target", "app:shop")];
    let counted = |second, status, count| Counted { second, status: Some(status), buckets: [count, 0, 0], .. };
    store.record(&requests("http.server.request.duration", &proxy, 1, &[counted(30, 200, 6), counted(70, 200, 9), counted(70, 503, 2)]), at(80), None, &[]).await?;
    for release in ["before", "after"] {
        store.record(&ingress(release, 1, &[(30, 200, 3)]), at(80), None, &[]).await?;
        store.record(&requests("http.server.request.duration", &[("service.name", "shop"), ("deployment.id", release)], 1, &[counted(30, 200, 3)]), at(80), None, &[]).await?;
    }
    let origin = ServiceIdentity { name: Some("shop".to_owned()), ..ServiceIdentity::default() };
    let filter = ReleaseFilter { target: Some("app:shop".to_owned()), ..ReleaseFilter::default() };
    let visitors = only(store.read(&Query { origin, since: Some(at(0)), ..Query::from(filter) }, at(80)).await?)?;
    let periods = visitors.periods.iter().map(|(since, period)| (*since, period.traffic.outcomes.known())).collect::<Vec<_>>();
    let outcomes = |succeeded, failed| Some(Outcomes { succeeded, failed, .. });
    assert_eq!((visitors.deployment.as_deref(), visitors.source), (None, Some(RequestSource::Proxy)));
    assert_eq!(periods, [(at(0), outcomes(6, 0)), (at(60), outcomes(3, 2))], "refusals of the proxy itself are among them, and no request counts twice");
    Ok(())
}

#[tokio::test]
async fn releases_without_a_histogram_are_read_from_their_spans() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let spans = vec![request(1, "/cart", 100, false), request(2, "/cart", 300, false), request(3, "/cart", 9_000, true)];
    store.record(&traces(&[("deployment.id", "live")], spans), at(20), None, &[]).await?;
    let release = only(store.read(&Query { origin: revision("live"), since: Some(at(0)), ..Query::from(ReleaseFilter::default()) }, at(20)).await?)?;
    let period = release.periods.values().exactly_one().map_err(|_| "requests of one minute are one period")?;
    let slowest = period.traffic.latencies.quantile(1.0).ok_or("requests were measured")?;
    assert_eq!(period.traffic.outcomes, Outcomes { succeeded: 2, failed: 1, .. });
    let (low, high) = slowest.low.zip(slowest.high).ok_or("both bounds are certain")?;
    assert!(low < 0.3 && 0.3 <= high && high / low < 1.03, "{slowest:?}");
    Ok(())
}

#[tokio::test]
async fn each_copy_shows_its_latest_use_and_one_without_a_reading_is_named() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let copy = |name: &'static str, process: &'static str| [("service.name", "shop"), ("zirbana.process", process), ("container.name", name), ("host.name", "east")];
    let used = |second: u64, modes: [u64; 2]| {
        iter::zip(["user", "system"], modes).flat_map(move |(mode, spent)| {
            let reading = ("container.cpu.time", "s", Instrument::Counter, Some(number(spent)));
            Observation { time: at(second), start: None }.points([KeyValue::new("cpu.mode", mode)], [reading])
        })
    };
    let limit = Observation { time: at(30), start: None }.points([], [("container.cpu.limit", "{cpu}", Instrument::Gauge, Some(number(4)))]);
    let busy = chain!(used(10, [1, 1]), used(20, [2, 1]), used(30, [6, 2]), limit);
    store.record(&metrics(&copy("shop.web.1", "web"), zirbana_telemetry::metrics::metrics(busy)), at(30), None, &[]).await?;
    store.record(&metrics(&copy("shop.mail.1", "mail"), zirbana_telemetry::metrics::metrics(used(30, [9, 9]))), at(30), None, &[]).await?;
    store.record(&logs(&copy("shop.web.2", "web"), vec![line(30, "started")]), at(30), None, &[]).await?;
    let origin = ServiceIdentity { name: Some("shop".to_owned()), process: Some("web".to_owned()), ..ServiceIdentity::default() };
    for (share_of, value, rate) in [(None, 8.0, 0.5), (Some("container.cpu.limit".to_owned()), 2.0, 0.125)] {
        let page = store.read(&Query { origin: origin.clone(), ..everything(CopyFilter { metric: "container.cpu.time".to_owned(), share_of }) }, at(40)).await?;
        let read = page.records.iter().map(|copy| (copy.service.container.as_deref(), copy.reading.map(|sample| (sample.at, sample.age.as_secs(), sample.value, sample.rate)))).collect::<Vec<_>>();
        assert_eq!(read, [(Some("shop.web.1"), Some((at(30), 10, Some(value), Some(rate)))), (Some("shop.web.2"), None)]);
    }
    Ok(())
}

#[rstest]
#[case::of_one_program(&[("server", [(30, 1), (40, 11)])], 11.0, 1.0)]
#[case::of_two_programs_read_at_different_times(&[("server", [(30, 1), (40, 11)]), ("backup", [(25, 2), (35, 7)])], 18.0, 1.5)]
#[tokio::test]
async fn a_container_made_again_under_its_name_shows_its_own_use_alone(#[case] programs: &[(&str, [(u64, u64); 2])], #[case] value: f64, #[case] rate: f64) -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let current = programs.iter().map(|&(program, readings)| ("current", program, readings));
    for (id, program, readings) in chain!([("former", "server", [(10, 100), (20, 160)])], current) {
        let spent = readings.into_iter().flat_map(|(second, spent)| {
            let reading = ("container.cpu.time", "s", Instrument::Counter, Some(number(spent)));
            Observation { time: at(second), start: None }.points([], [reading])
        });
        store.record(&metrics(&[("container.name", "shop.db"), ("container.id", id), ("service.instance.id", program)], zirbana_telemetry::metrics::metrics(spent)), at(40), None, &[]).await?;
    }
    let copy = only(store.read(&everything(CopyFilter { metric: "container.cpu.time".to_owned(), .. }), at(40)).await?)?;
    assert_eq!(copy.reading.map(|sample| (sample.at, sample.value, sample.rate)), Some((at(40), Some(value), Some(rate))));
    Ok(())
}

#[tokio::test]
async fn a_page_after_a_position_has_the_copies_and_releases_something_arrived_for() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let record = async |release: &str, second| {
        let served = requests("http.server.request.duration", &[("container.name", release), ("deployment.id", release)], 1, &[Counted { second, status: Some(200), buckets: [second, 0, 0], .. }]);
        store.record(&served, at(second), None, &[]).await
    };
    let read = async |after| {
        let copies = store.read(&Query { after, ..everything(CopyFilter { metric: "container.cpu.time".to_owned(), .. }) }, at(9)).await?;
        let compared = everything(ReleaseFilter { baseline: Some("before".to_owned()), ..ReleaseFilter::default() });
        let releases = store.read(&Query { origin: revision("after"), after, ..compared }, at(9)).await?;
        let read = [copies.records.into_iter().map(|copy| copy.service.container).collect::<Vec<_>>(), releases.records.into_iter().map(|release| release.deployment).collect()];
        Ok::<_, StoreError>((Some(releases.after), read))
    };
    for release in RELEASES {
        record(release, 2).await?;
    }
    let both = vec![Some("after".to_owned()), Some("before".to_owned())];
    let (position, first) = read(None).await?;
    assert_eq!(first, [both.clone(), both]);
    assert_eq!(read(position).await?, (position, [Vec::new(), Vec::new()]));
    record("before", 3).await?;
    assert_eq!(read(position).await?.1, [vec![Some("before".to_owned())], vec![Some("before".to_owned())]]);
    Ok(())
}

// --- [ERRORS]

#[property_test]
fn exceptions_group_by_kind_beside_every_other_failure(#[strategy = btree_map(1..END, (select(KINDS.to_vec()), 0..5_usize), 1..10)] failures: BTreeMap<u64, (&'static str, usize)>) {
    let read = block_on(async {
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
                store.record(&batch, at(END), Some(Uuid::now_v7()), &[]).await?;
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
    let page = block_on(async {
        let store = empty_store().await?;
        for batch in batches.into_values() {
            for _ in 0..2 {
                store.record(&traces(&[], batch.clone()), at(END), Some(Uuid::now_v7()), &[]).await?;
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
    let found = only(store.read(&Query::from(TraceFilter { trace: Some(trace) }), much_later).await?)?;
    let spans = found.spans.iter().map(|span| {
        let events = span
            .events
            .iter()
            .map(|event| (event.service.name.as_deref(), event.body.as_ref().and_then(serde_json::Value::as_str), event.exception.as_ref().and_then(|thrown| thrown.frame.as_deref())))
            .collect::<Vec<_>>();
        (span.depth, span.service.name.as_deref(), span.failed, events)
    });
    let events = vec![(Some("pay"), None, Some("at pay (cart.ts:12:3)")), (Some("mail"), Some("refunded"), None)];
    assert_eq!(spans.collect::<Vec<_>>(), [(0, Some("shop"), true, Vec::new()), (1, Some("pay"), true, events)]);
    assert_eq!(found.events.iter().map(|event| event.body.as_ref().and_then(serde_json::Value::as_str)).collect::<Vec<_>>(), [Some("queued")]);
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
#[case::opentelemetry_error_of_the_highest_degree(r#"{"severity_number":20,"body":"declined","trace_id":"07070707070707070707070707070707"}"#, SeverityNumber::Error, "declined", None)]
#[case::opentelemetry_information_of_a_higher_degree(r#"{"severity_number":10,"body":"declined","trace_id":"07070707070707070707070707070707"}"#, SeverityNumber::Info, "declined", None)]
fn a_structured_line_keeps_the_severity_trace_and_exception_it_states(#[case] output: &str, #[case] severity: SeverityNumber, #[case] body: &str, #[case] exception: Option<&str>) {
    let record = output_record(at(1), OutputStream::Stdout, output);
    let LogRecord { trace_id, attributes, .. } = &record;
    assert_eq!((record.severity_number(), &record.body, trace_id, text(attributes, "exception.type")), (severity, &line(1, body).body, &vec![7; 16], exception), "{output}");
}

#[rstest]
#[case::plain("GET /cart 200", SeverityNumber::Unspecified)]
#[case::cut_json(r#"{"level":50,"msg":"#, SeverityNumber::Unspecified)]
#[case::uvicorn("INFO:     Started server process [1]", SeverityNumber::Info)]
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
        printed.enumerate().map(|(position, (stream, text))| JournalEntry { position: Some(position.to_string()), record: Some((ServiceIdentity::default(), output_record(at(1), stream, text))) });
    store.follow_journal::<Failure>("journal", stream::iter(entries.map(Ok)), &[]).await?;
    let failures = store.read(&everything(ErrorFilter::default()), at(2)).await?.records;
    let failures = failures.iter().map(|ErrorGroup { exception, log_records, .. }| (exception.kind.as_deref(), exception.message.as_deref(), exception.frame.as_deref(), *log_records));
    assert_eq!(failures.collect::<Vec<_>>(), [(Some(kind), Some("card"), Some(frame), 1)]);
    Ok(())
}

#[tokio::test]
async fn a_line_without_a_level_is_a_failure_on_standard_error_alone() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let printed = [(OutputStream::Stderr, "declined"), (OutputStream::Stdout, "paid"), (OutputStream::Stderr, "INFO: started")];
    let entries = printed.map(|(stream, text)| JournalEntry { position: None, record: Some((ServiceIdentity::default(), output_record(at(1), stream, text))) });
    store.record_journal("journal", &entries, at(1), &[]).await?;
    let failures = store.read(&everything(ErrorFilter::default()), at(2)).await?.records;
    assert_eq!(failures.into_iter().map(|group| (group.exception.message, group.severity)).collect::<Vec<_>>(), [(Some("declined".to_owned()), Some(17))]);
    Ok(())
}

#[tokio::test]
async fn an_event_is_found_by_its_name_and_attributes() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let long = "x".repeat(500);
    let event = |name: &str, rule: &str| LogRecord { event_name: name.to_owned(), attributes: attributes(&[("rule", rule), ("evidence", &long)]), ..line(1, "changed") };
    store.record(&logs(&[], vec![event("alert.fired", "disk"), event("alert.fired", "load"), event("alert.cleared", "disk")]), at(2), None, &[]).await?;
    store.record(&logs(&[], vec![event("", "disk")]), at(2), None, &[]).await?;
    let found = async |attributes: &[(&str, &str)]| {
        let attributes = attributes.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect();
        let query = everything(BatchFilter { event: Some("alert.fired".to_owned()), attributes, ..BatchFilter::default() });
        let page = store.read(&query, at(2)).await?;
        Ok::<_, StoreError>(page.log_records().filter_map(|(_, record)| text(&record.attributes, "rule").map(str::to_owned)).collect::<Vec<_>>())
    };
    assert_eq!(found(&[]).await?, ["disk", "load"]);
    assert_eq!(found(&[("rule", "disk"), ("evidence", &long)]).await?, ["disk"], "text too long for the index is compared as well");
    assert_eq!(found(&[("rule", "disk"), ("evidence", "none")]).await?, Vec::<String>::new());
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
    store.apply_retention([(Signal::Logs, Retention { age: Duration::from_secs(12), .. })], now).await?;
    let window = async |time| store.read(&Query { since: Some(time), until: Some(time), ..Query::from(BatchFilter::default()) }, now).await;
    let original = window(first).await?;
    let retry = window(repeated).await?;
    let found = original.log_records().map(|(_, log)| log).collect::<Vec<_>>();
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
    let read = block_on(async {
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
            names.extend(page.log_records().map(|(_, record)| record.event_name.clone()));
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
