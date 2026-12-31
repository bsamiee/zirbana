use itertools::chain;
use jiff::SignedDuration;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::{MESSAGING_CONSUMER_GROUP_NAME, MESSAGING_DESTINATION_NAME};
use zirbana_telemetry::metrics::{Instrument, Observation, metrics, number};

use super::statistics::Statistics;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Statistics {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let observation = Observation { time: self.at, start: None };
        let count = |name, unit, value| (name, unit, Instrument::Gauge, Some(number(value)));
        let oldest = |name, waiting: u64, age: Option<SignedDuration>| {
            let age = age.or_else(|| (waiting == 0).then_some(SignedDuration::ZERO));
            (name, "s", Instrument::Gauge, age.map(|age| Value::AsDouble(age.as_secs_f64())))
        };
        let destination = |name: &str| KeyValue::new(MESSAGING_DESTINATION_NAME, name.to_owned());
        let slots = |queue: &str, group: Option<&str>| {
            let workers = self.workers.iter().filter(|worker| worker.queue == queue && worker.group.as_deref() == group);
            workers.fold((0, 0), |(workers, slots), worker| (workers + 1, slots + u64::from(worker.slots)))
        };
        let queues = self.queues.iter().flat_map(|queue| {
            let (workers, slots) = slots(&queue.name, None);
            observation.points([destination(&queue.name)], [
                count("queue.jobs.ready", "{job}", queue.ready),
                count("queue.jobs.delayed", "{job}", queue.delayed),
                count("queue.jobs.leased", "{job}", queue.leased),
                count("queue.jobs.suspended", "{job}", queue.suspended),
                count("queue.jobs.dead", "{job}", queue.dead),
                count("queue.workers", "{worker}", workers),
                count("queue.worker.slots", "{job}", slots),
                count("queue.paused", "1", queue.paused.into()),
                count("queue.retired", "1", queue.retired.into()),
                oldest("queue.jobs.oldest_ready", queue.ready, queue.oldest_ready),
            ])
        });
        let streams = self.streams.iter().flat_map(|stream| observation.points([destination(&stream.name)], [count("stream.pending", "{message}", stream.pending)]));
        let groups = self.consumer_groups.iter().flat_map(|group| {
            let (workers, slots) = slots(&group.stream, Some(&group.name));
            observation.points([destination(&group.stream), KeyValue::new(MESSAGING_CONSUMER_GROUP_NAME, group.name.clone())], [
                count("stream.consumer.lag", "{message}", group.lag),
                count("stream.consumer.dropped", "{message}", group.dropped),
                count("stream.consumer.leased", "{message}", group.leased),
                count("stream.consumer.dead", "{message}", group.dead),
                count("stream.consumer.workers", "{worker}", workers),
                count("stream.consumer.worker.slots", "{message}", slots),
            ])
        });
        let outboxes = self.outboxes.iter().flat_map(|outbox| {
            observation.points([destination(&outbox.queue)], [
                count("queue.outbox.pending", "{job}", outbox.pending),
                count("queue.outbox.conflicts", "{job}", outbox.conflicts),
                oldest("queue.outbox.oldest_pending", outbox.pending, outbox.oldest_pending),
            ])
        });
        metrics(chain!(queues, streams, groups, outboxes)).into_iter()
    }
}
