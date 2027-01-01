use core::ops::Add;
use core::{fmt, future::ready, iter};
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};

use futures::TryStreamExt;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, DEPLOYMENT_ID, HTTP_ROUTE, SERVER_ADDRESS, SERVICE_VERSION, SESSION_ID};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Transaction, types::Json};
use sqlx_sqlite::Sqlite;

use super::{BatchFilter, Page, Query, Selection, StoredBatch, label_list, line, quantity};
use crate::metrics::{Instrument, Point, Reading, points};
use crate::signals::timestamp;
use crate::storage::{StoreError, TelemetryStore, records::labels};
use crate::{ServiceIdentity, Signal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SeriesFilter {
    pub metric: Option<String> = None,
    pub step: Option<SignedDuration> = None,
}

impl SeriesFilter {
    pub(super) async fn page(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<StoredSeries>, StoreError> {
        let Self { metric, step } = &query.filter;
        let (mut snapshot, selection) = store.select(query, now, query.after).await?;
        let steps = selection.steps(*step)?;
        let (series, omitted) = selection.series(&mut snapshot, metric.as_deref().as_slice(), selection.limit.get() as usize, |point| point.readings().collect()).await?;
        let total = series.len() as u64 + omitted;
        Ok(selection.page(series.into_iter().map(|series| series.sampled(steps, now)).collect(), total))
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "StoredSeries"))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSeries<Samples = Vec<Sample>> {
    pub name: String,
    pub unit: String,
    pub instrument: Instrument,
    pub resource: BTreeMap<String, Value>,
    pub attributes: BTreeMap<String, Value>,
    pub samples: Samples,
}

impl StoredSeries {
    pub fn has(&self, attribute: &str, value: &str) -> bool { self.resource.get(attribute).and_then(Value::as_str) == Some(value) }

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

impl<V> StoredSeries<BTreeMap<Timestamp, Measurement<V>>> {
    pub(super) fn latest_batch(&self) -> i64 { self.samples.values().map(|measurement| measurement.receipt.1).max().unwrap_or_default() }

    pub(super) fn increases(&self, from: Timestamp, growth: impl Fn(&V, &V) -> V) -> BTreeMap<Timestamp, Increase<V>>
    where V: Clone {
        let readings = || self.samples.iter().filter_map(|(at, measurement)| Some((*at, measurement.start, measurement.value.as_ref()?)));
        let priors = iter::once(None).chain(readings().map(|(at, _, value)| Some((at, value))));
        let increases = readings().zip(priors).filter_map(|((at, start, value), prior)| {
            let begun = start.filter(|start| (from..=at).contains(start));
            let amount = match (self.instrument, prior) {
                (Instrument::Delta, _) => value.clone(),
                (Instrument::Counter, Some((before, _))) if begun.is_some_and(|start| start > before) => value.clone(),
                (Instrument::Counter, Some((_, earlier))) => growth(value, earlier),
                (Instrument::Counter, None) => begun.map(|_| value.clone())?,
                (Instrument::Gauge | Instrument::UpDownCounter | Instrument::UpDownDelta, _) => return None,
            };
            Some((at, Increase { prior: prior.map(|(before, _)| before), begun, amount }))
        });
        increases.collect()
    }
}

impl StoredSeries<BTreeMap<Timestamp, Measurement<f64>>> {
    pub(super) fn growth(&self, from: Timestamp) -> BTreeMap<Timestamp, Increase<f64>> { self.increases(from, |value, earlier| if value < earlier { *value } else { value - earlier }) }

    fn sampled(self, steps: Steps, now: Timestamp) -> StoredSeries {
        let (increases, readings) = (self.growth(steps.since), self.samples.iter().map(|(at, measurement)| (*at, measurement.value)).collect::<Vec<_>>());
        let samples = readings.chunk_by(|(left, _), (right, _)| steps.start(*left) == steps.start(*right)).filter_map(|readings| {
            let (at, value) = *readings.last()?;
            let growth = readings.iter().filter_map(|(at, _)| increases.get(at).and_then(|increase| Some([increase.amount, at.duration_since(increase.prior.or(increase.begun)?).as_secs_f64()])));
            let [amount, elapsed] = growth.fold([0.0; 2], |[grew, passed], [more, longer]| [grew + more, passed + longer]);
            Some(Sample { at, age: now.duration_since(at), value, rate: (elapsed > 0.0).then_some(amount / elapsed) })
        });
        let samples = samples.collect();
        StoredSeries { samples, ..self }
    }
}

impl fmt::Display for StoredSeries {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let endpoint = [SERVER_ADDRESS, HTTP_ROUTE].map(|attribute| self.resource.get(attribute).and_then(Value::as_str).unwrap_or_default()).concat();
        out.write_str(&line([self.name.clone(), label_list(&self.attributes), origin(&self.resource).to_string(), endpoint]))?;
        self.samples.iter().try_for_each(|sample| write!(out, "\n    {}", sample.text(&self.unit)))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CopyFilter {
    pub metric: String,
    pub share_of: Option<String> = None,
}

impl CopyFilter {
    pub(super) async fn page(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<CopyUsage>, StoreError> {
        let (mut snapshot, selection) = store.select(query, now, None).await?;
        let container = |origin: ServiceIdentity| ServiceIdentity { session: None, instance: None, version: None, ..origin };
        let copies = sqlx::query_as::<_, ServiceIdentity>(include_str!("copies.sql")).bind(Json(&selection));
        let copies = copies.bind(query.after.unwrap_or_default()).fetch_all(&mut *snapshot).await?.into_iter().map(container).collect::<BTreeSet<_>>();
        let Self { metric, share_of } = &query.filter;
        let names = iter::chain([metric], share_of).map(String::as_str).collect::<Vec<_>>();
        let (series, _) = selection.series(&mut snapshot, &names, usize::MAX, |point| point.readings().collect()).await?;
        let unit = series.iter().find(|series| share_of.is_none() && series.name == *metric).map_or_default(|series| series.unit.clone());
        let each = selection.steps(Some(SignedDuration::from_nanos(1)))?;
        let readings = series.into_iter().filter_map(|series| {
            let copy = container(origin(&series.resource));
            let StoredSeries { name, mut resource, samples, .. } = series.sampled(each, now);
            Some(((copy, name), (resource.remove(CONTAINER_ID), *samples.last()?)))
        });
        let readings = readings.into_group_map();
        let usage = copies.into_iter().map(|service| {
            let latest = |metric: &String| readings.get(&(service.clone(), metric.clone())).and_then(|parts| total(parts));
            let reading = match share_of {
                Some(limit) => latest(metric).zip(latest(limit)).and_then(|(used, limit)| used.share_of(limit)),
                None => latest(metric),
            };
            CopyUsage { service, unit: unit.clone(), reading }
        });
        Ok(selection.page(usage.collect(), 0))
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CopyUsage {
    #[serde(flatten)]
    pub service: ServiceIdentity,
    pub unit: String,
    pub reading: Option<Sample>,
}

impl fmt::Display for CopyUsage {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reading = self.reading.map_or_else(|| "no reading".to_owned(), |sample| sample.text(&self.unit));
        out.write_str(&line([self.service.container.clone(), Some(self.service.to_string()), Some(reading)]))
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

impl Sample {
    fn share_of(self, limit: Self) -> Option<Self> {
        let limit = limit.value.filter(|limit| *limit > 0.0)?;
        Some(Self { value: self.value.map(|value| value / limit), rate: self.rate.map(|rate| rate / limit), ..self })
    }

    fn text(self, unit: &str) -> String {
        let rate = self.rate.map(|rate| format!("{} per second", quantity(Some(format!("{rate:.5e}").parse().unwrap_or(rate)), unit)));
        line([Some(format!("{} (age {:#})", self.at, self.age)), Some(quantity(self.value, unit)), rate])
    }
}

#[derive(Clone, Copy)]
pub(super) struct Steps {
    pub(super) since: Timestamp,
    pub(super) length: SignedDuration,
}

impl Steps {
    pub(super) fn start(self, at: Timestamp) -> Timestamp {
        let passed = at.duration_since(self.since).as_nanos();
        self.since.saturating_add(SignedDuration::from_nanos_i128(passed - passed.rem_euclid(self.length.as_nanos()))).unwrap_or(at)
    }
}

pub(super) struct Measurement<V> {
    pub(super) receipt: (Timestamp, i64),
    pub(super) start: Option<Timestamp>,
    pub(super) value: Option<V>,
}

pub(super) struct Increase<V> {
    pub(super) prior: Option<Timestamp>,
    pub(super) begun: Option<Timestamp>,
    pub(super) amount: V,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<V> Reading<'_, V> {
    pub(in crate::storage) fn labels(&self) -> BTreeMap<String, Value> {
        let quantile = self.quantile.map(|quantile| ("quantile".to_owned(), quantile.into()));
        iter::chain(labels(self.point.attributes), quantile).collect()
    }
}

impl Selection<'_> {
    pub(super) fn steps(&self, length: Option<SignedDuration>) -> Result<Steps, StoreError> {
        let [since, until] = [self.since, self.until].map(Timestamp::from);
        let length = length.unwrap_or_else(|| until.duration_since(since) + SignedDuration::from_nanos(1));
        length.is_positive().then_some(Steps { since, length }).ok_or_else(|| StoreError::Query("a step is longer than zero".to_owned()))
    }

    pub(super) async fn series<V: Send>(
        &self,
        snapshot: &mut Transaction<'static, Sqlite>,
        names: &[&str],
        limit: usize,
        read: impl for<'batch> Fn(Point<'batch>) -> Vec<Reading<'batch, V>> + Send + Sync,
    ) -> Result<(Vec<StoredSeries<BTreeMap<Timestamp, Measurement<V>>>>, u64), StoreError> {
        let filter = BatchFilter { signal: Some(Signal::Metrics), .. };
        let batches = self.batches(snapshot, &filter, names);
        let series = batches.try_fold(BTreeMap::<_, Option<StoredSeries<BTreeMap<Timestamp, Measurement<V>>>>>::new(), |mut series, StoredBatch { sequence, received, batch, .. }| {
            for (resource, metric) in batch.metrics() {
                let resource = labels(resource);
                for reading in points(metric).flat_map(&read).filter(|reading| names.is_empty() || names.iter().any(|name| [&*reading.name, &reading.point.metric.name].contains(name))) {
                    let attributes = reading.labels();
                    let Reading { point, name, unit, instrument, value, .. } = reading;
                    let at = timestamp(point.time_unix_nano).unwrap_or(received);
                    let key = serde_json::to_string(&(&name, &resource, &attributes, unit, instrument)).unwrap_or_default();
                    let opened = || Some(StoredSeries { name: name.into_owned(), unit: unit.to_owned(), instrument, resource: resource.clone(), attributes, samples: BTreeMap::new() });
                    let measurement = Measurement { receipt: (received, sequence), start: timestamp(point.start_time_unix_nano), value };
                    if let Some(series) = series.entry(key).or_insert_with(opened) {
                        match series.samples.entry(at) {
                            Entry::Occupied(latest) if latest.get().receipt >= measurement.receipt => (),
                            entry => _ = entry.insert_entry(measurement),
                        }
                    }
                }
            }
            series.values_mut().skip(limit).for_each(|surplus| *surplus = None);
            ready(Ok(series))
        });
        let series = series.await?;
        let omitted = series.values().filter(|series| series.is_none()).count() as u64;
        Ok((series.into_values().flatten().collect(), omitted))
    }
}

pub(super) fn origin(resource: &BTreeMap<String, Value>) -> ServiceIdentity { ServiceIdentity::find(|key| resource.get(key)?.as_str().filter(|value| !value.is_empty())) }

fn total(parts: &[(Option<Value>, Sample)]) -> Option<Sample> {
    let (current, newest) = parts.iter().max_by_key(|(_, part)| part.at)?;
    let sum = |measure: fn(&Sample) -> Option<f64>| parts.iter().filter(|(container, _)| container == current).filter_map(|(_, part)| measure(part)).reduce(Add::add);
    Some(Sample { value: sum(|part| part.value), rate: sum(|part| part.rate), ..*newest })
}
