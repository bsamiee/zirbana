use core::time::Duration;
use std::sync::Arc;

use prometheus_client::encoding::prometheus_text;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::metrics::{counter::Counter, family::Family};
use prometheus_client::registry::{Registry, Unit};

use crate::Signal;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(super) struct Meters {
    accepted: Family<[(&'static str, &'static str); 1], Counter>,
    rejected: Family<[(&'static str, &'static str); 1], Counter>,
    refused: Family<[(&'static str, &'static str); 2], Counter>,
    waiting: Family<[(&'static str, &'static str); 1], Histogram, fn() -> Histogram>,
    duration: Family<[(&'static str, &'static str); 1], Histogram, fn() -> Histogram>,
    registry: Arc<Registry>,
}

impl Default for Meters {
    fn default() -> Self {
        let [waiting, duration] = [(); 2].map(|()| Family::<_, _, fn() -> _>::new_with_constructor(|| Histogram::new(exponential_buckets(0.001, 2.0, 16))));
        let ([accepted, rejected], refused) = ([(); 2].map(|()| Family::default()), Family::default());
        let mut registry = Registry::with_prefix("otlp_receiver");
        registry.register("accepted_records", "Metric points, log records or spans the sink accepted", accepted.clone());
        registry.register("rejected_records", "Metric points, log records or spans that could not be read in an accepted batch", rejected.clone());
        registry.register("refused_batches", "Batches refused before storage, by reason", refused.clone());
        registry.register_with_unit("wait", "Time a batch waited for its turn", Unit::Seconds, waiting.clone());
        registry.register_with_unit("ingest_duration", "Time to receive, decode and retain an accepted batch", Unit::Seconds, duration.clone());
        Self { accepted, rejected, refused, waiting, duration, registry: Arc::new(registry) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Meters {
    pub(super) fn waited(&self, signal: Signal, elapsed: Duration) { self.waiting.get_or_create(&[label(signal)]).observe(elapsed.as_secs_f64()); }

    pub(super) fn accepted(&self, signal: Signal, records: u64, rejected: u64) {
        self.accepted.get_or_create(&[label(signal)]).inc_by(records);
        self.rejected.get_or_create(&[label(signal)]).inc_by(rejected);
    }

    pub(super) fn finished(&self, signal: Signal, elapsed: Duration) { self.duration.get_or_create(&[label(signal)]).observe(elapsed.as_secs_f64()); }

    pub(super) fn refused(&self, signal: Signal, reason: &'static str) { self.refused.get_or_create(&[label(signal), ("reason", reason)]).inc(); }

    pub(super) fn exposition(&self) -> String {
        let mut text = String::new();
        prometheus_text::encode(&mut text, &self.registry).map_or_default(|()| text)
    }
}

fn label(signal: Signal) -> (&'static str, &'static str) { ("signal", signal.into()) }
