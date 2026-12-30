use core::iter::Sum;
use core::ops::{Add, RangeInclusive};
use core::{iter, mem, time::Duration};

use opentelemetry_proto::tonic::metrics::v1::exponential_histogram_data_point::Buckets;
use opentelemetry_proto::tonic::metrics::v1::{ExponentialHistogramDataPoint, HistogramDataPoint};
use serde::{Deserialize, Serialize};

// --- [VALUES] --------------------------------------------------------------------------

const RESOLUTION: i32 = 5;

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Spacing {
    Linear,
    Logarithmic,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Estimate {
    pub value: f64,
    pub low: Option<f64>,
    pub high: Option<f64>,
}

struct Bucket {
    lower: f64,
    upper: f64,
    before: u64,
    total: u64,
}

impl Bucket {
    const fn span(&self) -> (f64, f64) {
        let start = if self.lower.is_finite() { self.lower } else { self.upper.min(0.0) };
        (start, if self.upper.is_finite() { self.upper } else { start })
    }

    #[expect(clippy::cast_precision_loss, reason = "A position inside a bucket is an estimate")]
    fn value(&self, rank: f64, spacing: Spacing) -> f64 {
        let ((start, end), fraction) = (self.span(), (rank - self.before as f64) / (self.total - self.before) as f64);
        let value = match spacing {
            Spacing::Logarithmic if start > 0.0 => start * (end / start).powf(fraction),
            Spacing::Linear | Spacing::Logarithmic => (end - start).mul_add(fraction, start),
        };
        value.clamp(start, end)
    }

    #[expect(clippy::cast_precision_loss, reason = "A position inside a bucket is an estimate")]
    fn rank(&self, bound: f64, spacing: Spacing) -> f64 {
        let (start, end) = self.span();
        let fraction = match spacing {
            Spacing::Logarithmic if start > 0.0 => (bound / start).log(end / start),
            Spacing::Linear | Spacing::Logarithmic => (bound - start) / (end - start),
        };
        let within = if self.upper.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
        ((self.total - self.before) as f64).mul_add(within, self.before as f64)
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Deserialize)]
struct Distribution {
    count: u64,
    sum: Option<f64>,
    spacing: Spacing,
    totals: Vec<(f64, u64)>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Distribution")]
pub struct Histogram {
    count: u64,
    sum: Option<f64>,
    spacing: Spacing,
    totals: Vec<(f64, u64)>,
}

impl TryFrom<Distribution> for Histogram {
    type Error = &'static str;

    fn try_from(Distribution { count, sum, spacing, totals }: Distribution) -> Result<Self, Self::Error> {
        Self::new(count, sum, spacing, totals).ok_or("the buckets of a histogram contradict each other or its count")
    }
}

impl Default for Histogram {
    fn default() -> Self { Self { count: 0, sum: Some(0.0), spacing: Spacing::Logarithmic, totals: Vec::new() } }
}

impl Histogram {
    #[must_use]
    pub fn new(count: u64, sum: Option<f64>, spacing: Spacing, totals: impl IntoIterator<Item = (f64, u64)>) -> Option<Self> {
        let totals = totals.into_iter().filter(|(bound, _)| !bound.is_infinite()).collect::<Vec<_>>();
        let is_ordered = totals.array_windows().all(|[(lower, fewer), (upper, more)]| lower < upper && fewer <= more);
        let is_counted = totals.last().is_none_or(|(bound, total)| !bound.is_nan() && *total <= count);
        (is_ordered && is_counted).then_some(Self { count, sum, spacing, totals })
    }

    pub(super) fn explicit(point: &HistogramDataPoint) -> Option<Self> {
        let HistogramDataPoint { count, sum, bucket_counts, explicit_bounds, min, max, .. } = point;
        let bounds = explicit_bounds.iter().copied().chain([f64::INFINITY]);
        let totals = cumulative(bounds.zip(bucket_counts.iter().copied()));
        let is_whole = bucket_counts.is_empty() || (bucket_counts.len() == explicit_bounds.len() + 1 && totals.last().is_some_and(|(_, total)| total == count));
        Self::new(*count, *sum, Spacing::Linear, totals).filter(|_| is_whole).map(|histogram| histogram.with_extremes(*min, *max))
    }

    pub(super) fn exponential<'point>(point: &'point ExponentialHistogramDataPoint) -> Option<Self> {
        let ExponentialHistogramDataPoint { count, sum, scale, zero_count, min, max, zero_threshold, .. } = *point;
        let side = |buckets: Option<&'point Buckets>| {
            let (offset, counts) = buckets.map_or_default(|buckets| (i64::from(buckets.offset), buckets.bucket_counts.as_slice()));
            (offset..).zip(counts.iter().copied()).map(move |(index, count)| ([index, index + 1].map(|edge| boundary(edge, scale).max(zero_threshold)), count))
        };
        let above = side(point.positive.as_ref()).flat_map(|([inner, outer], count)| [(inner, 0), (outer, count)]);
        let below = side(point.negative.as_ref()).flat_map(|([inner, outer], count)| [((-outer).next_down(), 0), ((-inner).next_down(), count)]);
        let zero = [((-zero_threshold).next_down(), 0), (zero_threshold, zero_count)];
        let totals = cumulative(below.chain(zero).chain(above));
        let is_whole = totals.last().is_some_and(|(_, total)| *total == count);
        Self::new(count, sum, Spacing::Logarithmic, totals).filter(|_| is_whole).map(|histogram| histogram.with_extremes(min, max))
    }

    fn with_extremes(self, min: Option<f64>, max: Option<f64>) -> Self {
        let extremes = [min.map(|least| (least.next_down(), 0)), max.map(|most| (most, self.count))];
        extremes.into_iter().flatten().filter(|(bound, _)| bound.is_finite()).fold(self, |mut histogram, (bound, total)| {
            let range = histogram.within(bound);
            if range.start() < range.end() && range.contains(&total) {
                histogram.totals.insert(histogram.totals.partition_point(|(other, _)| *other < bound), (bound, total));
            }
            histogram
        })
    }

    #[must_use]
    pub const fn count(&self) -> u64 { self.count }

    pub fn buckets(&self) -> impl Iterator<Item = (f64, u64)> {
        let totals = self.totals.iter().copied().chain([(f64::INFINITY, self.count)]);
        totals.scan(0, |before, (bound, total)| Some((bound, total.saturating_sub(mem::replace(before, total)))))
    }

    // --- [ALIGNMENT]

    #[must_use]
    pub fn within(&self, bound: f64) -> RangeInclusive<u64> {
        let (below, above) = self.totals.split_at(self.totals.partition_point(|(edge, _)| *edge <= bound));
        let (least, most) = (below.last(), above.first());
        match least {
            Some(&(edge, total)) if edge >= bound => total..=total,
            _ => least.map_or(0, |(_, total)| *total)..=most.map_or(self.count, |(_, total)| *total),
        }
    }

    fn exact(&self, bound: f64) -> Option<u64> {
        let (least, most) = self.within(bound).into_inner();
        (least == most).then_some(least)
    }

    fn common_totals(&self, other: &Self) -> Vec<(f64, [u64; 2])> {
        let mut bounds = iter::chain(&self.totals, &other.totals).map(|(bound, _)| *bound).collect::<Vec<_>>();
        bounds.sort_by(f64::total_cmp);
        bounds.dedup_by(|later, earlier| later.total_cmp(earlier).is_eq());
        bounds.into_iter().filter_map(|bound| Some((bound, [self.exact(bound)?, other.exact(bound)?]))).collect()
    }

    #[cfg(feature = "storage")]
    pub(crate) fn with_bounds_of(&self, other: &Self) -> Self {
        let totals = other.totals.iter().filter_map(|&(bound, _)| Some((bound, self.exact(bound)?))).collect();
        Self { totals, ..*self }
    }

    #[must_use]
    pub fn growth(&self, earlier: &Self) -> Self {
        let remaining = self.common_totals(earlier).into_iter().map(|(bound, [total, before])| Some((bound, total.checked_sub(before)?))).collect::<Option<Vec<_>>>();
        let grown = remaining.and_then(|totals| {
            let sum = self.sum.zip(earlier.sum).map(|(sum, before)| sum - before);
            Self::new(self.count.checked_sub(earlier.count)?, sum, self.spacing.min(earlier.spacing), totals)
        });
        grown.unwrap_or_else(|| self.clone())
    }

    // --- [ESTIMATES]

    fn bucket(&self, position: usize) -> Bucket {
        let (lower, before) = position.checked_sub(1).and_then(|prior| self.totals.get(prior)).copied().unwrap_or((f64::NEG_INFINITY, 0));
        let (upper, total) = self.totals.get(position).copied().unwrap_or((f64::INFINITY, self.count));
        Bucket { lower, upper, before, total }
    }

    #[expect(clippy::cast_precision_loss, reason = "A rank inside a bucket is an estimate")]
    #[must_use]
    pub fn quantile(&self, share: f64) -> Option<Estimate> {
        let rank = (share.clamp(0.0, 1.0) * self.count as f64).max(f64::MIN_POSITIVE);
        (self.count > 0 && !self.totals.is_empty()).then(|| {
            let bucket = self.bucket(self.totals.partition_point(|(_, total)| (*total as f64) < rank));
            let [low, high] = [bucket.lower, bucket.upper].map(|bound| Some(bound).filter(|bound| bound.is_finite()));
            Estimate { value: bucket.value(rank, self.spacing), low, high }
        })
    }

    #[expect(clippy::cast_precision_loss, reason = "A share is an estimate")]
    #[must_use]
    pub fn share(&self, bound: f64) -> Option<Estimate> {
        (self.count > 0).then(|| {
            let [low, high] = <[u64; 2]>::from(self.within(bound).into_inner()).map(|total| total as f64);
            let rank = self.bucket(self.totals.partition_point(|(edge, _)| *edge < bound)).rank(bound, self.spacing);
            let [value, low, high] = [rank.max(low).min(high), low, high].map(|total| total / self.count as f64);
            Estimate { value, low: Some(low), high: Some(high) }
        })
    }
}

impl Add for Histogram {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        let totals = self.common_totals(&other).into_iter().map(|(bound, [one, more])| (bound, one.saturating_add(more))).collect();
        let sum = self.sum.zip(other.sum).map(|(sum, more)| sum + more);
        Self { count: self.count.saturating_add(other.count), sum, spacing: self.spacing.min(other.spacing), totals }
    }
}

impl Sum for Histogram {
    fn sum<I: Iterator<Item = Self>>(histograms: I) -> Self { histograms.reduce(Add::add).unwrap_or_default() }
}

impl FromIterator<Duration> for Histogram {
    #[expect(clippy::cast_possible_truncation, reason = "A logarithm of a duration lies far inside the range, and that of zero saturates")]
    fn from_iter<I: IntoIterator<Item = Duration>>(durations: I) -> Self {
        let seconds = durations.into_iter().map(|duration| duration.as_secs_f64()).collect::<Vec<_>>();
        let buckets = seconds.iter().flat_map(|value| {
            let index = ((value.log2() * f64::from(RESOLUTION).exp2()).ceil() as i64).saturating_sub(1);
            [(boundary(index, RESOLUTION), 0), (boundary(index + 1, RESOLUTION), 1)]
        });
        Self { count: seconds.len() as u64, sum: Some(seconds.iter().sum()), spacing: Spacing::Logarithmic, totals: cumulative(buckets) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::cast_precision_loss, reason = "OTLP numbers its buckets with 32 bits")]
fn boundary(index: i64, scale: i32) -> f64 { (index as f64 * (-f64::from(scale)).exp2()).exp2() }

fn cumulative(buckets: impl IntoIterator<Item = (f64, u64)>) -> Vec<(f64, u64)> {
    let mut buckets = buckets.into_iter().collect::<Vec<_>>();
    buckets.sort_by(|(left, _), (right, _)| left.total_cmp(right));
    let totals = buckets.into_iter().scan(0_u64, |total, (bound, count)| {
        *total = total.saturating_add(count);
        Some((bound, *total))
    });
    let mut totals = totals.collect::<Vec<_>>();
    totals.dedup_by(|(bound, total), (earlier, running)| {
        let is_repeated = bound.total_cmp(earlier).is_eq();
        *running = if is_repeated { *total } else { *running };
        is_repeated
    });
    totals
}
