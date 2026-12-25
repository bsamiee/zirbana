use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use jiff::Timestamp;
use serde::Serialize;
use serde_json::{Value, json};

use super::records::labels;
use super::{BATCH, Page, Query, StoreError, TelemetryStore};
use crate::metrics::{Instrument, Reading, points};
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

#[derive(Debug, Clone, Copy)]
struct Observed {
    at: Timestamp,
    start: Option<Timestamp>,
    value: Option<f64>,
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
        let [since, until] = query.period(now)?;
        let step = query.step.map_or_else(|| until.duration_since(since).as_nanos() + 1, |step| step.as_nanos());
        (step > 0).ok_or_else(|| StoreError::Query("a step is longer than zero".to_owned()))?;
        let limit = query.limit().get() as usize;
        let (mut held, mut omitted) = (BTreeMap::<_, (StoredSeries, Vec<Observed>)>::new(), BTreeSet::new());
        let metrics = Query { signal: Some(Signal::Metrics), ..query.clone() };
        let read = self.stored(&metrics, now, &[&BATCH, &[("step", "TRUE")]], None, |stored| {
            for (resource, metric) in stored.batch.metrics() {
                let resource = labels(resource);
                let described = Arc::<str>::from(json!(resource).to_string());
                for point in points(metric) {
                    let (at, start, attributes) = (timestamp(point.time_unix_nano).unwrap_or(stored.received), timestamp(point.start_time_unix_nano), labels(point.attributes));
                    for Reading { name, unit, instrument, quantile, value } in point.readings() {
                        if query.metric.as_ref().is_some_and(|stated| *stated != metric.name && *stated != name) {
                            continue;
                        }
                        let quantile = quantile.map(|quantile| ("quantile".to_owned(), quantile.into()));
                        let attributes = iter::chain(attributes.clone(), quantile).collect::<BTreeMap<_, _>>();
                        let key = (name.to_string(), Arc::clone(&described), json!(attributes).to_string(), unit.to_owned(), instrument);
                        if omitted.contains(&key) {
                            continue;
                        }
                        let series = || StoredSeries { name: name.into_owned(), unit: unit.to_owned(), instrument, resource: resource.clone(), attributes, samples: Vec::new() };
                        held.entry(key).or_insert_with(|| (series(), Vec::new())).1.push(Observed { at, start, value });
                        if held.len() > limit {
                            omitted.extend(held.pop_last().map(|(last, _)| last));
                        }
                    }
                }
            }
        });
        read.await?;
        let slot = |at: Timestamp| at.duration_since(since).as_nanos() / step;
        let records = held.into_values().map(|(series, observed)| StoredSeries { samples: sampled(series.instrument, observed, slot), ..series }).collect();
        Ok(Page { since, until, before: None, omitted: NonZero::new(omitted.len() as u64), records })
    }
}

fn sampled(instrument: Instrument, mut observed: Vec<Observed>, slot: impl Fn(Timestamp) -> i128) -> Vec<Sample> {
    observed.reverse();
    observed.sort_by_key(|sample| sample.at);
    let earlier = iter::once(None).chain(observed.iter().map(Some));
    let changes = observed.iter().zip(earlier).map(|(sample, earlier)| {
        let earlier = earlier.filter(|earlier| earlier.at < sample.at)?;
        let increase = match instrument {
            Instrument::Delta => sample.value?,
            Instrument::Counter => match (sample.value?, earlier.value?) {
                (value, before) if value < before || sample.start.is_some_and(|start| start > earlier.at) => value,
                (value, before) => value - before,
            },
            Instrument::Gauge | Instrument::UpDownCounter | Instrument::UpDownDelta => return None,
        };
        Some((increase, sample.at.duration_since(earlier.at).as_secs_f64()))
    });
    let changes = observed.iter().zip(changes).collect::<Vec<_>>();
    let slots = changes.chunk_by(|(left, _), (right, _)| slot(left.at) == slot(right.at));
    slots
        .filter_map(|held| {
            let (increase, elapsed) = held.iter().filter_map(|(_, change)| *change).reduce(|(left, before), (right, after)| (left + right, before + after)).unzip();
            let Observed { at, value, .. } = *held.last()?.0;
            Some(Sample { at, value, rate: increase.zip(elapsed).map(|(increase, elapsed): (f64, f64)| increase / elapsed) })
        })
        .collect()
}
