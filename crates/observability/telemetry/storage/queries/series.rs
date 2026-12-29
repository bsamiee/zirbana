use core::{fmt, future::ready, iter, ops::RangeInclusive};
use std::collections::{BTreeMap, BTreeSet};

use futures::TryStreamExt;
use jiff::{SignedDuration, Timestamp};
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, DEPLOYMENT_ID, HTTP_ROUTE, SERVER_ADDRESS, SERVICE_VERSION, SESSION_ID};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{BatchFilter, Page, Query, QueryKind, Request, StoredBatch, joined, labelled, measured};
use crate::metrics::{Instrument, Point, Reading, points};
use crate::signals::{attributes::labels, timestamp};
use crate::storage::{StoreError, TelemetryStore};
use crate::{ServiceIdentity, Signal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SeriesFilter {
    pub metric: Option<String>,
    pub step: Option<SignedDuration>,
}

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

impl StoredSeries {
    #[must_use]
    pub fn subject(&self) -> BTreeMap<String, String> {
        let metric = [("metric", self.name.as_str()), ("metric.unit", self.unit.as_str()), ("metric.instrument", self.instrument.into())];
        let reserved = |name: &str| metric.iter().any(|(key, _)| *key == name) || name.starts_with("point.") || name.starts_with("resource.");
        let shown = |value: &Value| value.as_str().map_or_else(|| value.to_string(), str::to_owned);
        let lasting = self.resource.iter().filter(|(name, _)| ![CONTAINER_ID, DEPLOYMENT_ID, SERVICE_VERSION, SESSION_ID].contains(&name.as_str()));
        let resources = lasting.map(|(name, value)| (if reserved(name) { format!("resource.{name}") } else { name.clone() }, shown(value)));
        let is_ambiguous = |name: &String| reserved(name) || self.resource.contains_key(name);
        let attributes = self.attributes.iter().map(|(name, value)| (if is_ambiguous(name) { format!("point.{name}") } else { name.clone() }, shown(value)));
        resources.chain(attributes).chain(metric.map(|(name, value)| (name.to_owned(), value.to_owned()))).collect()
    }
}

impl fmt::Display for StoredSeries {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let endpoint = [SERVER_ADDRESS, HTTP_ROUTE].map(|attribute| self.resource.get(attribute).and_then(Value::as_str).unwrap_or_default()).concat();
        out.write_str(&joined(" · ", [joined(" ", [self.name.clone(), labelled(&self.attributes)]), ServiceIdentity::find(|key| self.resource.get(key)?.as_str()).to_string(), endpoint]))?;
        self.samples.iter().try_for_each(|sample| {
            let rate = sample.rate.map(|rate| format!("{} per second", measured(Some(format!("{rate:.5e}").parse().unwrap_or(rate)), &self.unit)));
            write!(out, "\n    {}", joined(" · ", [format!("{} (age {:#})", sample.at, sample.age), measured(sample.value, &self.unit), rate.unwrap_or_default()]))
        })
    }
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

#[derive(Clone, Copy)]
struct Observation {
    receipt: (Timestamp, i64),
    start: Option<Timestamp>,
    value: Option<f64>,
}

#[derive(Default)]
struct Collected {
    series: BTreeMap<String, (StoredSeries, BTreeMap<Timestamp, Observation>)>,
    omitted: BTreeSet<String>,
}

impl Collected {
    fn with(mut self, StoredBatch { sequence, received, batch, .. }: &StoredBatch, metric: Option<&str>, period: &RangeInclusive<Timestamp>, limit: usize) -> Self {
        for (resource, sent) in batch.metrics() {
            let resource = labels(resource);
            let is_asked = |reading: &Reading<'_>| metric.is_none_or(|asked| asked == sent.name || asked == reading.name);
            for reading in points(sent).flat_map(Point::readings).filter(is_asked) {
                let attributes = reading.labels();
                let Reading { point, name, unit, instrument, value, .. } = reading;
                let key = serde_json::to_string(&(&name, &resource, &attributes, unit, instrument)).unwrap_or_default();
                let at = timestamp(point.time_unix_nano).unwrap_or(*received);
                if period.contains(&at) && !self.omitted.contains(&key) {
                    let opened = || StoredSeries { name: name.into_owned(), unit: unit.to_owned(), instrument, resource: resource.clone(), attributes, samples: Vec::new() };
                    let (_, observed) = self.series.entry(key).or_insert_with(|| (opened(), BTreeMap::new()));
                    let observation = Observation { receipt: (*received, *sequence), start: timestamp(point.start_time_unix_nano), value };
                    let latest = observed.entry(at).or_insert(observation);
                    *latest = if latest.receipt < observation.receipt { observation } else { *latest };
                }
                if self.series.len() > limit {
                    self.omitted.extend(self.series.pop_last().map(|(last, _)| last));
                }
            }
        }
        self
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Reading<'_> {
    pub(in crate::storage) fn labels(&self) -> BTreeMap<String, Value> {
        let quantile = self.quantile.map(|quantile| ("quantile".to_owned(), quantile.into()));
        iter::chain(labels(self.point.attributes), quantile).collect()
    }
}

impl Request for Query<SeriesFilter> {
    type Response = Page<StoredSeries>;

    const KIND: QueryKind = QueryKind::Series;

    async fn answer(&self, store: &TelemetryStore, now: Timestamp) -> Result<Page<StoredSeries>, StoreError> {
        let SeriesFilter { metric, step } = &self.filter;
        let mut scope = store.scope(self, now, None, None).await?;
        let [since, until] = [scope.selection.since, scope.selection.until].map(Timestamp::from);
        let step = step.map_or_else(|| until.duration_since(since).as_nanos() + 1, |step| step.as_nanos());
        (step > 0).ok_or_else(|| StoreError::Query("a step is longer than zero".to_owned()))?;
        let (period, limit) = (since..=until, self.limit().get() as usize);
        let metrics = BatchFilter { signal: Some(Signal::Metrics), metric: metric.clone(), ..BatchFilter::default() };
        let collected = scope.batches(&metrics)?.try_fold(Collected::default(), |collected, stored| ready(Ok(collected.with(&stored, metric.as_deref(), &period, limit))));
        let Collected { series, omitted } = collected.await?;
        let slot = |at: Timestamp| at.duration_since(since).as_nanos() / step;
        let records = series.into_values().map(|(series, observed)| StoredSeries { samples: sampled(series.instrument, &observed, slot, now), ..series }).collect::<Vec<_>>();
        let total = (records.len() + omitted.len()) as u64;
        Ok(scope.page(records, total))
    }
}

fn sampled(instrument: Instrument, observed: &BTreeMap<Timestamp, Observation>, slot: impl Fn(Timestamp) -> i128, now: Timestamp) -> Vec<Sample> {
    let priors = iter::once(None).chain(observed.iter().map(Some));
    let grown = observed.iter().zip(priors).map(|((&at, &Observation { start, value, .. }), prior)| {
        let growth = prior.and_then(|(&before, known)| {
            let increase = match instrument {
                Instrument::Delta => value?,
                Instrument::Counter => match (value?, known.value?) {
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
    let slots = grown.chunk_by(|(left, ..), (right, ..)| slot(*left) == slot(*right)).filter_map(|readings| {
        let (at, value, _) = *readings.last()?;
        let [increase, elapsed] = readings.iter().filter_map(|(.., growth)| *growth).fold([0.0; 2], |[grew, passed], [more, longer]| [grew + more, passed + longer]);
        Some(Sample { at, age: now.duration_since(at), value, rate: (elapsed > 0.0).then_some(increase / elapsed) })
    });
    slots.collect()
}
