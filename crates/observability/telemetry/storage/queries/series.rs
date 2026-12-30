use core::ops::{Add, RangeInclusive};
use core::{fmt, future::ready, iter};
use std::collections::{BTreeMap, btree_map::Entry};

use futures::TryStreamExt;
use jiff::{SignedDuration, Timestamp};
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, DEPLOYMENT_ID, HTTP_ROUTE, SERVER_ADDRESS, SERVICE_VERSION, SESSION_ID};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Transaction;
use sqlx_sqlite::Sqlite;

use super::{BatchFilter, Filter, Page, Query, QueryKind, Scope, Selection, StoredBatch, label_list, list, quantity};
use crate::metrics::{Histogram, Instrument, Point, Reading, families, points};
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
        out.write_str(&list(" · ", [list(" ", [self.name.clone(), label_list(&self.attributes)]), origin(&self.resource).to_string(), endpoint]))?;
        self.samples.iter().try_for_each(|sample| write!(out, "\n    {}", sample.text(&self.unit)))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CopyFilter {
    pub metric: String,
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
        out.write_str(&list(" · ", [self.service.container.clone().unwrap_or_default(), self.service.to_string(), reading]))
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
    fn text(&self, unit: &str) -> String {
        let rate = self.rate.map(|rate| format!("{} per second", quantity(Some(format!("{rate:.5e}").parse().unwrap_or(rate)), unit)));
        list(" · ", [format!("{} (age {:#})", self.at, self.age), quantity(self.value, unit), rate.unwrap_or_default()])
    }
}

// --- [HISTORY]

pub(super) trait Cumulative: Clone {
    fn since(&self, earlier: &Self) -> Self;
}

impl Cumulative for f64 {
    fn since(&self, earlier: &Self) -> Self { if self < earlier { *self } else { self - earlier } }
}

impl Cumulative for Histogram {
    fn since(&self, earlier: &Self) -> Self { self.growth(earlier) }
}

pub(super) struct Series<V> {
    pub(super) name: String,
    unit: String,
    instrument: Instrument,
    pub(super) resource: BTreeMap<String, Value>,
    pub(super) attributes: BTreeMap<String, Value>,
    pub(super) measurements: BTreeMap<Timestamp, Measurement<V>>,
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

impl<V> Series<V> {
    pub(super) fn latest_batch(&self) -> i64 { self.measurements.values().map(|measurement| measurement.receipt.1).max().unwrap_or_default() }
}

impl<V: Cumulative> Series<V> {
    pub(super) fn increases(&self, from: Timestamp) -> BTreeMap<Timestamp, Increase<V>> {
        let readings = || self.measurements.iter().filter_map(|(at, measurement)| Some((*at, measurement.start, measurement.value.as_ref()?)));
        let priors = iter::once(None).chain(readings().map(|(at, _, value)| Some((at, value))));
        let increases = readings().zip(priors).filter_map(|((at, start, value), prior)| {
            let begun = start.filter(|start| (from..=at).contains(start));
            let amount = match (self.instrument, prior) {
                (Instrument::Delta, _) => value.clone(),
                (Instrument::Counter, Some((before, _))) if begun.is_some_and(|start| start > before) => value.clone(),
                (Instrument::Counter, Some((_, earlier))) => value.since(earlier),
                (Instrument::Counter, None) => begun.map(|_| value.clone())?,
                (Instrument::Gauge | Instrument::UpDownCounter | Instrument::UpDownDelta, _) => return None,
            };
            Some((at, Increase { prior: prior.map(|(before, _)| before), begun, amount }))
        });
        increases.collect()
    }
}

impl Series<f64> {
    fn samples(&self, since: Timestamp, step: i128, now: Timestamp) -> Vec<Sample> {
        let (increases, readings) = (self.increases(since), self.measurements.iter().map(|(at, measurement)| (*at, measurement.value)).collect::<Vec<_>>());
        let slot = |at: Timestamp| at.duration_since(since).as_nanos() / step;
        let samples = readings.chunk_by(|(left, _), (right, _)| slot(*left) == slot(*right)).filter_map(|readings| {
            let (at, value) = *readings.last()?;
            let growth = readings.iter().filter_map(|(at, _)| increases.get(at).and_then(|increase| Some([increase.amount, at.duration_since(increase.prior.or(increase.begun)?).as_secs_f64()])));
            let [amount, elapsed] = growth.fold([0.0; 2], |[grew, passed], [more, longer]| [grew + more, passed + longer]);
            Some(Sample { at, age: now.duration_since(at), value, rate: (elapsed > 0.0).then_some(amount / elapsed) })
        });
        samples.collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<V> Reading<'_, V> {
    pub(in crate::storage) fn labels(&self) -> BTreeMap<String, Value> {
        let quantile = self.quantile.map(|quantile| ("quantile".to_owned(), quantile.into()));
        iter::chain(labels(self.point.attributes), quantile).collect()
    }
}

pub(super) fn origin(resource: &BTreeMap<String, Value>) -> ServiceIdentity { ServiceIdentity::find(|key| resource.get(key)?.as_str().filter(|value| !value.is_empty())) }

// --- [COLLECTION]

impl Selection<'_> {
    pub(super) async fn series<V: Send>(
        &self,
        snapshot: &mut Transaction<'static, Sqlite>,
        metrics: &[&str],
        limit: usize,
        read: impl for<'batch> Fn(Point<'batch>) -> Vec<Reading<'batch, V>> + Send + Sync,
    ) -> Result<(Vec<Series<V>>, u64), StoreError> {
        let (filter, period) = (BatchFilter { signal: Some(Signal::Metrics), ..BatchFilter::default() }, Timestamp::from(self.since)..=Timestamp::from(self.until));
        let batches = self.batches(snapshot, &filter, metrics)?;
        let series = batches.try_fold(BTreeMap::new(), |series, stored| ready(Ok(with_batch(series, &stored, &period, limit, &read)))).await?;
        let omitted = series.values().filter(|series| series.is_none()).count() as u64;
        Ok((series.into_values().flatten().collect(), omitted))
    }
}

fn with_batch<V>(
    mut series: BTreeMap<String, Option<Series<V>>>,
    StoredBatch { sequence, received, batch, .. }: &StoredBatch,
    period: &RangeInclusive<Timestamp>,
    limit: usize,
    read: &impl for<'batch> Fn(Point<'batch>) -> Vec<Reading<'batch, V>>,
) -> BTreeMap<String, Option<Series<V>>> {
    for (resource, metric) in batch.metrics() {
        let resource = labels(resource);
        for reading in points(metric).flat_map(read) {
            let attributes = reading.labels();
            let Reading { point, name, unit, instrument, value, .. } = reading;
            let at = timestamp(point.time_unix_nano).unwrap_or(*received);
            let key = serde_json::to_string(&(&name, &resource, &attributes, unit, instrument)).unwrap_or_default();
            let opened = || Some(Series { name: name.into_owned(), unit: unit.to_owned(), instrument, resource: resource.clone(), attributes, measurements: BTreeMap::new() });
            let measurement = Measurement { receipt: (*received, *sequence), start: timestamp(point.start_time_unix_nano), value };
            if period.contains(&at)
                && let Some(series) = series.entry(key).or_insert_with(opened)
            {
                match series.measurements.entry(at) {
                    Entry::Occupied(latest) if latest.get().receipt >= measurement.receipt => (),
                    entry => _ = entry.insert_entry(measurement),
                }
            }
        }
    }
    series.values_mut().skip(limit).for_each(|surplus| *surplus = None);
    series
}

// --- [QUERIES]

impl Filter for SeriesFilter {
    type Record = StoredSeries;

    const KIND: QueryKind = QueryKind::Series;

    async fn read(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<StoredSeries>, StoreError> {
        let Self { metric, step } = &query.filter;
        let (mut snapshot, selection) = store.select(query, now, Scope { after: query.after, .. }).await?;
        let [since, until] = [selection.since, selection.until].map(Timestamp::from);
        let step = step.map_or_else(|| until.duration_since(since).as_nanos() + 1, |step| step.as_nanos());
        (step > 0).ok_or_else(|| StoreError::Query("a step is longer than zero".to_owned()))?;
        let (limit, metrics) = (query.limit().get() as usize, metric.as_deref().into_iter().flat_map(families).collect::<Vec<_>>());
        let read = selection.series(&mut snapshot, &metrics, limit, |point| {
            point.readings().filter(|reading| metric.as_deref().is_none_or(|metric| reading.name == metric || reading.point.metric.name == metric)).collect()
        });
        let (series, omitted) = read.await?;
        let records = series.into_iter().map(|series| {
            let samples = series.samples(since, step, now);
            let Series { name, unit, instrument, resource, attributes, .. } = series;
            StoredSeries { name, unit, instrument, resource, attributes, samples }
        });
        let records = records.collect::<Vec<_>>();
        let total = records.len() as u64 + omitted;
        Ok(selection.page(records, total))
    }
}

impl Filter for CopyFilter {
    type Record = CopyUsage;

    const KIND: QueryKind = QueryKind::Copies;

    async fn read(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<CopyUsage>, StoreError> {
        let (mut snapshot, selection) = store.select(query, now, Scope { .. }).await?;
        let copies = sqlx::query_as::<_, ServiceIdentity>(include_str!("copies.sql")).bind(selection.parameters(&query.filter)?);
        let copies = copies.bind(query.after.unwrap_or_default()).fetch_all(&mut *snapshot).await?;
        let (since, metric) = (selection.since.into(), query.filter.metric.as_str());
        let metrics = families(metric).collect::<Vec<_>>();
        let (series, _) = selection.series(&mut snapshot, &metrics, usize::MAX, |point| point.readings().filter(|reading| reading.name == metric).collect()).await?;
        let mut readings = BTreeMap::<_, Vec<_>>::new();
        for series in &series {
            let copy = ServiceIdentity { session: None, instance: None, version: None, ..origin(&series.resource) };
            readings.entry(copy).or_default().extend(series.samples(since, 1, now).pop());
        }
        let unit = series.first().map_or_default(|series| series.unit.clone());
        let usage = copies.into_iter().map(|service| {
            let reading = readings.get(&service).and_then(|parts| total(parts));
            CopyUsage { service, unit: unit.clone(), reading }
        });
        let (usage, limit) = (usage.collect::<Vec<_>>(), query.limit().get() as usize);
        let count = usage.len() as u64;
        Ok(selection.page(usage.into_iter().take(limit).collect(), count))
    }
}

fn total(parts: &[Sample]) -> Option<Sample> {
    let latest = parts.iter().max_by_key(|part| part.at)?;
    let sum = |measure: fn(&Sample) -> Option<f64>| parts.iter().filter_map(measure).reduce(Add::add);
    Some(Sample { value: sum(|part| part.value), rate: sum(|part| part.rate), ..*latest })
}
