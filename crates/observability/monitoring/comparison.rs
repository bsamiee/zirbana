use core::ops::Range;
use core::time::Duration;
use core::{cmp::Ordering, f64::consts::PI, fmt};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
#[cfg(feature = "storage")]
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use serde::{Deserialize, Serialize};
#[cfg(feature = "storage")]
use zirbana_telemetry::storage::{ReleaseStatistics, RequestPeriod};

use crate::InvalidSetting;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LIMITS]

#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Deserialize, Serialize, derive_more::Display, derive_more::Into)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "Fraction between zero and one.", extend("minimum" = 0, "maximum" = 1)))]
#[serde(try_from = "f64", into = "f64")]
#[display("{}", percent(*_0))]
pub struct Share(f64);

impl Eq for Share {}

impl TryFrom<f64> for Share {
    type Error = InvalidSetting;

    fn try_from(fraction: f64) -> Result<Self, Self::Error> {
        (0.0..=1.0).contains(&fraction).then_some(Self(fraction)).ok_or_else(|| InvalidSetting::new("share", format!("is {fraction}, outside zero to one")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Deserialize, Serialize, derive_more::Display, derive_more::Into)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "Probability above zero and below one.", extend("exclusiveMinimum" = 0, "exclusiveMaximum" = 1)))]
#[serde(try_from = "f64", into = "f64")]
#[display("{}", percent(*_0))]
pub struct Probability(f64);

impl Eq for Probability {}

impl TryFrom<f64> for Probability {
    type Error = InvalidSetting;

    fn try_from(probability: f64) -> Result<Self, Self::Error> {
        (0.0 < probability && probability < 1.0).then_some(Self(probability)).ok_or_else(|| InvalidSetting::new("probability", format!("is {probability}, and has to lie between zero and one")))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "ReleaseLimits", description = "How much worse than its predecessor a release may run."))]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Limits {
    #[cfg_attr(feature = "schema", schemars(description = "Share of failed requests above that of the predecessor, such as 0.01."))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errors: Option<Share> = None,
    #[cfg_attr(feature = "schema", schemars(description = "Rise of the latency percentile over that of the predecessor, such as 0.2 for a fifth. \
        No limit below the width of the buckets that count latencies can be kept."))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency: Option<Share> = None,
    #[cfg_attr(feature = "schema", schemars(description = "Percentile that `latency` limits. Defaults to 0.95."))]
    pub percentile: Probability = Probability(0.95),
    #[cfg_attr(feature = "schema", schemars(description = "Restarts of copies that were ready before."))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restarts: Option<u32> = None,
    #[cfg_attr(feature = "schema", schemars(description = "Probability with which a release that keeps the limits is never called worse. Defaults to 0.95."))]
    pub confidence: Probability = Probability(0.95),
}

// --- [SAMPLES]

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Traffic {
    pub outcomes: Option<Outcomes>,
    pub latencies: BTreeMap<Duration, u64>,
}

impl Traffic {
    pub(crate) fn slower(&self, than: Duration) -> u64 { self.latencies.iter().filter(|&(&bound, _)| bound > than).map(|(_, requests)| requests).sum() }

    fn is_divided_at(&self, bound: Duration) -> bool { bound.is_zero() || self.latencies.range(bound..).next().is_none_or(|(&next, &requests)| next == bound || requests == 0) }
}

#[cfg(feature = "storage")]
impl From<&RequestPeriod> for Traffic {
    fn from(period: &RequestPeriod) -> Self {
        let bound = |seconds: f64| Duration::try_from_secs_f64(seconds.max(0.0)).unwrap_or(Duration::MAX);
        let joined = |bucket: (Duration, u64), next: (Duration, u64)| if bucket.0 == next.0 { Ok((bucket.0, bucket.1 + next.1)) } else { Err((bucket, next)) };
        Self {
            outcomes: period.outcomes.map(|outcomes| Outcomes { succeeded: outcomes.succeeded, failed: outcomes.failed }),
            latencies: period.latencies.buckets().map(|(seconds, requests)| (bound(seconds), requests)).coalesce(joined).collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Outcomes {
    pub succeeded: u64,
    pub failed: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Requests {
    Unserved,
    #[default]
    Unread,
    Periods(NEVec<Traffic>),
}

impl FromIterator<Traffic> for Requests {
    fn from_iter<I: IntoIterator<Item = Traffic>>(periods: I) -> Self { NEVec::try_from_vec(periods.into_iter().collect()).map_or(Self::Unread, Self::Periods) }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sample {
    pub requests: Requests,
    pub restarts: Option<u64>,
}

impl Sample {
    #[cfg(feature = "storage")]
    #[must_use]
    pub fn since(release: &ReleaseStatistics, from: Timestamp) -> Self {
        let periods = release.periods.iter().filter(|period| period.since >= from).map(Traffic::from);
        Self { requests: periods.collect(), restarts: release.restarts.range(from..).map(|(_, restarts)| *restarts).reduce(u64::saturating_add) }
    }

    fn is_served(&self) -> bool { self.requests != Requests::Unserved }

    const fn periods(&self) -> Option<&NEVec<Traffic>> {
        match &self.requests {
            Requests::Periods(periods) => Some(periods),
            Requests::Unserved | Requests::Unread => None,
        }
    }

    fn failures(&self) -> Option<Periods> {
        let trials = self.periods()?.iter().map(|period| period.outcomes.map(|Outcomes { succeeded, failed }| Trials::new(succeeded + failed, failed)));
        Some(Periods::new(&trials.collect::<Option<Vec<_>>>()?))
    }

    fn slower<const SAMPLES: usize>(samples: [&Self; SAMPLES]) -> Option<Vec<(Duration, [Periods; SAMPLES])>> {
        let read = samples.try_map(Self::periods)?;
        let periods = || read.iter().flat_map(|periods| periods.iter());
        let bounds = periods().flat_map(|period| period.latencies.keys().copied()).filter(|&bound| bound < Duration::MAX).chain([Duration::ZERO]).collect::<BTreeSet<_>>();
        let slower = |periods: &NEVec<Traffic>, than| Periods::new(&periods.iter().map(|period| Trials::new(period.latencies.values().sum(), period.slower(than))).collect_vec());
        let common = bounds.into_iter().filter(|&bound| periods().all(|period| period.is_divided_at(bound)));
        Some(common.map(|bound| (bound, read.map(|periods| slower(periods, bound)))).collect())
    }

    fn always_fails(&self) -> bool { self.failures().is_some_and(|Periods { all, .. }| all.count > 0.0 && all.failures >= all.count) }
}

// --- [TRIALS]

#[derive(Clone, Copy, Default)]
struct Trials {
    count: f64,
    failures: f64,
    squares: f64,
}

impl Trials {
    #[expect(clippy::cast_precision_loss, reason = "Shares of more than 2^53 requests are estimates")]
    const fn new(count: u64, failures: u64) -> Self { Self { count: count as f64, failures: failures as f64, squares: count as f64 * count as f64 } }

    const fn with(self, times: f64, Self { count, failures, squares }: Self) -> Self {
        Self { count: times.mul_add(count, self.count), failures: times.mul_add(failures, self.failures), squares: times.mul_add(squares, self.squares) }
    }

    fn thinned(self, share: f64) -> Self { Self { count: self.count * share, failures: self.failures * share, squares: self.squares * share.powi(2) } }

    fn excess(self, share: f64) -> f64 { share.mul_add(-self.count, self.failures) }

    fn nearest(self, limit: f64, correlation: f64, evidence: f64) -> f64 {
        let dispersion = correlation.mul_add(self.squares / self.count - 1.0, 1.0).max(1.0);
        let [failures, successes] = [self.failures, self.count - self.failures].map(|trials| trials / dispersion);
        let [mixed, others, total] = [failures + 0.5, successes + 0.5, failures + successes + 1.0].map(|trials| trials.ln_gamma().0);
        let admits = |share: f64| {
            let likelihood = [(failures, share.ln()), (successes, (-share).ln_1p())].into_iter().filter(|(trials, _)| *trials > 0.0).map(|(trials, logarithm)| trials * logarithm).sum::<f64>();
            mixed + others - total - PI.ln() - likelihood < evidence
        };
        let observed = (self.failures / self.count).max(0.0);
        let narrowed = (0..f64::MANTISSA_DIGITS).fold((observed, limit), |(admitted, refused), _| {
            let middle = f64::midpoint(admitted, refused);
            if admits(middle) { (middle, refused) } else { (admitted, middle) }
        });
        narrowed.1
    }
}

#[derive(Clone, Copy)]
struct Periods {
    all: Trials,
    worst: Trials,
    correlation: f64,
}

impl Periods {
    #[expect(clippy::cast_precision_loss, reason = "Periods are counted in thousands at most")]
    fn new(periods: &[Trials]) -> Self {
        let served = periods.iter().filter(|period| period.count > 0.0);
        let all = served.clone().fold(Trials::default(), |all, &period| all.with(1.0, period));
        let share = all.failures / all.count;
        let worst = served.clone().max_by(|one, other| one.excess(share).total_cmp(&other.excess(share))).copied().unwrap_or_default();
        let number = served.clone().count() as f64;
        let deviation = served.map(|period| period.excess(share).powi(2)).sum::<f64>() / (share * (1.0 - share)) * number / (number - 1.0);
        let correlation = match all.failures.total_cmp(&0.0) {
            _ if number < 2.0 => 1.0,
            Ordering::Greater if all.failures < all.count => ((deviation - all.count) / (all.squares - all.count).max(1.0)).clamp(0.0, 1.0),
            _ => 0.0,
        };
        Self { all, worst, correlation }
    }

    fn interval(self, correlation: f64, evidence: f64) -> Interval<f64> {
        Interval { low: self.all.with(-1.0, self.worst).nearest(0.0, correlation, evidence), high: self.all.nearest(1.0, correlation, evidence) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Interval<T> {
    pub low: T,
    pub high: T,
}

// --- [VERDICTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
pub enum Signal {
    Errors,
    Latency,
    Restarts,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "signal", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Measure {
    Errors { candidate: Interval<f64>, stable: Interval<f64>, limit: Share },
    Latency { percentile: Probability, candidate: Interval<Duration>, stable: Interval<Duration>, limit: Share },
    Restarts { candidate: u64, limit: u32 },
}

impl fmt::Display for Measure {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shares = |Interval { low, high }: Interval<f64>| format!("{} to {}", percent(low), percent(high));
        let latencies = |Interval { low, high }: Interval<Duration>| match high {
            Duration::MAX => format!("{} or more", rounded(low)),
            _ => format!("{} to {}", rounded(low), rounded(high)),
        };
        match self {
            Self::Errors { candidate, stable, limit } => write!(out, "{} of requests failed, {} before, {limit} more allowed", shares(*candidate), shares(*stable)),
            Self::Latency { percentile, candidate, stable, limit } => write!(out, "{percentile} of requests took {}, {} before, {limit} more allowed", latencies(*candidate), latencies(*stable)),
            Self::Restarts { candidate, limit } => write!(out, "{candidate} restarts, {limit} allowed"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum Gap {
    #[display("nobody read the {_0} of both releases")]
    Unread(Signal),
    #[display("{_0}, and more requests have to decide")]
    Undecided(Measure),
    #[display("{_0}, and the buckets of the histogram are too wide for this limit")]
    Coarse(Measure),
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum Verdict {
    Within(Vec<Measure>),
    Exceeded(#[cfg_attr(feature = "schema", schemars(with = "Vec<Measure>"))] NEVec<Measure>),
    Inconclusive(#[cfg_attr(feature = "schema", schemars(with = "Vec<Gap>"))] NEVec<Gap>),
}

impl From<Gap> for Verdict {
    fn from(gap: Gap) -> Self { Self::Inconclusive(nev![gap]) }
}

impl FromIterator<Self> for Verdict {
    fn from_iter<I: IntoIterator<Item = Self>>(verdicts: I) -> Self {
        verdicts.into_iter().fold(Self::Within(Vec::new()), |joined, verdict| match (joined, verdict) {
            (Self::Exceeded(mut measures), Self::Exceeded(more)) => {
                measures.extend(more);
                Self::Exceeded(measures)
            }
            (exceeded @ Self::Exceeded(_), _) | (_, exceeded @ Self::Exceeded(_)) => exceeded,
            (Self::Inconclusive(mut gaps), Self::Inconclusive(more)) => {
                gaps.extend(more);
                Self::Inconclusive(gaps)
            }
            (gaps @ Self::Inconclusive(_), Self::Within(_)) | (Self::Within(_), gaps @ Self::Inconclusive(_)) => gaps,
            (Self::Within(measures), Self::Within(more)) => Self::Within([measures, more].concat()),
        })
    }
}

impl fmt::Display for Verdict {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Within(measures) => write!(out, "within limits: {}", measures.iter().format("; ")),
            Self::Exceeded(measures) => write!(out, "above limits: {}", measures.iter().format("; ")),
            Self::Inconclusive(gaps) => write!(out, "undecided: {}", gaps.iter().format("; ")),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Limits {
    #[must_use]
    pub fn compare(&self, programs: &[(Option<&Sample>, &Sample)]) -> Verdict {
        let unread = Sample::default();
        let programs: &[_] = if programs.is_empty() { &[(Some(&unread), &unread)] } else { programs };
        let limits = self.among(programs.iter().filter(|(_, candidate)| candidate.is_served()).count());
        programs.iter().flat_map(|&(stable, candidate)| limits.judge(stable, candidate)).flatten().collect()
    }

    fn judge(&self, stable: Option<&Sample>, candidate: &Sample) -> [Option<Verdict>; 3] {
        let (before, after) = (stable.filter(|sample| sample.is_served()), Some(candidate).filter(|sample| sample.is_served()));
        let errors = self.errors.zip(after).map(|(limit, after)| match (before.map(Sample::failures), after.failures()) {
            (None, Some(after)) => self.failures(limit, None, after),
            (Some(Some(before)), Some(after)) => self.failures(limit, Some(before), after),
            (Some(None), _) | (_, None) => Gap::Unread(Signal::Errors).into(),
        });
        let latency = before
            .zip(after)
            .and_then(|(before, after)| Some((self.latency_beside(before)?, before, after)))
            .map(|(limit, before, after)| Sample::slower([before, after]).map_or_else(|| Gap::Unread(Signal::Latency).into(), |slower| self.slowness(limit, &slower)));
        let restarts = self.restarts.map(|limit| match candidate.restarts.map(|restarts| Measure::Restarts { candidate: restarts, limit }) {
            None => Gap::Unread(Signal::Restarts).into(),
            Some(measure) if candidate.restarts <= Some(limit.into()) => Verdict::Within(vec![measure]),
            Some(measure) => Verdict::Exceeded(nev![measure]),
        });
        [errors, latency, restarts]
    }

    #[must_use]
    pub fn needed(&self, stable: &[Sample], share: Share) -> Option<u32> {
        const MOST: u32 = 1 << 20;
        let served = stable.iter().filter(|sample| sample.is_served()).collect_vec();
        let limits = self.among(served.len());
        let is_enough = |sample: &Sample, count: u32| {
            #[expect(clippy::cast_precision_loss, reason = "Periods are counted in millions at most")]
            let single = sample.periods().map_or(1.0, |periods| 1.0 / periods.len().get() as f64);
            let periods = |before: Periods, share: f64| {
                let worst = Trials::default().with(single, before.all).thinned(share);
                Periods { all: worst.with(f64::from(count) - 1.0, worst), worst, ..before }
            };
            let beside = |before: Periods| [Periods { all: before.all.with(1.0, periods(before, 1.0 - share.0).all), ..before }, periods(before, share.0)];
            let errors = limits.errors.map(|limit| {
                let [stable, candidate] = beside(sample.failures()?);
                Some(limits.failures(limit, Some(stable), candidate))
            });
            let latency = limits.latency_beside(sample).map(|limit| {
                let slower = Sample::slower([sample])?.into_iter().map(|(bound, [stable])| (bound, beside(stable)));
                Some(limits.slowness(limit, &slower.collect_vec()))
            });
            [errors, latency].into_iter().flatten().all(|verdict| matches!(verdict, Some(Verdict::Within(_))))
        };
        let is_awaited = !served.is_empty() && (self.errors.is_some() || self.latency.is_some());
        is_awaited.then(|| partition_point(1..MOST, |count| !served.iter().all(|sample| is_enough(sample, count)))).filter(|&count| count < MOST)
    }

    fn among(&self, programs: usize) -> Self {
        let programs = u32::try_from(programs.max(1)).unwrap_or(u32::MAX);
        Self { confidence: Probability(1.0 - (1.0 - self.confidence.0) / f64::from(programs)), ..*self }
    }

    fn latency_beside(&self, stable: &Sample) -> Option<Share> { self.latency.filter(|_| !stable.always_fails()) }

    fn evidence(&self, has_stable: bool) -> f64 {
        let compared = u8::from(self.errors.is_some()) + u8::from(self.latency.is_some() && has_stable);
        (f64::from(compared * (1 + u8::from(has_stable))) / (1.0 - self.confidence.0)).ln()
    }

    fn failures(&self, limit: Share, stable: Option<Periods>, candidate: Periods) -> Verdict {
        let interval = |periods: Periods| periods.interval(stable.unwrap_or(candidate).correlation, self.evidence(stable.is_some()));
        let (before, after) = (stable.map_or(Interval { low: 0.0, high: 0.0 }, interval), interval(candidate));
        let measure = Measure::Errors { candidate: after, stable: before, limit };
        match (candidate.all.count > 0.0 && after.high <= before.low + limit.0, after.low > before.high + limit.0) {
            (true, _) => Verdict::Within(vec![measure]),
            (false, true) => Verdict::Exceeded(nev![measure]),
            (false, false) => Gap::Undecided(measure).into(),
        }
    }

    fn slowness(&self, limit: Share, slower: &[(Duration, [Periods; 2])]) -> Verdict {
        const NOTICEABLE: Duration = Duration::from_millis(1);
        let (left, raised) = (1.0 - self.percentile.0, |latency: Duration| Duration::try_from_secs_f64(latency.as_secs_f64() * (1.0 + limit.0)).unwrap_or(Duration::MAX));
        let hides = |Interval { low, high }: Interval<Duration>| raised(low) < high && high.saturating_sub(low) > NOTICEABLE;
        let shares = slower.iter().map(|&(bound, [stable, candidate])| {
            let [before, after] = [stable, candidate].map(|periods| periods.interval(stable.correlation, self.evidence(true)));
            ((bound, before), (bound, after))
        });
        let buckets = <[Vec<_>; 2]>::from(shares.unzip()).map(|shares| {
            let bucket = |end: fn(Interval<f64>) -> f64| {
                let place = shares.iter().position(|&(_, share)| end(share) <= left).unwrap_or(shares.len());
                let edge = |place: Option<usize>, beyond| place.and_then(|place| shares.get(place)).map_or(beyond, |&(bound, share)| (bound, end(share)));
                let (from, to) = (edge(place.checked_sub(1), (Duration::ZERO, 1.0)), edge(Some(place), (Duration::MAX, 0.0)));
                (Interval { low: from.0, high: to.0 }, between(from, to, left))
            };
            [bucket(|share| share.low), bucket(|share| share.high)]
        });
        let [before, after] = buckets.map(|[(first, fastest), (last, slowest)]| Interval { low: if hides(first) { first.low } else { fastest }, high: if hides(last) { last.high } else { slowest } });
        let is_coarse = buckets.iter().all(|[(first, _), (last, _)]| first == last) && buckets.iter().any(|&[(bucket, _), _]| hides(bucket));
        let measure = Measure::Latency { percentile: self.percentile, candidate: after, stable: before, limit };
        match (after.low > raised(before.high), after.high <= raised(before.low)) {
            (true, _) => Verdict::Exceeded(nev![measure]),
            (false, true) => Verdict::Within(vec![measure]),
            (false, false) if is_coarse => Gap::Coarse(measure).into(),
            (false, false) => Gap::Undecided(measure).into(),
        }
    }
}

fn partition_point(Range { start, end }: Range<u32>, precedes: impl Fn(u32) -> bool + Copy) -> u32 {
    let middle = u32::midpoint(start, end);
    match start < end {
        true if precedes(middle) => partition_point(middle + 1..end, precedes),
        true => partition_point(start..middle, precedes),
        false => start,
    }
}

fn between((floor, above): (Duration, f64), (bound, below): (Duration, f64), share: f64) -> Duration {
    let seconds = ((above - share) / (above - below)).mul_add(bound.saturating_sub(floor).as_secs_f64(), floor.as_secs_f64());
    Duration::try_from_secs_f64(seconds).unwrap_or(bound)
}

fn percent(share: f64) -> String { format!("{}%", (share * 1.0e4).round() / 1.0e2) }

fn rounded(latency: Duration) -> String { format!("{latency:.1?}") }
