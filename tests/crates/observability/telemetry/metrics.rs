use jiff::Timestamp;
use opentelemetry_proto::tonic::common::v1::AnyValue;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value as Number;
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, Histogram, HistogramDataPoint, Metric, Sum, metric};
use rstest::rstest;
use zirbana_telemetry::metrics::{Instrument, Point, Series, number, points};
use zirbana_telemetry::storage::{Query, QueryKind};

use crate::fixtures::{Failure, SECOND, at, attributes, history, logs, metrics};

// --- [FIXTURES] ------------------------------------------------------------------------

const fn series(name: &'static str, instrument: Instrument, time: Timestamp) -> Series { Series { time, start: None, name, unit: "{job}", instrument } }

async fn printed(kind: QueryKind, batch: &zirbana_telemetry::Batch) -> Result<String, Failure> {
    let (_folder, store) = history()?;
    store.record(batch, at(2), None, &[]).await?;
    let query = Query { since: Some(Timestamp::UNIX_EPOCH), ..Query::default() };
    Ok(store.search(kind, &query, at(2)).await?.to_string())
}

// --- [BUILDING] ------------------------------------------------------------------------

#[test]
fn readings_of_one_name_are_one_metric_wherever_they_stand() {
    let (done, waiting) = (series("jobs.done", Instrument::Counter, at(1)), series("jobs.waiting", Instrument::UpDownCounter, at(1)));
    let held = zirbana_telemetry::metrics::metrics([done.point(number(1), []), waiting.point(number(2), []), done.point(number(3), [])]);
    assert_eq!(held.iter().map(|metric| (metric.name.as_str(), points(metric).count())).collect::<Vec<_>>(), [("jobs.done", 2), ("jobs.waiting", 1)]);
}

#[test]
fn a_state_that_was_left_reads_zero_and_an_unknown_one_is_kept() {
    let states = |held: &'static str| {
        let sent = series("link", Instrument::UpDownCounter, at(1)).states("state", &["down", "up"], [held]);
        sent.map(|(_, point)| (point.attributes, point.value)).collect::<Vec<_>>()
    };
    let state = |name, count| (attributes(&[("state", name)]), Some(Number::AsInt(count)));
    assert_eq!(states("down"), [state("down", 1), state("up", 0)], "a link that went down leaves no `up` at one");
    assert_eq!(states("lost"), [state("down", 0), state("lost", 1), state("up", 0)]);
}

// --- [READING] -------------------------------------------------------------------------

#[test]
fn a_point_states_when_its_counting_began() {
    let begun = Series { start: Some(at(3)), ..series("jobs", Instrument::Counter, at(5)) };
    let held = zirbana_telemetry::metrics::metrics([begun.point(number(7), []), Series { start: None, ..begun }.point(number(7), [])]);
    let starts = held.iter().flat_map(points).map(|point| point.start_time_unix_nano).collect::<Vec<_>>();
    assert_eq!(starts, [3 * SECOND, 0], "zero stands for a start nobody stated");
}

#[rstest]
#[case::counted_since_the_start(AggregationTemporality::Cumulative, true, Instrument::Counter)]
#[case::counted_up_and_down(AggregationTemporality::Cumulative, false, Instrument::UpDownCounter)]
#[case::counted_since_the_last_report(AggregationTemporality::Delta, true, Instrument::Delta)]
#[case::changed_since_the_last_report(AggregationTemporality::Delta, false, Instrument::UpDownDelta)]
#[case::counted_since_an_unstated_time(AggregationTemporality::Unspecified, true, Instrument::Gauge)]
fn a_sum_keeps_its_direction_and_claims_no_period_its_sender_left_out(#[case] temporality: AggregationTemporality, #[case] is_monotonic: bool, #[case] expected: Instrument) {
    let (_, point) = series("jobs", Instrument::Counter, at(1)).point(number(4), []);
    let sum = Sum { data_points: vec![point], aggregation_temporality: temporality.into(), is_monotonic };
    let metric = Metric { name: "jobs".to_owned(), data: Some(metric::Data::Sum(sum)), ..Metric::default() };
    let read = points(&metric).flat_map(Point::readings).map(|reading| (reading.instrument, reading.value)).collect::<Vec<_>>();
    assert_eq!(read, [(expected, Some(4.0))]);
}

// --- [TEXT] ----------------------------------------------------------------------------

#[tokio::test]
async fn a_printed_reading_names_its_service_labels_and_unit() -> Result<(), Failure> {
    let histogram = Histogram {
        data_points: vec![HistogramDataPoint { time_unix_nano: SECOND, count: 4, sum: Some(2.5), attributes: attributes(&[("queue", "mail")]), ..HistogramDataPoint::default() }],
        aggregation_temporality: AggregationTemporality::Cumulative.into(),
    };
    let wait = Metric { name: "wait".to_owned(), unit: "s".to_owned(), data: Some(metric::Data::Histogram(histogram)), ..Metric::default() };
    let text = printed(QueryKind::Batches, &metrics(&[("service.name", "shop")], vec![wait])).await?;
    assert!(text.contains("shop · wait_count queue=\"mail\" · 4\n"), "{text}");
    assert!(text.contains("shop · wait_sum queue=\"mail\" · 2.5 s\n"), "{text}");
    Ok(())
}

#[tokio::test]
async fn a_printed_log_names_its_severity_without_a_text_for_it_and_stays_on_one_line() -> Result<(), Failure> {
    let body = Some(AnyValue { value: Some(Value::StringValue("first\nsecond".to_owned())) });
    let log = LogRecord { time_unix_nano: SECOND, severity_number: 17, body, attributes: attributes(&[("release", "r7")]), ..LogRecord::default() };
    let text = printed(QueryKind::Batches, &logs(&[("service.name", "shop")], vec![log])).await?;
    assert!(text.contains(r#"shop · ERROR · "first\nsecond" release="r7""#), "{text}");
    Ok(())
}
