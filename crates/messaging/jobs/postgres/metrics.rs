use itertools::chain;
use jiff::SignedDuration;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_semantic_conventions::attribute::{MESSAGING_CONSUMER_GROUP_NAME, MESSAGING_DESTINATION_NAME};
use zirbana_telemetry::metrics::{Instrument::Gauge, metrics, with_attributes};

use super::statistics::Statistics;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Statistics {
    pub fn metrics(&self) -> Vec<Metric> {
        let oldest = |name: &'static str, waiting: u64, age: Option<SignedDuration>| {
            let age = age.or_else(|| (waiting == 0).then_some(SignedDuration::ZERO));
            Gauge.double(name, "s", age.map(|age| age.as_secs_f64()))
        };
        let slots = |queue: &str, group: Option<&str>| {
            let workers = self.workers.iter().filter(|worker| worker.queue == queue && worker.group.as_deref() == group);
            workers.fold((0_u64, 0), |(workers, slots), worker| (workers + 1, slots + u64::from(worker.slots)))
        };
        let queues = self.queues.iter().flat_map(|queue| {
            let (workers, slots) = slots(&queue.name, None);
            with_attributes([(MESSAGING_DESTINATION_NAME, queue.name.as_str())], [
                Gauge.integer("queue.jobs.ready", "{job}", queue.ready),
                Gauge.integer("queue.jobs.delayed", "{job}", queue.delayed),
                Gauge.integer("queue.jobs.leased", "{job}", queue.leased),
                Gauge.integer("queue.jobs.suspended", "{job}", queue.suspended),
                Gauge.integer("queue.jobs.dead", "{job}", queue.dead),
                Gauge.integer("queue.workers", "{worker}", workers),
                Gauge.integer("queue.worker.slots", "{job}", slots),
                Gauge.integer("queue.paused", "1", u64::from(queue.paused)),
                Gauge.integer("queue.retired", "1", u64::from(queue.retired)),
                oldest("queue.jobs.oldest_ready", queue.ready, queue.oldest_ready),
            ])
        });
        let streams = self.streams.iter().flat_map(|stream| with_attributes([(MESSAGING_DESTINATION_NAME, stream.name.as_str())], [Gauge.integer("stream.pending", "{message}", stream.pending)]));
        let groups = self.consumer_groups.iter().flat_map(|group| {
            let (workers, slots) = slots(&group.stream, Some(&group.name));
            with_attributes([(MESSAGING_DESTINATION_NAME, group.stream.as_str()), (MESSAGING_CONSUMER_GROUP_NAME, group.name.as_str())], [
                Gauge.integer("stream.consumer.lag", "{message}", group.lag),
                Gauge.integer("stream.consumer.dropped", "{message}", group.dropped),
                Gauge.integer("stream.consumer.leased", "{message}", group.leased),
                Gauge.integer("stream.consumer.dead", "{message}", group.dead),
                Gauge.integer("stream.consumer.workers", "{worker}", workers),
                Gauge.integer("stream.consumer.worker.slots", "{message}", slots),
            ])
        });
        let outboxes = self.outboxes.iter().flat_map(|outbox| {
            with_attributes([(MESSAGING_DESTINATION_NAME, outbox.queue.as_str())], [
                Gauge.integer("queue.outbox.pending", "{job}", outbox.pending),
                Gauge.integer("queue.outbox.conflicts", "{job}", outbox.conflicts),
                oldest("queue.outbox.oldest_pending", outbox.pending, outbox.oldest_pending),
            ])
        });
        metrics(self.at, None, chain!(queues, streams, groups, outboxes))
    }
}
