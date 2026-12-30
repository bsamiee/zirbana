use core::{fmt, iter, ops::Add, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use sqlx::{Transaction, types::Json};
use sqlx_sqlite::Sqlite;

use super::requests::{Requests, duration};
use super::series::{Increase, Series, origin};
use super::{Filter, Page, Query, QueryKind, ROUTE_TARGET, Scope, Selection, field, list};
use crate::metrics::Histogram;
use crate::storage::database::UnixNanos;
use crate::storage::{StoreError, TelemetryStore};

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
    pub source: Option<RequestSource>,
    pub periods: Vec<RequestPeriod>,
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
        let compared = releases.map(|release| if release.source == first { release } else { Self { source: None, periods: Vec::new(), ..release } }).collect_vec();
        let bounds = compared.iter().flat_map(|release| &release.periods).map(|period| period.latencies.clone()).sum::<Histogram>();
        let aligned = compared.into_iter().map(|release| {
            let periods = release.periods.into_iter().map(|period| RequestPeriod { latencies: period.latencies.with_bounds_of(&bounds), ..period });
            Self { periods: periods.collect(), ..release }
        });
        aligned.collect()
    }

    fn with(self, other: Self) -> Self {
        let periods = match (self.source, other.source) {
            (None, _) => other.periods,
            (Some(own), Some(source)) if own == source => {
                let periods = self.periods.into_iter().merge_join_by(other.periods, |one, more| one.since.cmp(&more.since));
                periods.map(|pair| pair.reduce(Add::add)).collect()
            }
            (Some(_), _) => {
                let (own, readings) = (&self.periods, &other.periods);
                let read = stretches(readings, |next, end| next <= end);
                let stated = stretches(iter::chain(own, readings), |next, end| next < end).into_iter().flat_map(|(after, through)| {
                    let unread = within(own, after, through);
                    let is_covered = read.get(read.partition_point(|(_, end)| *end < through)).is_some_and(|(first, _)| *first <= after);
                    let is_known = is_covered && unread.last().is_some_and(|last| last.since == through) && unread.iter().all(|period| period.outcomes.is_none());
                    let earlier = iter::once(after).chain(unread.iter().map(|period| period.since));
                    iter::zip(earlier, unread).filter(move |_| is_known).filter_map(move |(earlier, period)| {
                        let counts = within(readings, earlier, period.since).iter().try_fold(Outcomes::default(), |sum, reading| Some(sum + reading.outcomes?));
                        Some((period.since, counts?))
                    })
                });
                let stated = stated.collect::<BTreeMap<_, _>>();
                self.periods.into_iter().map(|period| RequestPeriod { outcomes: period.outcomes.or_else(|| stated.get(&period.since).copied()), ..period }).collect()
            }
        };
        let restarts = iter::chain(self.restarts, other.restarts).into_grouping_map().sum().into_iter().collect();
        Self { deployment: self.deployment, latest: self.latest.max(other.latest), source: self.source.or(other.source), periods, restarts }
    }
}

impl fmt::Display for ReleaseStatistics {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let outcomes = self.periods.iter().filter_map(|period| period.outcomes).reduce(Add::add);
        let requests = match (&*self.periods, outcomes) {
            ([], _) => "no measured requests".to_owned(),
            (periods, None) => format!("failures unread in {} periods", periods.len()),
            (periods, Some(Outcomes { succeeded, failed })) => format!("{failed} of {} requests failed in {} periods", succeeded + failed, periods.len()),
        };
        let slowest = self.periods.iter().map(|period| period.latencies.clone()).sum::<Histogram>().quantile(0.95).map(duration);
        out.write_str(&list(" · ", [
            field("deployment", self.deployment.as_ref()),
            requests,
            field("p95", slowest),
            field("restarts", self.restarts.values().copied().reduce(Add::add)),
            field("latest", self.latest),
        ]))
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestPeriod {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub since: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub through: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub counted_after: Timestamp,
    pub outcomes: Option<Outcomes>,
    pub latencies: Histogram,
}

impl Add for RequestPeriod {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        let outcomes = self.outcomes.zip(other.outcomes).map(|(outcomes, more)| outcomes + more);
        let counted_after = self.counted_after.min(other.counted_after);
        Self { since: self.since.min(other.since), through: self.through.max(other.through), counted_after, outcomes, latencies: self.latencies + other.latencies }
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "RequestOutcomes"))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcomes {
    pub succeeded: u64,
    pub failed: u64,
}

impl Add for Outcomes {
    type Output = Self;

    fn add(self, other: Self) -> Self { Self { succeeded: self.succeeded.saturating_add(other.succeeded), failed: self.failed.saturating_add(other.failed) } }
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

    fn period(self, through: Timestamp, Increase { prior, begun, amount: Requests { count, failed, unknown, successes, .. } }: Increase<Requests>) -> RequestPeriod {
        let before = |at| self.start(at).saturating_sub(SignedDuration::from_nanos(self.nanos)).unwrap_or(Timestamp::MIN);
        let (latest, unread) = (before(through), begun.map(before).max(prior.map(|prior| self.start(prior))));
        let counted_after = unread.map_or(latest, |last| last.min(latest));
        RequestPeriod { since: self.start(through), through, counted_after, outcomes: (unknown == 0).then(|| Outcomes { succeeded: count.saturating_sub(failed), failed }), latencies: successes }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn within(periods: &[RequestPeriod], after: Timestamp, through: Timestamp) -> &[RequestPeriod] {
    let [start, end] = [after, through].map(|at| periods.partition_point(|period| period.since <= at));
    periods.get(start..end).unwrap_or_default()
}

fn stretches<'periods>(periods: impl IntoIterator<Item = &'periods RequestPeriod>, is_joined: impl Fn(Timestamp, Timestamp) -> bool) -> Vec<(Timestamp, Timestamp)> {
    let held = periods.into_iter().map(|period| (period.counted_after, period.since)).sorted_unstable();
    held.coalesce(|stretch, next| if is_joined(next.0, stretch.1) { Ok((stretch.0, stretch.1.max(next.1))) } else { Err((stretch, next)) }).collect()
}

impl Series<Histogram> {
    fn source(&self) -> RequestSource { if self.is_forwarded() || self.resource.contains_key(ROUTE_TARGET) { RequestSource::Proxy } else { RequestSource::App } }
}

impl Series<f64> {
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "Growth of a counter of restarts is a small whole number")]
    fn restarts(&self, steps: Steps) -> BTreeMap<Timestamp, u64> {
        let zero = self.measurements.iter().find_map(|(at, measurement)| Some((*at, measurement.value?))).filter(|(_, count)| *count == 0.0);
        let grown = self.increases(steps.since).into_iter().map(|(at, increase)| (at, increase.amount));
        zero.into_iter().chain(grown).map(|(at, restarts)| (steps.start(at), restarts as u64)).into_grouping_map().sum().into_iter().collect()
    }
}

impl Selection<'_> {
    fn release<V>(&self, series: &Series<V>) -> ReleaseStatistics {
        let deployment = self.deployment.and_then(|_| origin(&series.resource).deployment);
        ReleaseStatistics { deployment, latest: series.measurements.last_key_value().map(|(at, _)| *at), ..ReleaseStatistics::default() }
    }

    async fn request_statistics(&self, snapshot: &mut Transaction<'static, Sqlite>, filter: &ReleaseFilter, steps: Steps) -> Result<Vec<(i64, ReleaseStatistics)>, StoreError> {
        let series = self.request_series(snapshot).await?;
        let measured = series.iter().map(|series| {
            let periods = series.requests(steps.since).map(|(at, increase)| steps.period(at, increase));
            let periods = periods.into_grouping_map_by(|period| period.since).reduce(|period, _, next| period + next).into_values().sorted_by_key(|period| period.since);
            (series.latest_batch(), ReleaseStatistics { source: Some(series.source()), periods: periods.collect(), ..self.release(series) })
        });
        let measured = measured.collect_vec();
        let releases = ReleaseStatistics::joined(measured.iter().map(|(_, part)| part.clone()));
        if !releases.is_empty() && releases.iter().flat_map(|release| &release.periods).all(|period| period.outcomes.is_some()) {
            return Ok(measured);
        }
        let spans = sqlx::query_as::<_, (Option<String>, i64, UnixNanos, u64, u64, Json<Vec<u64>>)>(include_str!("releases.sql"));
        let rows = spans.bind(self.parameters(filter)?).bind(steps.nanos).fetch_all(&mut **snapshot).await?;
        let traced = rows.into_iter().map(|(deployment, batch, through, count, failed, Json(durations))| {
            let amount = Requests { count, failed, successes: durations.into_iter().map(Duration::from_nanos).collect(), ..Requests::default() };
            let period = steps.period(through.into(), Increase { prior: None, begun: None, amount });
            (batch, ReleaseStatistics { deployment, latest: Some(period.through), source: Some(RequestSource::Spans), periods: vec![period], ..ReleaseStatistics::default() })
        });
        Ok(measured.into_iter().chain(traced).collect())
    }
}

impl Filter for ReleaseFilter {
    type Record = ReleaseStatistics;

    const KIND: QueryKind = QueryKind::Releases;

    async fn read(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<ReleaseStatistics>, StoreError> {
        let Self { baseline, target, step } = &query.filter;
        let nanos = i64::try_from(step.unwrap_or(SignedDuration::from_mins(1)).as_nanos()).unwrap_or(i64::MAX);
        (nanos > 0).ok_or_else(|| StoreError::Query("a step is longer than zero".to_owned()))?;
        let (mut snapshot, selection) = store.select(query, now, Scope { baseline: baseline.as_deref(), target: target.as_deref(), .. }).await?;
        let steps = Steps { since: selection.since.into(), nanos };

        let requested = selection.request_statistics(&mut snapshot, &query.filter, steps).await?;
        let (counters, _) = selection.series(&mut snapshot, &["container.restarts"], usize::MAX, |point| point.readings().collect()).await?;
        let restarted = counters.iter().map(|series| (series.latest_batch(), ReleaseStatistics { restarts: series.restarts(steps), ..selection.release(series) }));
        let parts = requested.into_iter().chain(restarted).collect_vec();
        let arrived = query.after.map(|after| parts.iter().filter(|(batch, _)| *batch > after).map(|(_, part)| part.deployment.clone()).collect::<BTreeSet<_>>());
        let deployments = iter::once(query.origin.deployment.clone()).chain(baseline.clone().map(Some));
        let named = deployments.map(|deployment| ReleaseStatistics { deployment, ..ReleaseStatistics::default() });
        let mut releases = ReleaseStatistics::joined(named.chain(parts.into_iter().map(|(_, part)| part)));
        releases.retain(|release| arrived.as_ref().is_none_or(|arrived| arrived.contains(&release.deployment)));
        let total = releases.len() as u64;
        Ok(selection.page(releases, total))
    }
}
