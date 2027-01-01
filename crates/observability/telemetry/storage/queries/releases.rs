use core::ops::{Add, Bound};
use core::{convert::identity, fmt, iter, time::Duration};
use std::collections::BTreeMap;

use itertools::{Itertools, chain};
use jiff::{SignedDuration, Timestamp};
use opentelemetry_semantic_conventions::attribute::HTTP_ROUTE;
use opentelemetry_semantic_conventions::metric::{HTTP_CLIENT_REQUEST_DURATION, HTTP_SERVER_REQUEST_DURATION};
use serde::{Deserialize, Serialize};
use sqlx::{Transaction, types::Json};
use sqlx_sqlite::Sqlite;

use super::requests::{Latency, RouteStatistics};
use super::series::{Increase, Measurement, Steps, StoredSeries, origin};
use super::{Page, Query, Selection, field, line};
use crate::storage::database::UnixNanos;
use crate::storage::{StoreError, TelemetryStore};
use crate::{Histogram, Outcomes, ServiceIdentity, Traffic};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReleaseFilter {
    pub baseline: Option<String> = None,
    pub target: Option<String> = None,
    pub step: Option<SignedDuration> = None,
}

impl ReleaseFilter {
    pub(super) async fn page(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<ReleaseStatistics>, StoreError> {
        let Self { baseline, step, .. } = &query.filter;
        let (mut snapshot, selection) = store.select(query, now, None).await?;
        let steps = selection.steps(step.or(Some(SignedDuration::from_mins(1))))?;

        let served = |Traffic { outcomes, latencies }| Traffic { outcomes, latencies: if outcomes.failed == 0 { latencies } else { Histogram::default() } };
        let measured = selection.measured(&mut snapshot, steps, served).await?.into_iter().map(|(_, release)| release).collect_vec();
        let is_judged = !measured.is_empty() && measured.iter().flat_map(|release| release.periods.values()).all(|period| period.traffic.outcomes.known().is_some());
        let traced = if is_judged { Vec::new() } else { selection.traced(&mut snapshot, steps).await? };
        let (counters, _) = selection.series(&mut snapshot, &["container.restarts"], usize::MAX, |point| point.readings().collect()).await?;
        let restarted = counters.iter().map(|series| ReleaseStatistics { restarts: series.restarts(steps), ..selection.release(series) });
        let named = iter::once(query.origin.deployment.clone()).chain(baseline.clone().map(Some)).map(|deployment| ReleaseStatistics { deployment, ..ReleaseStatistics::default() });
        let mut releases = ReleaseStatistics::joined(chain!(named, measured, traced, restarted));
        releases.retain(|release| query.after.is_none_or(|after| release.latest_batch > after));
        Ok(selection.page(releases, 0))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RouteFilter {
    pub baseline: Option<String> = None,
}

impl RouteFilter {
    pub(super) async fn page(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<RouteStatistics>, StoreError> {
        let (mut snapshot, selection) = store.select(query, now, None).await?;
        let routes = selection.measured(&mut snapshot, selection.steps(None)?, identity).await?.into_iter().into_group_map();
        let records = routes.into_iter().sorted_by(|(left, _), (right, _)| left.cmp(right)).filter_map(|((service, route, method), parts)| {
            let releases = ReleaseStatistics::joined(parts);
            let latency = |deployment: Option<&str>| releases.iter().find(|release| release.deployment.as_deref() == deployment)?.latency();
            let baseline = query.filter.baseline.as_deref().and_then(|baseline| latency(Some(baseline)));
            let is_new = query.after.is_none_or(|after| releases.iter().any(|release| release.latest_batch > after));
            is_new.then(|| RouteStatistics { service, kind: "http".to_owned(), route, method, latency: latency(selection.deployment), baseline })
        });
        Ok(selection.page(records.collect(), 0))
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReleaseStatistics {
    pub deployment: Option<String>,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub latest: Option<Timestamp>,
    pub latest_batch: i64,
    pub source: Option<RequestSource>,
    #[cfg_attr(feature = "schema", schemars(with = "BTreeMap<String, RequestPeriod>"))]
    pub periods: BTreeMap<Timestamp, RequestPeriod>,
    #[cfg_attr(feature = "schema", schemars(with = "BTreeMap<String, u64>"))]
    pub restarts: BTreeMap<Timestamp, u64>,
}

impl ReleaseStatistics {
    pub fn joined(parts: impl IntoIterator<Item = Self>) -> Vec<Self> {
        let parts = parts.into_iter().collect_vec();
        let deployments = parts.iter().map(|part| part.deployment.clone()).unique().collect_vec();
        let sources = parts.into_iter().into_grouping_map_by(|part| (part.deployment.clone(), part.source)).reduce(|release, _, part| release.with(part));
        let ranked = sources.into_values().sorted_by_key(|release| release.source);
        let mut releases = ranked.into_grouping_map_by(|release| release.deployment.clone()).reduce(|release, _, part| release.with(part));
        let first = releases.values().filter_map(|release| release.source).min();
        let releases = deployments.iter().filter_map(|deployment| releases.remove(deployment));
        releases.map(|release| if release.source == first { release } else { Self { source: None, periods: BTreeMap::new(), ..release } }).collect()
    }

    fn with(self, other: Self) -> Self {
        let periods = if self.source.zip(other.source).is_some_and(|(own, source)| own != source) {
            judged_by(self.periods, &other.periods)
        } else {
            iter::chain(self.periods, other.periods).into_grouping_map().reduce(|period, _, more| period + more).into_iter().collect()
        };
        let restarts = iter::chain(self.restarts, other.restarts).into_grouping_map().sum().into_iter().collect();
        Self { deployment: self.deployment, latest: self.latest.max(other.latest), latest_batch: self.latest_batch.max(other.latest_batch), source: self.source.or(other.source), periods, restarts }
    }

    fn latency(&self) -> Option<Latency> { Latency::new(self.periods.values().map(|period| period.traffic.clone()).reduce(Add::add)?) }
}

impl fmt::Display for ReleaseStatistics {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&line([
            field("deployment", self.deployment.as_ref()),
            Some(self.latency().map_or_else(|| "no measured requests".to_owned(), |latency| latency.to_string())),
            Some(format!("{} periods", self.periods.len())),
            field("restarts", self.restarts.values().copied().reduce(Add::add)),
            field("latest", self.latest),
        ]))
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestSource {
    Proxy,
    App,
    Spans,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestPeriod {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub through: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub counted_after: Timestamp,
    #[serde(flatten)]
    pub traffic: Traffic,
}

impl Add for RequestPeriod {
    type Output = Self;

    fn add(self, other: Self) -> Self { Self { through: self.through.max(other.through), counted_after: self.counted_after.min(other.counted_after), traffic: self.traffic + other.traffic } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Steps {
    fn period(self, through: Timestamp, Increase { prior, begun, amount: traffic }: Increase<Traffic>) -> (Timestamp, RequestPeriod) {
        let before = |at: Timestamp| at.saturating_sub(self.length).unwrap_or(Timestamp::MIN);
        let counted = begun.map(before).max(prior).map_or(before(through), |counted| counted.min(before(through)));
        (self.start(through), RequestPeriod { through, counted_after: self.start(counted), traffic })
    }
}

impl StoredSeries<BTreeMap<Timestamp, Measurement<f64>>> {
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "Growth of a counter of restarts is a small whole number")]
    fn restarts(&self, steps: Steps) -> BTreeMap<Timestamp, u64> {
        let zero = self.samples.iter().find_map(|(at, measurement)| Some((*at, measurement.value?))).filter(|(_, count)| *count == 0.0);
        let grown = self.growth(steps.since).into_iter().map(|(at, increase)| (at, increase.amount));
        zero.into_iter().chain(grown).map(|(at, restarts)| (steps.start(at), restarts as u64)).into_grouping_map().sum().into_iter().collect()
    }
}

impl Selection<'_> {
    fn release<V>(&self, series: &StoredSeries<BTreeMap<Timestamp, Measurement<V>>>) -> ReleaseStatistics {
        let deployment = self.deployment.and_then(|_| origin(&series.resource).deployment);
        ReleaseStatistics { deployment, latest: series.samples.last_key_value().map(|(at, _)| *at), latest_batch: series.latest_batch(), ..ReleaseStatistics::default() }
    }

    async fn measured(
        &self,
        snapshot: &mut Transaction<'static, Sqlite>,
        steps: Steps,
        counted: fn(Traffic) -> Traffic,
    ) -> Result<Vec<((ServiceIdentity, Option<String>, Option<String>), ReleaseStatistics)>, StoreError> {
        let metrics = [HTTP_CLIENT_REQUEST_DURATION, HTTP_SERVER_REQUEST_DURATION];
        let (mut series, _) = self.series(snapshot, &metrics, usize::MAX, |point| point.distribution().into_iter().collect()).await?;
        series.retain(|series| !series.is_forwarded() || self.deployment.is_some() && series.text(HTTP_ROUTE).is_some());
        for siblings in series.chunk_by_mut(|left, right| left.name == right.name && left.resource == right.resource) {
            let readings = siblings.iter().flat_map(|series| &series.samples).map(|(at, measurement)| (*at, measurement.receipt)).collect::<BTreeMap<_, _>>();
            for series in siblings {
                let appeared = series.samples.first_key_value().map(|(at, _)| *at);
                let before = appeared.and_then(|appeared| readings.range(..appeared).next_back());
                series.samples.extend(before.map(|(at, receipt)| (*at, Measurement { receipt: *receipt, start: None, value: Some(Histogram::default()) })));
            }
        }
        let measured = series.iter().map(|series| {
            let increases = series.requests(steps.since).map(|(at, increase)| steps.period(at, Increase { amount: counted(increase.amount), ..increase }));
            let periods = increases.into_grouping_map().reduce(|period, _, next| period + next).into_iter().collect();
            let source = if series.is_forwarded() || series.resource.contains_key("route.target") { RequestSource::Proxy } else { RequestSource::App };
            (series.endpoint(self.deployment), ReleaseStatistics { source: Some(source), periods, ..self.release(series) })
        });
        Ok(measured.collect())
    }

    async fn traced(&self, snapshot: &mut Transaction<'static, Sqlite>, steps: Steps) -> Result<Vec<ReleaseStatistics>, StoreError> {
        let spans = sqlx::query_as::<_, (Option<String>, i64, UnixNanos, u64, u64, Json<Vec<u64>>)>(include_str!("releases.sql"));
        let rows = spans.bind(Json(self)).bind(i64::try_from(steps.length.as_nanos()).unwrap_or(i64::MAX)).fetch_all(&mut **snapshot).await?;
        let traced = rows.into_iter().map(|(deployment, latest_batch, through, succeeded, failed, Json(durations))| {
            let amount = Traffic { outcomes: Outcomes { succeeded, failed, .. }, latencies: durations.into_iter().map(Duration::from_nanos).collect() };
            let period = steps.period(through.into(), Increase { prior: None, begun: None, amount });
            ReleaseStatistics { deployment, latest: Some(through.into()), latest_batch, source: Some(RequestSource::Spans), periods: BTreeMap::from([period]), ..ReleaseStatistics::default() }
        });
        Ok(traced.collect())
    }
}

fn judged_by(periods: BTreeMap<Timestamp, RequestPeriod>, readings: &BTreeMap<Timestamp, RequestPeriod>) -> BTreeMap<Timestamp, RequestPeriod> {
    let read = stretches(readings, |next, end| next <= end);
    let overlapping = stretches(iter::chain(&periods, readings), |next, end| next < end).into_iter().filter(|(after, through)| {
        let is_covered = periods.contains_key(through) && read.iter().any(|(first, end)| first <= after && through <= end);
        is_covered && periods.range((Bound::Excluded(*after), Bound::Included(*through))).all(|(_, period)| period.traffic.outcomes.known().is_none())
    });
    let judged = overlapping.flat_map(|(after, through)| {
        let unread = periods.range((Bound::Excluded(after), Bound::Included(through))).map(|(since, _)| *since);
        iter::once(after).chain(unread).tuple_windows::<(_, _)>()
    });
    let counted = judged.filter_map(|(earlier, since)| {
        let counts = readings.range((Bound::Excluded(earlier), Bound::Included(since))).map(|(_, reading)| reading.traffic.outcomes);
        Some((since, counts.fold(Outcomes::default(), Add::add).known()?))
    });
    let counted = counted.collect::<BTreeMap<_, _>>();
    let judged = periods.into_iter().map(|(since, period)| {
        let outcomes = counted.get(&since).copied().unwrap_or(period.traffic.outcomes);
        (since, RequestPeriod { traffic: Traffic { outcomes, ..period.traffic }, ..period })
    });
    judged.collect()
}

fn stretches<'periods>(periods: impl IntoIterator<Item = (&'periods Timestamp, &'periods RequestPeriod)>, is_joined: impl Fn(Timestamp, Timestamp) -> bool) -> Vec<(Timestamp, Timestamp)> {
    let held = periods.into_iter().map(|(since, period)| (period.counted_after, *since)).sorted_unstable();
    held.coalesce(|stretch, next| if is_joined(next.0, stretch.1) { Ok((stretch.0, stretch.1.max(next.1))) } else { Err((stretch, next)) }).collect()
}
