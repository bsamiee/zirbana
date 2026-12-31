use core::ops::{Add, Bound};
use core::{fmt, iter, time::Duration};
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use sqlx::{Transaction, types::Json};
use sqlx_sqlite::Sqlite;

use super::requests::duration;
use super::series::{Increase, Measurement, StoredSeries, origin};
use super::{Filter, Line, Page, Query, Selection};
use crate::storage::database::UnixNanos;
use crate::storage::{StoreError, TelemetryStore};
use crate::{Histogram, Outcomes, Traffic};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReleaseFilter {
    pub baseline: Option<String>,
    pub target: Option<String>,
    pub step: Option<SignedDuration>,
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
            let read = outcomes_by(&self.periods, &other.periods);
            let periods = self.periods.into_iter().map(|(since, period)| {
                let traffic = Traffic { outcomes: read.get(&since).copied().unwrap_or(period.traffic.outcomes), ..period.traffic };
                (since, RequestPeriod { traffic, ..period })
            });
            periods.collect()
        } else {
            iter::chain(self.periods, other.periods).into_grouping_map().reduce(|period, _, more| period + more).into_iter().collect()
        };
        let restarts = iter::chain(self.restarts, other.restarts).into_grouping_map().sum().into_iter().collect();
        Self { deployment: self.deployment, latest: self.latest.max(other.latest), latest_batch: self.latest_batch.max(other.latest_batch), source: self.source.or(other.source), periods, restarts }
    }
}

impl fmt::Display for ReleaseStatistics {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let requests = self.periods.values().map(|period| period.traffic.outcomes).reduce(Add::add).map(|outcomes| format!("{outcomes} in {} periods", self.periods.len()));
        let slowest = self.periods.values().map(|period| period.traffic.latencies.clone()).sum::<Histogram>().quantile(0.95).map(duration);
        Line::new(out)
            .field("deployment", self.deployment.as_ref())
            .with([requests.unwrap_or_else(|| "no measured requests".to_owned())])
            .field("p95", slowest)
            .field("restarts", self.restarts.values().copied().reduce(Add::add))
            .field("latest", self.latest)
            .end()
    }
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

// --- [PERIODS]

#[derive(Clone, Copy)]
struct Steps {
    since: Timestamp,
    nanos: i64,
}

impl Steps {
    fn start(self, at: Timestamp) -> Timestamp {
        let passed = at.duration_since(self.since).as_nanos();
        self.since.saturating_add(SignedDuration::from_nanos_i128(passed - passed.rem_euclid(i128::from(self.nanos)))).unwrap_or(at)
    }

    fn period(self, through: Timestamp, Increase { prior, begun, amount: traffic }: Increase<Traffic>) -> (Timestamp, RequestPeriod) {
        let before = |at| self.start(at).saturating_sub(SignedDuration::from_nanos(self.nanos)).unwrap_or(Timestamp::MIN);
        let (latest, unread) = (before(through), begun.map(before).max(prior.map(|prior| self.start(prior))));
        let counted_after = unread.map_or(latest, |last| last.min(latest));
        (self.start(through), RequestPeriod { through, counted_after, traffic })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn outcomes_by(periods: &BTreeMap<Timestamp, RequestPeriod>, readings: &BTreeMap<Timestamp, RequestPeriod>) -> BTreeMap<Timestamp, Outcomes> {
    let read = stretches(readings, |next, end| next <= end);
    let overlapping = stretches(iter::chain(periods, readings), |next, end| next < end).into_iter().filter(|(after, through)| {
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
    counted.collect()
}

fn stretches<'periods>(periods: impl IntoIterator<Item = (&'periods Timestamp, &'periods RequestPeriod)>, is_joined: impl Fn(Timestamp, Timestamp) -> bool) -> Vec<(Timestamp, Timestamp)> {
    let held = periods.into_iter().map(|(since, period)| (period.counted_after, *since)).sorted_unstable();
    held.coalesce(|stretch, next| if is_joined(next.0, stretch.1) { Ok((stretch.0, stretch.1.max(next.1))) } else { Err((stretch, next)) }).collect()
}

impl StoredSeries<BTreeMap<Timestamp, Measurement<Histogram>>> {
    fn source(&self) -> RequestSource { if self.is_forwarded() || self.resource.contains_key("route.target") { RequestSource::Proxy } else { RequestSource::App } }
}

impl StoredSeries<BTreeMap<Timestamp, Measurement<f64>>> {
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "Growth of a counter of restarts is a small whole number")]
    fn restarts(&self, steps: Steps) -> BTreeMap<Timestamp, u64> {
        let zero = self.samples.iter().find_map(|(at, measurement)| Some((*at, measurement.value?))).filter(|(_, count)| *count == 0.0);
        let grown = self.growth(steps.since).into_iter().map(|(at, increase)| (at, increase.amount));
        zero.into_iter().chain(grown).map(|(at, restarts)| (steps.start(at), restarts as u64)).into_grouping_map().sum().into_iter().collect()
    }
}

impl<F: Filter> Selection<'_, F> {
    fn release<V>(&self, series: &StoredSeries<BTreeMap<Timestamp, Measurement<V>>>) -> ReleaseStatistics {
        let deployment = self.deployment.and_then(|_| origin(&series.resource).deployment);
        ReleaseStatistics { deployment, latest: series.samples.last_key_value().map(|(at, _)| *at), latest_batch: series.latest_batch(), ..ReleaseStatistics::default() }
    }

    async fn request_statistics(&self, snapshot: &mut Transaction<'static, Sqlite>, steps: Steps) -> Result<Vec<ReleaseStatistics>, StoreError> {
        let series = self.request_series(snapshot).await?;
        let measured = series.iter().map(|series| {
            let served = |Traffic { outcomes, latencies }| Traffic { outcomes, latencies: if outcomes.failed == 0 { latencies } else { Histogram::default() } };
            let periods = series
                .requests(steps.since)
                .map(|(at, increase)| steps.period(at, Increase { amount: served(increase.amount), ..increase }))
                .into_grouping_map()
                .reduce(|period, _, next| period + next);
            ReleaseStatistics { source: Some(series.source()), periods: periods.into_iter().collect(), ..self.release(series) }
        });
        let measured = measured.collect_vec();
        if !measured.is_empty() && measured.iter().flat_map(|part| part.periods.values()).all(|period| period.traffic.outcomes.known().is_some()) {
            return Ok(measured);
        }
        let spans = sqlx::query_as::<_, (Option<String>, i64, UnixNanos, u64, u64, Json<Vec<u64>>)>(include_str!("releases.sql"));
        let rows = spans.bind(Json(self)).bind(steps.nanos).fetch_all(&mut **snapshot).await?;
        let traced = rows.into_iter().map(|(deployment, latest_batch, through, succeeded, failed, Json(durations))| {
            let amount = Traffic { outcomes: Outcomes { succeeded, failed, .. }, latencies: durations.into_iter().map(Duration::from_nanos).collect() };
            let period = steps.period(through.into(), Increase { prior: None, begun: None, amount });
            ReleaseStatistics { deployment, latest: Some(through.into()), latest_batch, source: Some(RequestSource::Spans), periods: BTreeMap::from([period]), ..ReleaseStatistics::default() }
        });
        Ok(measured.into_iter().chain(traced).collect())
    }
}

impl ReleaseFilter {
    pub(super) async fn page(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<ReleaseStatistics>, StoreError> {
        let Self { baseline, step, .. } = &query.filter;
        let nanos = i64::try_from(step.unwrap_or(SignedDuration::from_mins(1)).as_nanos()).unwrap_or(i64::MAX);
        (nanos > 0).ok_or_else(|| StoreError::Query("a step is longer than zero".to_owned()))?;
        let (mut snapshot, selection) = store.select(query, now, None).await?;
        let steps = Steps { since: selection.since.into(), nanos };

        let requested = selection.request_statistics(&mut snapshot, steps).await?;
        let (counters, _) = selection.series(&mut snapshot, &["container.restarts"], usize::MAX, |point| point.readings().collect()).await?;
        let restarted = counters.iter().map(|series| ReleaseStatistics { restarts: series.restarts(steps), ..selection.release(series) });
        let named = iter::once(query.origin.deployment.clone()).chain(baseline.clone().map(Some)).map(|deployment| ReleaseStatistics { deployment, ..ReleaseStatistics::default() });
        let mut releases = ReleaseStatistics::joined(named.chain(requested).chain(restarted));
        releases.retain(|release| query.after.is_none_or(|after| release.latest_batch > after));
        Ok(selection.page(releases, 0))
    }
}
