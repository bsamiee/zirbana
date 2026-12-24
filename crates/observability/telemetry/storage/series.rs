use core::num::NonZero;
use core::{fmt, iter};
use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::Serialize;
use serde_json::Value;

use super::records::labels;
use super::{Page, Query, StoreError, TelemetryStore};
use crate::metrics::{Instrument, points};
use crate::signals::{Signal, timestamp};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StoredSeries {
    pub name: String,
    pub unit: String,
    pub instrument: Instrument,
    pub resource: BTreeMap<String, Value>,
    pub attributes: BTreeMap<String, Value>,
    pub samples: Vec<Sample>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Sample {
    pub at: Timestamp,
    pub value: Option<f64>,
    pub rate: Option<f64>,
}

impl fmt::Display for StoredSeries {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.name)?;
        self.attributes.iter().try_for_each(|(key, value)| write!(out, " {key}={value}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn series(&self, query: &Query, now: Timestamp) -> Result<Page<StoredSeries>, StoreError> {
        const SAMPLES: i128 = 10_000;
        let unread = [("trace", query.trace.is_some()), ("severity", query.severity.is_some()), ("contains", query.contains.is_some()), ("before", query.before.is_some())];
        unread.into_iter().find(|(_, stated)| *stated).map_or(Ok(()), |(name, _)| Err(StoreError::Query(format!("this report has no filter `{name}`"))))?;
        let [since, until] = query.period(now)?;
        let length = until.duration_since(since).as_nanos() + 1;
        let step = query.step.map_or(length, |step| step.as_nanos());
        (step > 0 && length / step <= SAMPLES).ok_or_else(|| StoreError::Query(format!("a step divides the period into 1 to {SAMPLES} samples")))?;
        let page = self.batches(&Query { signal: Some(Signal::Metrics), step: None, limit: Some(NonZero::<u32>::MAX), ..query.clone() }, now).await?;
        let mut held = BTreeMap::<_, StoredSeries>::new();
        for stored in page.records.iter().rev() {
            for (resource, metric) in stored.batch.metrics() {
                let resource = labels(resource);
                for point in points(metric) {
                    let at = timestamp(point.time_unix_nano).unwrap_or(stored.received);
                    for reading in point.readings.into_iter().filter(|reading| query.metric.as_ref().is_none_or(|stated| *stated == metric.name || *stated == reading.name)) {
                        let attributes = labels(point.attributes).into_iter().chain(reading.quantile.map(|quantile| ("quantile".to_owned(), quantile.into()))).collect::<BTreeMap<_, _>>();
                        let key = (reading.name.to_string(), Value::from_iter(resource.clone()).to_string(), Value::from_iter(attributes.clone()).to_string(), reading.unit, reading.instrument);
                        let series = held.entry(key).or_insert_with(|| StoredSeries {
                            name: reading.name.into_owned(),
                            unit: reading.unit.to_owned(),
                            instrument: reading.instrument,
                            resource: resource.clone(),
                            attributes,
                            samples: Vec::new(),
                        });
                        series.samples.push(Sample { at, value: reading.value, rate: None });
                    }
                }
            }
        }
        let limit = query.limit.map_or(100, NonZero::get) as usize;
        let omitted = NonZero::new(held.len().saturating_sub(limit) as u64);
        let slot = |at: Timestamp| at.duration_since(since).as_nanos() / step;
        let records = held.into_values().take(limit).map(|series| StoredSeries { samples: sampled(series.instrument, series.samples, slot), ..series });
        Ok(Page { since, until, before: None, omitted, records: records.collect() })
    }
}

fn sampled(instrument: Instrument, mut samples: Vec<Sample>, slot: impl Fn(Timestamp) -> i128) -> Vec<Sample> {
    samples.sort_by_key(|sample| sample.at);
    let earlier = iter::once(None).chain(samples.iter().copied().map(Some));
    let changes = samples.iter().zip(earlier).map(|(sample, earlier)| {
        let earlier = earlier.filter(|earlier| earlier.at < sample.at)?;
        let increase = match instrument {
            Instrument::Delta => sample.value?,
            Instrument::Counter => sample.value.zip(earlier.value).map(|(value, earlier)| if value < earlier { value } else { value - earlier })?,
            Instrument::Gauge | Instrument::UpDownCounter => return None,
        };
        Some((increase, sample.at.duration_since(earlier.at).as_secs_f64()))
    });
    let changes = samples.iter().copied().zip(changes).collect::<Vec<_>>();
    let slots = changes.chunk_by(|(left, _), (right, _)| slot(left.at) == slot(right.at));
    slots
        .filter_map(|held| {
            let (increase, elapsed) = held.iter().filter_map(|(_, change)| *change).reduce(|(left, before), (right, after)| (left + right, before + after)).unzip();
            Some(Sample { rate: increase.zip(elapsed).map(|(increase, elapsed): (f64, f64)| increase / elapsed), ..held.last()?.0 })
        })
        .collect()
}
