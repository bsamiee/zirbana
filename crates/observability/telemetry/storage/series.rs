use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, DEPLOYMENT_ID, SERVICE_VERSION};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::records::labels;
use super::{Page, Query, StoreError, TelemetryStore};
use crate::metrics::{Instrument, Point, Reading, points};
use crate::signals::{Signal, timestamp};

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredSeries {
    pub name: String,
    pub unit: String,
    pub instrument: Instrument,
    pub resource: BTreeMap<String, Value>,
    pub attributes: BTreeMap<String, Value>,
    pub samples: Vec<Sample>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub at: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub age: SignedDuration,
    pub value: Option<f64>,
    pub rate: Option<f64>,
}

impl StoredSeries {
    #[must_use]
    pub fn subject(&self) -> BTreeMap<String, String> {
        let lasting = self.resource.iter().filter(|(name, _)| ![CONTAINER_ID, DEPLOYMENT_ID, SERVICE_VERSION].contains(&name.as_str()));
        let value = |held: &Value| held.as_str().map_or_else(|| held.to_string(), str::to_owned);
        let metric = [("metric", self.name.as_str()), ("metric.unit", self.unit.as_str()), ("metric.instrument", self.instrument.into())];
        let reserved = |name: &str| metric.iter().any(|(key, _)| *key == name) || name.starts_with("point.") || name.starts_with("resource.");
        let resources = lasting.map(|(name, held)| {
            (
                match name {
                    name if reserved(name) => format!("resource.{name}"),
                    name => name.clone(),
                },
                value(held),
            )
        });
        let points = self.attributes.iter().map(|(name, held)| {
            (
                match name {
                    name if reserved(name) || self.resource.contains_key(name) => format!("point.{name}"),
                    name => name.clone(),
                },
                value(held),
            )
        });
        resources.chain(points).chain(metric.map(|(name, held)| (name.to_owned(), held.to_owned()))).collect()
    }
}

impl Reading<'_> {
    pub(super) fn labels(&self) -> BTreeMap<String, Value> {
        let quantile = self.quantile.map(|quantile| ("quantile".to_owned(), quantile.into()));
        iter::chain(labels(self.point.attributes), quantile).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn series(&self, query: &Query, now: Timestamp) -> Result<Page<StoredSeries>, StoreError> {
        matches!(query.signal, None | Some(Signal::Metrics)).ok_or_else(|| StoreError::Query("series require the metrics signal".to_owned()))?;
        let [since, until] = query.period(now)?;
        let step = query.step.map_or_else(|| until.duration_since(since).as_nanos() + 1, |step| step.as_nanos());
        (step > 0).ok_or_else(|| StoreError::Query("a step is longer than zero".to_owned()))?;
        let limit = query.limit().get() as usize;
        let (mut held, mut omitted) = (BTreeMap::<_, (StoredSeries, BTreeMap<_, _>)>::new(), BTreeSet::new());
        let metrics = Query { signal: Some(Signal::Metrics), ..query.clone() };
        let read = self.stored(&metrics, now, &["signal", "metric", "step"], None, |stored| {
            for (resource, metric) in stored.batch.metrics() {
                let resource = labels(resource);
                let is_asked = |reading: &Reading<'_>| query.metric.as_ref().is_none_or(|asked| *asked == metric.name || *asked == reading.name);
                for reading in points(metric).flat_map(Point::readings).filter(is_asked) {
                    let attributes = reading.labels();
                    let Reading { point, name, unit, instrument, value, .. } = reading;
                    let key = serde_json::to_string(&(&name, &resource, &attributes, unit, instrument)).unwrap_or_default();
                    let at = timestamp(point.time_unix_nano).unwrap_or(stored.received);
                    if (since..=until).contains(&at) && !omitted.contains(&key) {
                        let series = || StoredSeries { name: name.into_owned(), unit: unit.to_owned(), instrument, resource: resource.clone(), attributes, samples: Vec::new() };
                        let (_, observed) = held.entry(key).or_insert_with(|| (series(), BTreeMap::new()));
                        observed.entry(at).or_insert((timestamp(point.start_time_unix_nano), value));
                    }
                    if held.len() > limit {
                        omitted.extend(held.pop_last().map(|(last, _)| last));
                    }
                }
            }
        });
        read.await?;
        let slot = |at: Timestamp| at.duration_since(since).as_nanos() / step;
        let records = held.into_values().map(|(series, observed)| StoredSeries { samples: sampled(series.instrument, &observed, slot, now), ..series }).collect();
        Ok(Page { since, until, before: None, omitted: NonZero::new(omitted.len() as u64), records })
    }
}

fn sampled(instrument: Instrument, observed: &BTreeMap<Timestamp, (Option<Timestamp>, Option<f64>)>, slot: impl Fn(Timestamp) -> i128, now: Timestamp) -> Vec<Sample> {
    let priors = iter::once(None).chain(observed.iter().map(Some));
    let grown = observed.iter().zip(priors).map(|((&at, &(start, value)), prior)| {
        let growth = prior.and_then(|(&before, &(_, known))| {
            let increase = match instrument {
                Instrument::Delta => value?,
                Instrument::Counter => match (value?, known?) {
                    (value, counted) if value < counted || start.is_some_and(|start| start > before) => value,
                    (value, counted) => value - counted,
                },
                Instrument::Gauge | Instrument::UpDownCounter | Instrument::UpDownDelta => return None,
            };
            Some([increase, at.duration_since(before).as_secs_f64()])
        });
        (at, value, growth)
    });
    let grown = grown.collect::<Vec<_>>();
    let slots = grown.chunk_by(|(left, ..), (right, ..)| slot(*left) == slot(*right)).filter_map(|held| {
        let (at, value, _) = *held.last()?;
        let [increase, elapsed] = held.iter().filter_map(|(.., growth)| *growth).fold([0.0; 2], |[grew, passed], [more, longer]| [grew + more, passed + longer]);
        Some(Sample { at, age: now.duration_since(at), value, rate: (elapsed > 0.0).then_some(increase / elapsed) })
    });
    slots.collect()
}
