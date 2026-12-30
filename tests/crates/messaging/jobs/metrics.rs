use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use uuid::Uuid;
use zirbana_jobs::postgres::{GroupStatistics, OutboxStatistics, QueueStatistics, Statistics, StreamStatistics, WorkerStatistics};
use zirbana_telemetry::metrics::{Point, points};

// --- [FIXTURES] ------------------------------------------------------------------------

fn readings(statistics: &Statistics) -> BTreeMap<(String, String), f64> {
    let metrics = statistics.metrics().collect::<Vec<_>>();
    let readings = metrics.iter().flat_map(points).flat_map(Point::readings).filter_map(|reading| {
        let names = reading.point.attributes.iter().filter_map(|attribute| match attribute.value.as_ref()?.value.as_ref()? {
            Value::StringValue(name) => Some(name.as_str()),
            _ => None,
        });
        Some(((reading.name.to_string(), names.collect::<Vec<_>>().join("/")), reading.value?))
    });
    readings.collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn metrics_count_workers_by_what_they_read_and_give_no_age_that_is_unknown() {
    let worker = |queue: &str, group: Option<&str>, slots| WorkerStatistics {
        id: Uuid::nil(),
        queue: queue.to_owned(),
        group: group.map(str::to_owned),
        origin: None,
        replica: None,
        version: None,
        slots,
        settled: 0,
        handled: SignedDuration::ZERO,
        handling: Vec::new(),
        settling: Vec::new(),
        is_leasing: true,
        is_leaving: false,
        drain: None,
    };
    let queue = |name: &str, ready, oldest_ready| QueueStatistics { name: name.to_owned(), ready, delayed: 5, leased: 1, suspended: 0, paused: false, retired: false, dead: 0, oldest_ready };
    let group = GroupStatistics { stream: "events".to_owned(), name: "mail".to_owned(), position: 9, oldest_unfinished: None, blocked: false, lag: 7, dropped: 0, leased: 0, paused: false, dead: 0 };
    let statistics = Statistics {
        at: Timestamp::UNIX_EPOCH,
        runs_schedules: true,
        queues: vec![queue("orders", 2, Some(SignedDuration::from_millis(3_500))), queue("idle", 0, None)],
        streams: vec![StreamStatistics { name: "events".to_owned(), paused: false, retired: false, next_position: 16, partition_size: 10, pending: 4 }],
        consumer_groups: vec![group],
        outboxes: vec![OutboxStatistics { queue: "receipts".to_owned(), destination: Some("mail".to_owned()), is_relayed: true, pending: 1, conflicts: 0, oldest_pending: None }],
        workers: vec![worker("orders", None, 4), worker("orders", None, 2), worker("events", Some("mail"), 8), worker("events", Some("audit"), 1)],
    };
    let readings = readings(&statistics);
    let expected = [
        ("queue.workers", "orders", Some(2.0)),
        ("queue.worker.slots", "orders", Some(6.0)),
        ("queue.workers", "idle", Some(0.0)),
        ("queue.jobs.oldest_ready", "orders", Some(3.5)),
        ("queue.jobs.oldest_ready", "idle", Some(0.0)),
        ("stream.pending", "events", Some(4.0)),
        ("stream.consumer.lag", "events/mail", Some(7.0)),
        ("stream.consumer.workers", "events/mail", Some(1.0)),
        ("stream.consumer.worker.slots", "events/mail", Some(8.0)),
        ("queue.outbox.pending", "receipts", Some(1.0)),
        ("queue.outbox.oldest_pending", "receipts", None),
    ];
    let found = expected.map(|(name, subject, _)| (name, subject, readings.get(&(name.to_owned(), subject.to_owned())).copied()));
    assert_eq!(found, expected);
}
