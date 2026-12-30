use itertools::chain;
use jiff::SignedDuration;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::{MESSAGING_CONSUMER_GROUP_NAME, MESSAGING_DESTINATION_NAME};
use zirbana_telemetry::metrics::{Instrument, Series, metrics, number};

use super::statistics::Statistics;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Statistics {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let reading = |name, unit, value| Some((Series { time: self.at, start: None, name, unit, instrument: Instrument::Gauge }, value));
        let count = |name, unit, value| reading(name, unit, number(value));
        let oldest = |name, waiting: u64, age: Option<SignedDuration>| {
            let age = age.or_else(|| (waiting == 0).then_some(SignedDuration::ZERO))?;
            reading(name, "s", Value::AsDouble(age.as_secs_f64()))
        };
        let destination = |name: &str| KeyValue::new(MESSAGING_DESTINATION_NAME, name.to_owned());
        let slots = |queue: &str, group: Option<&str>| {
            let workers = self.workers.iter().filter(|worker| worker.queue == queue && worker.group.as_deref() == group);
            workers.fold((0, 0), |(workers, slots), worker| (workers + 1, slots + u64::from(worker.slots)))
        };
        let queues = self.queues.iter().flat_map(|queue| {
            let (workers, slots) = slots(&queue.name, None);
            let readings = [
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
            ];
            readings.into_iter().flatten().map(|(series, value)| series.point(value, [destination(&queue.name)]))
        });
        let streams = self.streams.iter().filter_map(|stream| {
            let pending = count("stream.pending", "{message}", stream.pending);
            pending.map(|(series, value)| series.point(value, [destination(&stream.name)]))
        });
        let groups = self.consumer_groups.iter().flat_map(|group| {
            let (workers, slots) = slots(&group.stream, Some(&group.name));
            let readings = [
                count("stream.consumer.lag", "{message}", group.lag),
                count("stream.consumer.dropped", "{message}", group.dropped),
                count("stream.consumer.leased", "{message}", group.leased),
                count("stream.consumer.dead", "{message}", group.dead),
                count("stream.consumer.workers", "{worker}", workers),
                count("stream.consumer.worker.slots", "{message}", slots),
            ];
            readings.into_iter().flatten().map(|(series, value)| series.point(value, [destination(&group.stream), KeyValue::new(MESSAGING_CONSUMER_GROUP_NAME, group.name.clone())]))
        });
        let outboxes = self.outboxes.iter().flat_map(|outbox| {
            let readings = [
                count("queue.outbox.pending", "{job}", outbox.pending),
                count("queue.outbox.conflicts", "{job}", outbox.conflicts),
                oldest("queue.outbox.oldest_pending", outbox.pending, outbox.oldest_pending),
            ];
            readings.into_iter().flatten().map(|(series, value)| series.point(value, [destination(&outbox.queue)]))
        });
        metrics(chain!(queues, streams, groups, outboxes)).into_iter()
    }
}
