use std::collections::BTreeMap;

use jiff::SignedDuration;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use zirbana_jobs::postgres::{GroupStatistics, OutboxStatistics, QueueStatistics, Statistics, WorkerStatistics};
use zirbana_telemetry::metrics::{Point, points};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn readings(statistics: &Statistics) -> BTreeMap<(String, String), f64> {
    let metrics = statistics.metrics();
    let readings = metrics.iter().flat_map(points).flat_map(Point::readings).filter_map(|reading| {
        let names = ["messaging.destination.name", "messaging.consumer.group.name"].into_iter().filter_map(|key| {
            let attribute = reading.point.attributes.iter().find(|attribute| attribute.key == key)?;
            if let Value::StringValue(name) = attribute.value.as_ref()?.value.as_ref()? { Some(name.as_str()) } else { None }
        });
        Some(((reading.name.to_string(), names.collect::<Vec<_>>().join("/")), reading.value?))
    });
    readings.collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn metrics_count_workers_by_what_they_read_and_give_no_age_that_is_unknown() {
    let worker = |queue: &str, group: Option<&str>, slots| WorkerStatistics { queue: queue.to_owned(), group: group.map(str::to_owned), slots, ..WorkerStatistics::default() };
    let queue = |name: &str, ready, oldest_ready| QueueStatistics { name: name.to_owned(), ready, oldest_ready, ..QueueStatistics::default() };
    let readings = readings(&Statistics {
        queues: vec![queue("orders", 2, Some(SignedDuration::from_millis(3_500))), queue("idle", 0, None)],
        consumer_groups: vec![GroupStatistics { stream: "events".to_owned(), name: "mail".to_owned(), ..GroupStatistics::default() }],
        outboxes: vec![OutboxStatistics { queue: "receipts".to_owned(), pending: 1, ..OutboxStatistics::default() }],
        workers: vec![worker("orders", None, 4), worker("orders", None, 2), worker("events", Some("mail"), 8), worker("events", Some("audit"), 1)],
        ..Statistics::default()
    });
    let expected = [
        ("queue.workers", "orders", Some(2.0)),
        ("queue.worker.slots", "orders", Some(6.0)),
        ("queue.workers", "idle", Some(0.0)),
        ("stream.consumer.workers", "events/mail", Some(1.0)),
        ("stream.consumer.worker.slots", "events/mail", Some(8.0)),
        ("queue.jobs.oldest_ready", "orders", Some(3.5)),
        ("queue.jobs.oldest_ready", "idle", Some(0.0)),
        ("queue.outbox.pending", "receipts", Some(1.0)),
        ("queue.outbox.oldest_pending", "receipts", None),
    ];
    let found = expected.map(|(name, subject, _)| (name, subject, readings.get(&(name.to_owned(), subject.to_owned())).copied()));
    assert_eq!(found, expected);
}
