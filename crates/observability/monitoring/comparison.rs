use core::cmp::Ordering;
use core::f64::consts::PI;
use core::{fmt, ops::Range, time::Duration};

use itertools::{Either, Itertools, chain};
#[cfg(feature = "storage")]
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
#[cfg(feature = "storage")]
use zirbana_telemetry::storage::ReleaseStatistics;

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

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sample {
    pub requests: Option<Vec<Traffic>> = Some(Vec::new()),
    pub restarts: Option<u64>,
}

impl Sample {
    #[cfg(feature = "storage")]
    pub fn since(release: &ReleaseStatistics, from: Timestamp) -> Self {
        let periods = release.periods.range(from..).map(|(_, period)| period.traffic.clone());
        Self { requests: Some(periods.collect()), restarts: release.restarts.range(from..).map(|(_, restarts)| *restarts).reduce(u64::saturating_add) }
    }

    fn failures(&self) -> Option<Periods> {
        let trials = self.requests.iter().flatten().map(|period| period.outcomes.known().map(|outcomes| Trials::new(outcomes.total(), outcomes.failed)));
        Periods::new(&trials.collect::<Option<Vec<_>>>()?)
    }

    fn latencies(&self) -> impl Iterator<Item = &Histogram> { self.requests.iter().flatten().map(|period| &period.latencies) }

    fn slower_than(&self, bound: Option<f64>) -> Option<Vec<Trials>> {
        let trials = self.latencies().map(|latencies| Some(Trials::new(latencies.count(), latencies.count() - bound.map_or(Some(0), |bound| latencies.exact(bound))?)));
        trials.collect()
    }

    fn slower<const SAMPLES: usize>(samples: [&Self; SAMPLES]) -> Option<Vec<(Duration, [Periods; SAMPLES])>> {
        let bounds = samples.into_iter().flat_map(Self::latencies).flat_map(Histogram::buckets).map(|(bound, _)| bound).filter(|bound| *bound > 0.0 && bound.is_finite());
        let known = chain!([None], bounds.sorted_by(f64::total_cmp).dedup().map(Some)).filter_map(|bound| Some((bound, samples.try_map(|sample| sample.slower_than(bound))?)));
        let latency = |seconds: Option<f64>| seconds.map_or(Duration::ZERO, |seconds| Duration::try_from_secs_f64(seconds).unwrap_or(Duration::MAX));
        known.map(|(bound, trials)| Some((latency(bound), trials.try_map(|trials| Periods::new(&trials))?))).collect()
    }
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
        let range = observed.min(limit).to_bits()..observed.max(limit).to_bits();
        f64::from_bits(partition_point(range, |share| admits(f64::from_bits(share)) == (observed < limit)))
    }
}

#[derive(Clone, Copy)]
struct Periods {
    all: Trials,
    worst: Trials,
    correlation: f64,
    number: f64,
}

impl Periods {
    #[expect(clippy::cast_precision_loss, reason = "Periods are counted in millions at most")]
    fn new(periods: &[Trials]) -> Option<Self> {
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
        (!periods.is_empty()).then_some(Self { all, worst, correlation, number: periods.len() as f64 })
    }

    fn repeated(self, times: f64, share: f64) -> Self {
        let Trials { count, failures, squares } = self.all;
        let worst = Trials { count: count * share, failures: failures * share, squares: squares * share.powi(2) };
        let worst = Trials::default().with(self.number.recip(), worst);
        Self { all: worst.with(times - 1.0, worst), worst, ..self }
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

impl<T: PartialOrd + Copy> Interval<T> {
    fn exceeds(self, stable: Self, raised: impl Fn(T) -> T) -> Option<bool> {
        let is_exceeded = self.low > raised(stable.high);
        (is_exceeded || self.high <= raised(stable.low)).then_some(is_exceeded)
    }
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

impl Measure {
    fn judged(self, is_exceeded: Option<bool>, open: fn(Self) -> Gap) -> Result<(bool, Self), Gap> { is_exceeded.map(|is_exceeded| (is_exceeded, self)).ok_or_else(|| open(self)) }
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
    pub fn compare<'sample>(&self, programs: impl IntoIterator<Item = (Option<&'sample Sample>, &'sample Sample)>) -> Verdict {
        let (unread, programs) = (Sample::default(), programs.into_iter().collect_vec());
        let programs = if programs.is_empty() { vec![(Some(&unread), &unread)] } else { programs };
        let limits = self.among(programs.iter().filter(|(_, candidate)| candidate.requests.is_some()).count());
        let (measures, gaps): (Vec<_>, Vec<_>) = programs.iter().flat_map(|&(stable, candidate)| limits.judge(stable, candidate)).flatten().partition_result();
        let (exceeded, within): (Vec<_>, Vec<_>) = measures.into_iter().partition_map(|(is_exceeded, measure)| if is_exceeded { Either::Left(measure) } else { Either::Right(measure) });
        let undecided = NEVec::try_from_vec(gaps).map(Verdict::Inconclusive);
        NEVec::try_from_vec(exceeded).map(Verdict::Exceeded).or(undecided).unwrap_or(Verdict::Within(within))
    }

    pub fn needed<'sample>(&self, stable: impl IntoIterator<Item = &'sample Sample>, share: Share) -> Option<u32> {
        const MOST: u64 = 1 << 20;
        let served = stable.into_iter().filter(|sample| sample.requests.is_some()).collect_vec();
        let limits = self.among(served.len());
        let is_enough = |sample: &Sample, count: u64| {
            #[expect(clippy::cast_precision_loss, reason = "Periods are counted in millions at most")]
            let beside = |before: Periods| {
                let kept = before.repeated(count as f64, 1.0 - share.0);
                (Periods { all: before.all.with(1.0, kept.all), ..before }, before.repeated(count as f64, share.0))
            };
            let errors = limits.errors.map(|limit| {
                let (stable, candidate) = beside(sample.failures().ok_or(Gap::Unread(Signal::Errors))?);
                limits.failures(limit, Some(stable), candidate)
            });
            let latency = limits.latency_beside(sample).map(|limit| {
                let slower = Sample::slower([sample]).ok_or(Gap::Unread(Signal::Latency))?;
                limits.slowness(limit, slower.into_iter().map(|(bound, [stable])| (bound, beside(stable))))
            });
            [errors, latency].into_iter().flatten().all(|judged| matches!(judged, Ok((false, _))))
        };
        let is_awaited = !served.is_empty() && (self.errors.is_some() || self.latency.is_some());
        let needed = is_awaited.then(|| partition_point(1..MOST, |count| !served.iter().all(|sample| is_enough(sample, count))))?;
        u32::try_from(needed).ok().filter(|_| needed < MOST)
    }

    fn among(&self, programs: usize) -> Self {
        let programs = u32::try_from(programs.max(1)).unwrap_or(u32::MAX);
        Self { confidence: Probability(1.0 - (1.0 - self.confidence.0) / f64::from(programs)), ..*self }
    }

    fn judge(&self, stable: Option<&Sample>, candidate: &Sample) -> [Option<Result<(bool, Measure), Gap>>; 3] {
        let [before, after] = [stable, Some(candidate)].map(|sample| sample.filter(|sample| sample.requests.is_some()));
        let errors = self.errors.zip(after).map(|(limit, after)| {
            let read = |sample: &Sample| sample.failures().ok_or(Gap::Unread(Signal::Errors));
            self.failures(limit, before.map(read).transpose()?, read(after)?)
        });
        let latency = before.zip(after).and_then(|(before, after)| Some((self.latency_beside(before)?, [before, after]))).map(|(limit, samples)| {
            let slower = Sample::slower(samples).ok_or(Gap::Unread(Signal::Latency))?;
            self.slowness(limit, slower.into_iter().map(|(bound, periods)| (bound, periods.into())))
        });
        let restarts = self.restarts.map(|limit| {
            let candidate = candidate.restarts.ok_or(Gap::Unread(Signal::Restarts))?;
            Ok((candidate > u64::from(limit), Measure::Restarts { candidate, limit }))
        });
        [errors, latency, restarts]
    }

    fn latency_beside(&self, stable: &Sample) -> Option<Share> {
        let always_fails = stable.failures().is_some_and(|Periods { all, .. }| all.count > 0.0 && all.failures >= all.count);
        self.latency.filter(|_| !always_fails)
    }

    fn intervals(&self, stable: Option<Periods>, candidate: Periods) -> [Interval<f64>; 2] {
        let (sides, correlation) = (1 + u8::from(stable.is_some()), stable.unwrap_or(candidate).correlation);
        let compared = u8::from(self.errors.is_some()) + u8::from(self.latency.is_some() && stable.is_some());
        let evidence = (f64::from(compared * sides) / (1.0 - self.confidence.0)).ln();
        [stable.map_or(Interval { low: 0.0, high: 0.0 }, |stable| stable.interval(correlation, evidence)), candidate.interval(correlation, evidence)]
    }

    fn failures(&self, limit: Share, stable: Option<Periods>, candidate: Periods) -> Result<(bool, Measure), Gap> {
        let [before, after] = self.intervals(stable, candidate);
        let is_exceeded = after.exceeds(before, |share| share + limit.0).filter(|_| candidate.all.count > 0.0);
        Measure::Errors { candidate: after, stable: before, limit }.judged(is_exceeded, Gap::Undecided)
    }

    fn slowness(&self, limit: Share, slower: impl Iterator<Item = (Duration, (Periods, Periods))>) -> Result<(bool, Measure), Gap> {
        let (left, raised) = (1.0 - self.percentile.0, |latency: Duration| Duration::try_from_secs_f64(latency.as_secs_f64() * (1.0 + limit.0)).unwrap_or(Duration::MAX));
        let hides = |Interval { low, high }: Interval<Duration>| raised(low) < high && high.saturating_sub(low) > Duration::from_millis(1);
        let shares = slower.map(|(bound, (stable, candidate))| {
            let [before, after] = self.intervals(Some(stable), candidate);
            ((bound, before), (bound, after))
        });
        let buckets = <[Vec<_>; 2]>::from(shares.unzip()).map(|shares| {
            let bucket = |end: fn(Interval<f64>) -> f64| {
                let edges = chain!([(Duration::ZERO, 1.0)], shares.iter().map(|&(bound, share)| (bound, end(share))), [(Duration::MAX, 0.0)]);
                let ((low, above), (high, below)) = edges.tuple_windows::<(_, _)>().find(|&(_, (_, below))| below <= left).unwrap_or(((Duration::ZERO, 1.0), (Duration::MAX, 0.0)));
                let seconds = ((above - left) / (above - below)).mul_add(high.saturating_sub(low).as_secs_f64(), low.as_secs_f64());
                (Interval { low, high }, Duration::try_from_secs_f64(seconds).unwrap_or(high))
            };
            [bucket(|share| share.low), bucket(|share| share.high)]
        });
        let [before, after] = buckets.map(|[(first, fastest), (last, slowest)]| Interval { low: if hides(first) { first.low } else { fastest }, high: if hides(last) { last.high } else { slowest } });
        let is_coarse = buckets.iter().all(|[(first, _), (last, _)]| first == last) && buckets.iter().any(|&[(bucket, _), _]| hides(bucket));
        let measure = Measure::Latency { percentile: self.percentile, candidate: after, stable: before, limit };
        measure.judged(after.exceeds(before, raised), if is_coarse { Gap::Coarse } else { Gap::Undecided })
    }
}

fn partition_point(Range { start, end }: Range<u64>, precedes: impl Fn(u64) -> bool + Copy) -> u64 {
    let middle = u64::midpoint(start, end);
    match start < end {
        true if precedes(middle) => partition_point(middle + 1..end, precedes),
        true => partition_point(start..middle, precedes),
        false => start,
    }
}

fn percent(share: f64) -> String { format!("{}%", (share * 1.0e4).round() / 1.0e2) }

fn rounded(latency: Duration) -> String { format!("{latency:.1?}") }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_telemetry::{Histogram, Outcomes, Traffic};
