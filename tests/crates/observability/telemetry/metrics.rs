use std::collections::BTreeSet;

use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, Histogram, HistogramDataPoint, Metric, Sum, metric};
use opentelemetry_proto::tonic::trace::v1::status::StatusCode;
use opentelemetry_proto::tonic::trace::v1::{Span, Status};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;
use proptest::{option, property_test};
use rstest::rstest;
use zirbana_telemetry::Batch;
use zirbana_telemetry::metrics::{Instrument, Point, Series, number, points};
use zirbana_telemetry::storage::{Query, QueryKind};

use crate::fixtures::{Failure, INSTRUMENTS, SECOND, at, attributes, history, line, logs, metrics, request, traces};

// --- [FIXTURES] ------------------------------------------------------------------------

const SHOP: [(&str, &str); 1] = [("service.name", "shop")];

fn waited() -> Batch {
    let point = HistogramDataPoint { attributes: attributes(&[("queue", "mail")]), time_unix_nano: SECOND, count: 4, sum: Some(2.5), ..HistogramDataPoint::default() };
    let histogram = Histogram { data_points: vec![point], aggregation_temporality: AggregationTemporality::Cumulative.into() };
    metrics(&SHOP, vec![Metric { name: "wait".to_owned(), unit: "s".to_owned(), data: Some(metric::Data::Histogram(histogram)), ..Metric::default() }])
}

fn refused() -> Batch { logs(&SHOP, vec![LogRecord { severity_number: 17, attributes: attributes(&[("release", "r7")]), ..line(1, "first\nsecond") }]) }

fn late() -> Batch { traces(&SHOP, vec![Span { status: Some(Status { message: "late".to_owned(), code: StatusCode::Error.into() }), ..request(0, "/cart", 40, true) }]) }

// --- [POINTS] --------------------------------------------------------------------------

#[property_test]
fn points_read_back_as_stated_under_one_metric_for_each_name(
    #[strategy = vec((select(vec!["done", "waiting"]), select(INSTRUMENTS.to_vec()), option::of(0..9_u64), 1..9_u64, 0..100_u32), 0..12)] sent: Vec<(&'static str, Instrument, Option<u64>, u64, u32)>,
) {
    let stated = sent.iter().map(|&(name, instrument, start, time, value)| Series { time: at(time), start: start.map(at), name, unit: "{job}", instrument }.point(number(value.into()), []));
    let held = zirbana_telemetry::metrics::metrics(stated);
    prop_assert_eq!(held.len(), sent.iter().map(|&(name, instrument, ..)| (name, instrument)).collect::<BTreeSet<_>>().len());
    let read = held.iter().flat_map(points).flat_map(Point::readings);
    let read = read.map(|reading| (reading.name.into_owned(), reading.instrument, reading.point.start_time_unix_nano, reading.point.time_unix_nano, reading.value));
    let expected = sent
        .into_iter()
        .sorted_by_key(|&(name, instrument, ..)| (name, instrument))
        .map(|(name, instrument, start, time, value)| (name.to_owned(), instrument, start.filter(|start| *start <= time).unwrap_or(0) * SECOND, time * SECOND, Some(f64::from(value))));
    prop_assert_eq!(read.sorted_by_key(|(name, instrument, ..)| (name.clone(), *instrument)).collect::<Vec<_>>(), expected.collect::<Vec<_>>());
}

#[rstest]
#[case::counted_since_the_start(AggregationTemporality::Cumulative, true, Instrument::Counter)]
#[case::counted_up_and_down(AggregationTemporality::Cumulative, false, Instrument::UpDownCounter)]
#[case::counted_since_the_last_report(AggregationTemporality::Delta, true, Instrument::Delta)]
#[case::changed_since_the_last_report(AggregationTemporality::Delta, false, Instrument::UpDownDelta)]
#[case::counted_since_an_unstated_time(AggregationTemporality::Unspecified, true, Instrument::Gauge)]
fn a_sum_keeps_its_direction_and_claims_no_period_its_sender_left_out(#[case] temporality: AggregationTemporality, #[case] is_monotonic: bool, #[case] expected: Instrument) {
    let (_, point) = Series { time: at(1), start: None, name: "jobs", unit: "", instrument: expected }.point(number(4), []);
    let metric = Metric { data: Some(metric::Data::Sum(Sum { data_points: vec![point], aggregation_temporality: temporality.into(), is_monotonic })), ..Metric::default() };
    assert_eq!(points(&metric).flat_map(Point::readings).map(|reading| (reading.instrument, reading.value)).collect::<Vec<_>>(), [(expected, Some(4.0))]);
}

#[rstest]
#[case::left("down", &[("down", 1), ("up", 0)])]
#[case::unknown("lost", &[("down", 0), ("lost", 1), ("up", 0)])]
fn every_known_state_is_sent_beside_the_one_held(#[case] held: &str, #[case] expected: &[(&str, i64)]) {
    let link = Series { time: at(1), start: None, name: "link", unit: "", instrument: Instrument::UpDownCounter };
    let sent = link.states("state", &["down", "up"], [held]).map(|(_, point)| (point.attributes, point.value)).collect::<Vec<_>>();
    assert_eq!(sent, expected.iter().map(|(state, count)| (attributes(&[("state", *state)]), Some(Value::AsInt(*count)))).collect::<Vec<_>>());
}

// --- [TEXT] ----------------------------------------------------------------------------

#[rstest]
#[case::reading(QueryKind::Batches, waited(), r#"    1970-01-01T00:00:01Z · shop · wait_sum queue="mail" · 2.5 s"#)]
#[case::log_of_two_lines(QueryKind::Batches, refused(), r#"    1970-01-01T00:00:01Z · shop · ERROR · "first\nsecond" release="r7""#)]
#[case::span(QueryKind::Batches, late(), r#"    1970-01-01T00:00:01Z · shop · GET /cart · 40ms · failed · "late" · trace 00000000000000000000000000000001"#)]
#[case::error_log(QueryKind::Errors, refused(), r#"  1970-01-01T00:00:01Z · ERROR · "first\nsecond" · shop"#)]
#[case::failed_span(QueryKind::Errors, late(), r#"  1970-01-01T00:00:01.04Z · failed · GET /cart · "late" · shop · trace 00000000000000000000000000000001"#)]
#[case::route(QueryKind::Services, late(), "  shop http GET /cart · 1 of 1 requests failed · p50 40ms, p95 40ms, p99 40ms")]
#[tokio::test]
async fn a_printed_record_states_what_it_holds_on_one_line(#[case] kind: QueryKind, #[case] batch: Batch, #[case] expected: &str) -> Result<(), Failure> {
    let (_folder, store) = history()?;
    store.record(&batch, at(2), None, &[]).await?;
    let text = store.search(kind, &Query { since: Some(Timestamp::UNIX_EPOCH), ..Query::default() }, at(2)).await?.to_string();
    assert!(text.lines().any(|held| held == expected), "{text}");
    Ok(())
}
