use core::iter::{self, Sum};
use core::ops::{Add, RangeInclusive, Sub};
use core::{convert::identity, mem, time::Duration};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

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

impl Spacing {
    const fn span(self, lower: f64, upper: f64) -> ([f64; 2], [fn(f64) -> f64; 2]) {
        let start = if lower.is_finite() { lower } else { upper.min(0.0) };
        let scale: [fn(f64) -> f64; 2] = match self {
            Self::Logarithmic if start > 0.0 => [f64::ln, f64::exp],
            Self::Linear | Self::Logarithmic => [identity, identity],
        };
        ([start, if upper.is_finite() { upper } else { start }], scale)
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Estimate {
    pub value: f64,
    pub low: Option<f64>,
    pub high: Option<f64>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "Histogram"))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(remote = "Self")]
pub struct Histogram {
    count: u64,
    sum: Option<f64>,
    spacing: Spacing,
    totals: Vec<(f64, u64)>,
}

impl<'de> Deserialize<'de> for Histogram {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let Self { count, sum, spacing, totals } = Self::deserialize(deserializer)?;
        Self::new(count, sum, spacing, totals).ok_or_else(|| D::Error::custom("the buckets of a histogram contradict each other or its count"))
    }
}

impl Serialize for Histogram {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { Self::serialize(self, serializer) }
}

impl Default for Histogram {
    fn default() -> Self { Self { count: 0, sum: Some(0.0), spacing: Spacing::Logarithmic, totals: Vec::new() } }
}

impl Histogram {
    pub fn new(count: u64, sum: Option<f64>, spacing: Spacing, totals: impl IntoIterator<Item = (f64, u64)>) -> Option<Self> {
        let mut totals = totals.into_iter().chain([(f64::INFINITY, count)]).collect::<Vec<_>>();
        totals.dedup();
        let is_ordered = totals.array_windows().all(|[(lower, fewer), (upper, more)]| lower < upper && fewer <= more);
        totals.retain(|(bound, _)| bound.is_finite());
        is_ordered.then_some(Self { count, sum, spacing, totals })
    }

    pub const fn count(&self) -> u64 { self.count }

    pub fn buckets(&self) -> impl Iterator<Item = (f64, u64)> {
        let totals = self.totals.iter().copied().chain([(f64::INFINITY, self.count)]);
        totals.scan(0, |before, (bound, total)| Some((bound, total.saturating_sub(mem::replace(before, total)))))
    }

    // --- [ALIGNMENT]

    pub fn within(&self, bound: f64) -> RangeInclusive<u64> {
        let (below, above) = self.totals.split_at(self.totals.partition_point(|(edge, _)| *edge <= bound));
        let (least, most) = (below.last(), above.first());
        match least {
            Some(&(edge, total)) if edge >= bound => total..=total,
            _ => least.map_or(0, |(_, total)| *total)..=most.map_or(self.count, |(_, total)| *total),
        }
    }

    pub fn exact(&self, bound: f64) -> Option<u64> {
        let (least, most) = self.within(bound).into_inner();
        (least == most).then_some(least)
    }

    fn combined(&self, other: &Self, count: impl Fn(u64, u64) -> Option<u64>, sum: impl FnOnce(f64, f64) -> f64) -> Option<Self> {
        let mut bounds = iter::chain(&self.totals, &other.totals).map(|(bound, _)| *bound).collect::<Vec<_>>();
        bounds.sort_by(f64::total_cmp);
        bounds.dedup();
        let certain = bounds.into_iter().filter_map(|bound| Some((bound, self.exact(bound)?, other.exact(bound)?)));
        let totals = certain.map(|(bound, own, others)| Some((bound, count(own, others)?))).collect::<Option<Vec<_>>>()?;
        let sum = self.sum.zip(other.sum).map(|(own, others)| sum(own, others));
        Self::new(count(self.count, other.count)?, sum, self.spacing.min(other.spacing), totals)
    }

    pub fn growth(&self, earlier: &Self) -> Self { self.combined(earlier, u64::checked_sub, Sub::sub).unwrap_or_else(|| self.clone()) }

    // --- [ESTIMATES]

    fn bucket(&self, position: usize) -> [(f64, u64); 2] {
        let lower = position.checked_sub(1).and_then(|prior| self.totals.get(prior)).copied().unwrap_or((f64::NEG_INFINITY, 0));
        [lower, self.totals.get(position).copied().unwrap_or((f64::INFINITY, self.count))]
    }

    #[expect(clippy::cast_precision_loss, reason = "A rank inside a bucket is an estimate")]
    pub fn quantile(&self, share: f64) -> Option<Estimate> {
        let rank = (share.clamp(0.0, 1.0) * self.count as f64).max(f64::MIN_POSITIVE);
        (self.count > 0 && !self.totals.is_empty()).then(|| {
            let [(lower, before), (upper, total)] = self.bucket(self.totals.partition_point(|(_, total)| (*total as f64) < rank));
            let ([start, end], [spread, gathered]) = self.spacing.span(lower, upper);
            let fraction = (rank - before as f64) / (total - before) as f64;
            let value = gathered((spread(end) - spread(start)).mul_add(fraction, spread(start))).clamp(start, end);
            let [low, high] = [lower, upper].map(|bound| bound.is_finite().then_some(bound));
            Estimate { value, low, high }
        })
    }

    #[expect(clippy::cast_precision_loss, reason = "A share is an estimate")]
    pub fn share(&self, bound: f64) -> Option<Estimate> {
        (self.count > 0).then(|| {
            let [low, high] = <[u64; 2]>::from(self.within(bound).into_inner()).map(|total| total as f64);
            let [(lower, _), (upper, _)] = self.bucket(self.totals.partition_point(|(edge, _)| *edge < bound));
            let ([start, end], [spread, _]) = self.spacing.span(lower, upper);
            let fraction = if upper.is_finite() { (spread(bound) - spread(start)) / (spread(end) - spread(start)) } else { 0.0 };
            let value = (high - low).mul_add(fraction, low).max(low).min(high);
            let [value, low, high] = [value, low, high].map(|total| total / self.count as f64);
            Estimate { value, low: Some(low), high: Some(high) }
        })
    }
}

impl Add for Histogram {
    type Output = Self;

    fn add(self, other: Self) -> Self { self.combined(&other, |own, others| Some(own.saturating_add(others)), Add::add).unwrap_or(self) }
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

impl FromIterator<(Duration, u64)> for Histogram {
    fn from_iter<I: IntoIterator<Item = (Duration, u64)>>(buckets: I) -> Self {
        let mut totals = cumulative(buckets.into_iter().map(|(bound, count)| (if bound == Duration::MAX { f64::INFINITY } else { bound.as_secs_f64() }, count)));
        let count = totals.last().map_or(0, |(_, total)| *total);
        totals.pop_if(|(bound, _)| bound.is_infinite());
        Self { count, sum: None, spacing: Spacing::Linear, totals }
    }
}

// --- [POINTS]

#[cfg(feature = "signals")]
impl Histogram {
    pub(crate) fn explicit(point: &opentelemetry_proto::tonic::metrics::v1::HistogramDataPoint) -> Option<Self> {
        let is_whole = point.bucket_counts.is_empty() || point.bucket_counts.len() == point.explicit_bounds.len() + 1;
        let totals = cumulative(point.explicit_bounds.iter().copied().chain([f64::INFINITY]).zip(point.bucket_counts.iter().copied()));
        Self::new(point.count, point.sum, Spacing::Linear, totals).filter(|_| is_whole).map(|histogram| histogram.with_extremes(point.min, point.max))
    }

    pub(crate) fn exponential(point: &opentelemetry_proto::tonic::metrics::v1::ExponentialHistogramDataPoint) -> Option<Self> {
        let threshold = point.zero_threshold;
        let [above, below] = [&point.positive, &point.negative].map(|side| {
            let (offset, counts) = side.as_ref().map_or_default(|buckets| (i64::from(buckets.offset), buckets.bucket_counts.as_slice()));
            (offset..).zip(counts.iter().copied()).map(move |(index, count)| ([index, index + 1].map(|edge| boundary(edge, point.scale).max(threshold)), count))
        });
        let above = above.flat_map(|([inner, outer], count)| [(inner, 0), (outer, count)]);
        let below = below.flat_map(|([inner, outer], count)| [((-outer).next_down(), 0), ((-inner).next_down(), count)]);
        let zero = [((-threshold).next_down(), 0), (threshold, point.zero_count), (f64::INFINITY, 0)];
        let totals = cumulative(below.chain(zero).chain(above));
        Self::new(point.count, point.sum, Spacing::Logarithmic, totals).map(|histogram| histogram.with_extremes(point.min, point.max))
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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::cast_precision_loss, reason = "OTLP numbers its buckets with 32 bits")]
fn boundary(index: i64, scale: i32) -> f64 { (index as f64 * (-f64::from(scale)).exp2()).exp2() }

fn cumulative(buckets: impl IntoIterator<Item = (f64, u64)>) -> Vec<(f64, u64)> {
    let mut buckets = buckets.into_iter().collect::<Vec<_>>();
    buckets.sort_by(|(left, _), (right, _)| left.total_cmp(right));
    let totals = buckets.chunk_by(|(left, _), (right, _)| left.total_cmp(right).is_eq()).scan(0_u64, |total, equal| {
        *total = equal.iter().fold(*total, |total, (_, count)| total.saturating_add(*count));
        equal.first().map(|(bound, _)| (*bound, *total))
    });
    totals.collect()
}
