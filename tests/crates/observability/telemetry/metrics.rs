use jiff::Timestamp;
use opentelemetry_proto::tonic::common::v1::AnyValue;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value as Number;
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, Metric, Sum, metric};
use rstest::rstest;
use zirbana_telemetry::metrics::{Instrument, Point, Series, number, points};
use zirbana_telemetry::storage::{Query, QueryKind};

use crate::fixtures::{Failure, SECOND, at, attributes, gauge, history, logs};

// --- [FIXTURES] ------------------------------------------------------------------------

const fn series(name: &'static str, instrument: Instrument, time: Timestamp) -> Series { Series { time, start: None, name, unit: "{job}", instrument } }

// --- [BUILDING] ------------------------------------------------------------------------

#[test]
fn readings_of_one_name_are_one_metric_and_state_when_their_counting_began() {
    let (done, waiting) = (series("jobs.done", Instrument::Counter, at(5)), series("jobs.waiting", Instrument::UpDownCounter, at(5)));
    let begun = |start| Series { start: Some(at(start)), ..done }.point(number(1), []);
    let held = zirbana_telemetry::metrics::metrics([begun(3), waiting.point(number(2), []), done.point(number(3), []), begun(9)]);
    let starts = held.iter().map(|metric| (metric.name.as_str(), points(metric).map(|point| point.start_time_unix_nano).collect::<Vec<_>>())).collect::<Vec<_>>();
    assert_eq!(starts, [("jobs.done", vec![3 * SECOND, 0, 0]), ("jobs.waiting", vec![0])], "zero stands for a start that nobody stated, or that lies after the reading");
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
async fn a_printed_record_names_its_service_and_unit_and_stays_on_one_line() -> Result<(), Failure> {
    let (_folder, store) = history()?;
    let body = Some(AnyValue { value: Some(Value::StringValue("first\nsecond".to_owned())) });
    let log = LogRecord { time_unix_nano: SECOND, severity_number: 17, body, attributes: attributes(&[("release", "r7")]), ..LogRecord::default() };
    for batch in [gauge(&[("service.name", "shop")]), logs(&[("service.name", "shop")], vec![log])] {
        store.record(&batch, at(2), None, &[]).await?;
    }
    let text = store.search(QueryKind::Batches, &Query { since: Some(Timestamp::UNIX_EPOCH), ..Query::default() }, at(2)).await?.to_string();
    for stated in ["shop · jobs · 3 job\n", r#"shop · ERROR · "first\nsecond" release="r7""#] {
        assert!(text.contains(stated), "{stated} in {text}");
    }
    Ok(())
}
