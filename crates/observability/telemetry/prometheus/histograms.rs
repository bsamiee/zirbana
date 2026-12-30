use core::{iter, ops::RangeInclusive};
use std::collections::BTreeMap;

use itertools::{Either, Itertools};
use opentelemetry_proto::tonic::metrics::v1::exponential_histogram_data_point::Buckets;
use opentelemetry_proto::tonic::metrics::v1::summary_data_point::ValueAtQuantile;
use opentelemetry_proto::tonic::metrics::v1::{Exemplar, ExponentialHistogramDataPoint, HistogramDataPoint, SummaryDataPoint, exemplar};
use prometheus_scraper::borrowed::{self, BucketCount, NativeHistogram};
use prometheus_scraper::owned::{BucketSpan, NativeCounts, Number, Summary};

use super::SeriesFault;
use super::families::{attributes, timestamp_nanos};

// --- [VALUES] --------------------------------------------------------------------------

const SCHEMAS: RangeInclusive<i32> = -4..=8;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [EXPLICIT]

pub(super) fn explicit(histogram: &borrowed::Histogram<'_>, time: u64) -> Result<HistogramDataPoint, SeriesFault> {
    let (count, finite) = match &histogram.counts {
        BucketCount::Int { sample_count, buckets } => (*sample_count, buckets.iter().map(|bucket| (bucket.upper_bound, bucket.cumulative_count)).collect::<Vec<_>>()),
        BucketCount::Float { sample_count, buckets } => {
            let buckets = buckets.iter().map(|bucket| Ok((bucket.upper_bound, whole(bucket.cumulative_count)?)));
            (sample_count.map(whole).transpose()?, buckets.collect::<Result<_, SeriesFault>>()?)
        }
    };
    let count = count.ok_or(SeriesFault::Count)?;
    let overflow = finite.iter().all(|(bound, _)| *bound < f64::INFINITY).then_some((f64::INFINITY, count));
    let buckets = iter::chain(finite, overflow).sorted_by(|(first, _), (second, _)| first.total_cmp(second)).collect::<Vec<_>>();
    let is_ordered = matches!(buckets.last(), Some((f64::INFINITY, total)) if *total == count) && buckets.array_windows().all(|[(first, _), (second, _)]| first < second);
    let totals = iter::chain([0], buckets.iter().map(|(_, total)| *total));
    let bucket_counts = totals.tuple_windows().map(|(before, total)| total.checked_sub(before)).collect::<Option<Vec<_>>>();
    Ok(HistogramDataPoint {
        count,
        sum: histogram.sample_sum.map(Number::as_f64),
        bucket_counts: bucket_counts.filter(|_| is_ordered).ok_or(SeriesFault::Distribution)?,
        explicit_bounds: buckets.iter().map(|(bound, _)| *bound).filter(|bound| *bound < f64::INFINITY).collect(),
        exemplars: exemplars(bucket_exemplars(histogram), time),
        ..HistogramDataPoint::default()
    })
}

// --- [EXPONENTIAL]

pub(super) fn is_populated(histogram: &NativeHistogram<'_>) -> bool {
    let is_counted = match &histogram.counts {
        NativeCounts::Int { zero_count, positive_spans, negative_spans, .. } => *zero_count > 0 || !positive_spans.is_empty() || !negative_spans.is_empty(),
        NativeCounts::Float { zero_count, positive_spans, negative_spans, .. } => *zero_count > 0.0 || !positive_spans.is_empty() || !negative_spans.is_empty(),
    };
    histogram.zero_threshold > 0.0 || is_counted
}

pub(super) fn exponential(histogram: &NativeHistogram<'_>, classic: Option<&borrowed::Histogram<'_>>, time: u64) -> Result<ExponentialHistogramDataPoint, SeriesFault> {
    let NativeHistogram { schema: scale, zero_threshold, sample_sum, .. } = *histogram;
    SCHEMAS.contains(&scale).ok_or(SeriesFault::Schema(scale))?;
    let (sample_count, zero_count, sides) = match &histogram.counts {
        NativeCounts::Int { sample_count, zero_count, positive_spans, positive_deltas, negative_spans, negative_deltas } =>
            (*sample_count, *zero_count, [(positive_spans, accumulated(positive_deltas)?), (negative_spans, accumulated(negative_deltas)?)]),
        NativeCounts::Float { sample_count, zero_count, positive_spans, positive_counts, negative_spans, negative_counts } => {
            let counts = |counts: &[f64]| counts.iter().copied().map(whole).collect::<Result<Vec<_>, _>>();
            (sample_count.map(whole).transpose()?, whole(*zero_count)?, [(positive_spans, counts(positive_counts)?), (negative_spans, counts(negative_counts)?)])
        }
    };
    let sum = sample_sum.map(Number::as_f64);
    let [positive, negative] = sides.map(|(spans, counts)| finite_buckets(scale, spans, &counts));
    let ((positive, above), (negative, below)) = positive.zip(negative).ok_or(SeriesFault::Distribution)?;
    let counts = iter::chain(&positive.bucket_counts, &negative.bucket_counts).chain([&zero_count, &above, &below]);
    let observed = counts.copied().try_fold(0, u64::checked_add).ok_or(SeriesFault::Distribution)?;
    let is_counted = sample_count.unwrap_or_default().checked_sub(observed).is_some_and(|missing| missing == 0 || sum.is_some_and(f64::is_nan));
    (is_counted && (0.0..f64::INFINITY).contains(&zero_threshold)).ok_or(SeriesFault::Distribution)?;
    let native = exemplars(&histogram.exemplars, time);
    Ok(ExponentialHistogramDataPoint {
        count: observed - above - below,
        sum,
        scale,
        zero_count,
        positive: Some(positive),
        negative: Some(negative),
        exemplars: if native.is_empty() { classic.map_or_default(|classic| exemplars(bucket_exemplars(classic), time)) } else { native },
        zero_threshold,
        ..ExponentialHistogramDataPoint::default()
    })
}

fn accumulated(deltas: &[i64]) -> Result<Vec<u64>, SeriesFault> {
    let mut count = 0_u64;
    let counts = deltas.iter().map(|delta| {
        count = count.checked_add_signed(*delta)?;
        Some(count)
    });
    counts.collect::<Option<_>>().ok_or(SeriesFault::Distribution)
}

fn finite_buckets(scale: i32, spans: &[BucketSpan], counts: &[u64]) -> Option<(Buckets, u64)> {
    let index = |exponent: i32| (i64::from(exponent) << SCHEMAS.end()) >> (SCHEMAS.end() - scale);
    let (least, overflow) = (index(f64::MIN_EXP - f64::MANTISSA_DIGITS.cast_signed()), index(f64::MAX_EXP) + 1);
    let first = spans.first().map_or(1, |span| i64::from(span.offset));
    let end = spans.iter().map(|span| i64::from(span.offset) + i64::from(span.length)).sum::<i64>();
    let is_ordered = least <= first && end <= overflow + 1 && spans.iter().skip(1).all(|span| span.offset >= 0);
    let is_covered = spans.iter().map(|span| u64::from(span.length)).sum::<u64>() == counts.len() as u64;
    (is_ordered && is_covered).then_some(())?;
    let gaps = spans.iter().skip(1).map(|span| span.offset.unsigned_abs()).chain([0]);
    let mut counts = counts.iter().copied();
    let mut bucket_counts =
        spans.iter().zip(gaps).flat_map(|(span, gap)| iter::chain(counts.by_ref().take(span.length as usize), iter::repeat_n(0, gap as usize)).collect::<Vec<_>>()).collect::<Vec<_>>();
    let infinite = bucket_counts.pop_if(|_| end > overflow).unwrap_or_default();
    Some((Buckets { offset: i32::try_from(first - 1).ok()?, bucket_counts }, infinite))
}

// --- [SUMMARIES]

pub(super) fn summary(summary: &Summary) -> Result<SummaryDataPoint, SeriesFault> {
    let shares = summary.quantile.iter().map(|share| ValueAtQuantile { quantile: share.quantile, value: share.value });
    let quantile_values = shares.sorted_by(|first, second| first.quantile.total_cmp(&second.quantile)).collect::<Vec<_>>();
    let is_valid = quantile_values.iter().all(|share| (0.0..=1.0).contains(&share.quantile)) && quantile_values.array_windows().all(|[first, second]| first.quantile < second.quantile);
    is_valid.ok_or(SeriesFault::Distribution)?;
    Ok(SummaryDataPoint { count: summary.sample_count.ok_or(SeriesFault::Count)?, sum: summary.sample_sum.map_or(0.0, Number::as_f64), quantile_values, ..SummaryDataPoint::default() })
}

// --- [COUNTS]

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "Only exact nonnegative integers strictly below 2^64 are converted")]
fn whole(count: f64) -> Result<u64, SeriesFault> { (count >= 0.0 && count < 2.0_f64.powi(u64::BITS.cast_signed()) && count.fract() == 0.0).then_some(count as u64).ok_or(SeriesFault::Fraction) }

// --- [EXEMPLARS]

fn bucket_exemplars<'scrape, 'text>(histogram: &'scrape borrowed::Histogram<'text>) -> Vec<&'scrape borrowed::Exemplar<'text>> {
    match &histogram.counts {
        BucketCount::Int { buckets, .. } => buckets.iter().filter_map(|bucket| bucket.exemplar.as_ref()).collect(),
        BucketCount::Float { buckets, .. } => buckets.iter().filter_map(|bucket| bucket.exemplar.as_ref()).collect(),
    }
}

pub(super) fn exemplars<'scrape, 'text: 'scrape>(exemplars: impl IntoIterator<Item = &'scrape borrowed::Exemplar<'text>>, time: u64) -> Vec<Exemplar> {
    let converted = |exemplar: &borrowed::Exemplar<'_>| {
        let labels = exemplar.label.iter().map(|label| (&*label.name, &*label.value));
        let (mut identifiers, others): (BTreeMap<_, _>, Vec<_>) = labels.partition_map(|(name, value)| match hex::decode(value) {
            Ok(id) if matches!((name, id.len()), ("trace_id", 16) | ("span_id", 8)) && id.iter().any(|byte| *byte != 0) => Either::Left((name, id)),
            _ => Either::Right((name, value)),
        });
        let [trace_id, span_id] = ["trace_id", "span_id"].map(|name| identifiers.remove(name).unwrap_or_default());
        let time_unix_nano = exemplar.timestamp.as_ref().and_then(timestamp_nanos).unwrap_or(time);
        Exemplar { trace_id, span_id, filtered_attributes: attributes(others), time_unix_nano, value: Some(exemplar::Value::AsDouble(exemplar.value)) }
    };
    exemplars.into_iter().map(converted).collect()
}
