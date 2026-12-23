use core::fmt;
use core::time::Duration;

use axum::http::header::{ACCEPT, CONTENT_TYPE, VARY};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use prometheus_client::encoding::{EncodeLabelSet, prometheus_text, text};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::registry::{Registry, Unit};

use crate::signals::{Batch, Signal};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct ReceiverStatistics {
    registry: Registry,
    accepted: Family<SignalLabel, Counter>,
    refused: Family<SignalLabel, Counter>,
    duration: Family<SignalLabel, Histogram>,
    evicted: Counter,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct SignalLabel {
    signal: &'static str,
}

impl From<Signal> for SignalLabel {
    fn from(signal: Signal) -> Self { Self { signal: signal.into() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ReceiverStatistics {
    pub(super) fn new() -> Self {
        let mut registry = Registry::with_prefix("otlp_receiver");
        let accepted = Family::default();
        let refused = Family::default();
        let evicted = Counter::default();
        let buckets: fn() -> Histogram = || Histogram::new(exponential_buckets(0.001, 2.0, 16));
        let duration = Family::new_with_constructor(buckets);
        registry.register("accepted_records", "Metric points, log records or spans accepted into storage", accepted.clone());
        registry.register("refused_batches", "Batches rejected before storage", refused.clone());
        registry.register("evicted_batches", "Batches removed from storage by the retention policy", evicted.clone());
        registry.register_with_unit("ingest_duration", "Time to decode and retain an accepted batch", Unit::Seconds, duration.clone());
        Self { registry, accepted, refused, duration, evicted }
    }

    pub(super) fn accept(&self, batch: &Batch, evicted: u64, elapsed: Duration) {
        let labels = SignalLabel::from(batch.signal());
        self.accepted.get_or_create(&labels).inc_by(batch.record_count() as u64);
        self.evicted.inc_by(evicted);
        self.duration.get_or_create(&labels).observe(elapsed.as_secs_f64());
    }

    pub(super) fn refuse(&self, signal: Signal) { self.refused.get_or_create(&signal.into()).inc(); }

    pub(super) fn exposition(&self, headers: &HeaderMap) -> Response {
        let openmetrics = "application/openmetrics-text; version=1.0.0; charset=utf-8";
        let accepted = headers.get_all(ACCEPT);
        let preference = |kind: &str, content_type: &str, version: &str| {
            accepted
                .iter()
                .filter_map(|header| header.to_str().ok())
                .flat_map(|header| header.split(','))
                .filter_map(|range| {
                    let mut values = range.split(';').map(str::trim);
                    let specificity = match values.next()? {
                        media if media.eq_ignore_ascii_case(content_type) => 2,
                        media if media.strip_suffix("/*").is_some_and(|prefix| prefix.eq_ignore_ascii_case(kind)) => 1,
                        "*/*" => 0,
                        _ => return None,
                    };
                    let (quality, version) = values.filter_map(|parameter| parameter.split_once('=')).try_fold((1.0_f32, false), |(quality, exact), (name, value)| match name.trim() {
                        name if name.eq_ignore_ascii_case("version") => (value.trim().trim_matches('"') == version).then_some((quality, true)),
                        name if name.eq_ignore_ascii_case("q") => value.trim().parse::<f32>().ok().filter(|value| (0.0..=1.0).contains(value)).map(|weight| (weight, exact)),
                        _ => Some((quality, exact)),
                    })?;
                    Some(((specificity, version), quality))
                })
                .max_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.total_cmp(&right.1)))
                .map_or(0.0, |(_, quality)| quality)
        };
        let encode = |content_type: &'static str, format: fn(&mut String, &Registry) -> fmt::Result| {
            let mut output = String::new();
            match format(&mut output, &self.registry) {
                Ok(()) => ([(CONTENT_TYPE, content_type)], output).into_response(),
                Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }
        };
        let open = preference("application", "application/openmetrics-text", "1.0.0");
        let plain = preference("text", "text/plain", "0.0.4");
        let response = match (open, plain) {
            (0.0, 0.0) if accepted.iter().next().is_some() => StatusCode::NOT_ACCEPTABLE.into_response(),
            (open, plain) if plain > open => encode(prometheus_text::CONTENT_TYPE, prometheus_text::encode),
            _ => encode(openmetrics, text::encode),
        };
        ([(VARY, "Accept")], response).into_response()
    }
}
