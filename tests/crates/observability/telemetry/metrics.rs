use std::collections::BTreeSet;

use itertools::Itertools;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::metrics::v1::{
    AggregationTemporality, ExponentialHistogram, ExponentialHistogramDataPoint, Histogram as ExplicitHistogram, HistogramDataPoint, Metric, Sum, exponential_histogram_data_point::Buckets, metric,
};
use proptest::sample::{select, subsequence};
use proptest::{collection::vec, option, prop_assert, prop_assert_eq, prop_oneof, property_test, strategy::Strategy, test_runner::TestCaseError};
use rstest::rstest;
use zirbana_telemetry::metrics::{Histogram, Instrument, Point, Series, Spacing, number, points};

use crate::fixtures::{Failure, INSTRUMENTS, SECOND, at, attributes};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Layout {
    Explicit(Vec<f64>),
    Exponential(i32),
}

impl Layout {
    #[expect(clippy::cast_possible_truncation, reason = "Indexes of buckets are small")]
    fn histogram(&self, values: &[f64]) -> Option<Histogram> {
        let (count, sum) = (values.len() as u64, Some(values.iter().sum()));
        let (min, max) = (values.iter().copied().reduce(f64::min), values.iter().copied().reduce(f64::max));
        let data = match self {
            Self::Explicit(bounds) => {
                let edges = [&[f64::NEG_INFINITY], bounds.as_slice(), &[f64::INFINITY]].concat();
                let bucket_counts = edges.array_windows().map(|[lower, upper]| values.iter().filter(|value| lower < *value && *value <= upper).count() as u64).collect();
                let point = HistogramDataPoint { count, sum, bucket_counts, explicit_bounds: bounds.clone(), min, max, ..HistogramDataPoint::default() };
                metric::Data::Histogram(ExplicitHistogram { data_points: vec![point], ..ExplicitHistogram::default() })
            }
            Self::Exponential(scale) => {
                let index = |value: f64| (value.abs().log2() * f64::from(*scale).exp2()).ceil() as i32 - 1;
                let side = |sign: f64| {
                    let indexes = values.iter().filter(|value| *value * sign > 0.0).map(|value| index(*value)).collect::<Vec<_>>();
                    let (offset, last) = indexes.iter().copied().minmax().into_option()?;
                    Some(Buckets { offset, bucket_counts: (offset..=last).map(|index| indexes.iter().filter(|other| **other == index).count() as u64).collect() })
                };
                let zero_count = values.iter().filter(|value| **value == 0.0).count() as u64;
                let point = ExponentialHistogramDataPoint { count, sum, scale: *scale, zero_count, positive: side(1.0), negative: side(-1.0), min, max, ..ExponentialHistogramDataPoint::default() };
                metric::Data::ExponentialHistogram(ExponentialHistogram { data_points: vec![point], ..ExponentialHistogram::default() })
            }
        };
        points(&Metric { data: Some(data), ..Metric::default() }).next()?.distribution()?.value
    }
}

fn layouts() -> impl Strategy<Value = Layout> {
    prop_oneof![subsequence(vec![0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0], 0..=8).prop_map(Layout::Explicit), select(vec![-2, 0, 1, 3, 5, 8]).prop_map(Layout::Exponential)]
}

fn values() -> impl Strategy<Value = Vec<f64>> { vec(prop_oneof![1 => select(vec![0.0, 0.5, 1.0]), 9 => 0.001..30.0, 1 => -4.0..-0.01], 1..30) }

fn count_within(values: &[f64], bound: f64) -> u64 { values.iter().filter(|value| **value <= bound).count() as u64 }

#[expect(clippy::cast_precision_loss, reason = "A count of at most 60 values is exact in a double")]
const fn rank(count: u64) -> f64 { count as f64 }

fn totals(histogram: &Histogram) -> Vec<(f64, u64)> {
    let totals = histogram.buckets().scan(0, |total, (bound, count)| {
        *total += count;
        Some((bound, *total))
    });
    totals.collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [HISTOGRAMS]

#[property_test]
fn a_sum_of_histograms_is_certain_of_what_both_layouts_can_tell(
    #[strategy = (values(), layouts())] one: (Vec<f64>, Layout),
    #[strategy = (values(), layouts())] other: (Vec<f64>, Layout),
    #[strategy = 0.0..=1.0] share: f64,
    #[strategy = prop_oneof![select(vec![0.0, 0.25, 0.5, 1.0, 4.0]), -5.0..40.0]] bound: f64,
) {
    let whole = [&*one.0, &*other.0].concat();
    let Some((left, right)) = one.1.histogram(&one.0).zip(other.1.histogram(&other.0)) else { return Err(TestCaseError::fail("a layout holds its values")) };
    let sum = left + right;
    let totals = totals(&sum);
    prop_assert_eq!(&totals, &totals.iter().map(|&(bound, _)| (bound, count_within(&whole, bound))).collect::<Vec<_>>());
    prop_assert!(sum.within(bound).contains(&count_within(&whole, bound)), "{:?} within {bound}", sum.within(bound));
    if let Some(estimate) = sum.quantile(share) {
        let (low, high) = (estimate.low.unwrap_or(f64::NEG_INFINITY), estimate.high.unwrap_or(f64::INFINITY));
        let ([below, reached], position) = ([low, high].map(|bound| rank(count_within(&whole, bound))), share * rank(sum.count()));
        prop_assert!(below < position.max(f64::MIN_POSITIVE) && position <= reached, "{estimate:?} of {share} in {whole:?}");
        prop_assert!(low <= estimate.value && estimate.value <= high, "{estimate:?}");
    }
}

#[property_test]
fn growth_between_two_readings_is_what_came_in_between(
    #[strategy = values()] before: Vec<f64>,
    #[strategy = values()] added: Vec<f64>,
    #[strategy = (layouts(), layouts())] layouts: (Layout, Layout),
) {
    let readings = layouts.0.histogram(&before).zip(layouts.1.histogram(&[&*before, &*added].concat()));
    let Some((earlier, later)) = readings else { return Err(TestCaseError::fail("a layout holds its values")) };
    let growth = totals(&later.growth(&earlier));
    prop_assert_eq!(&growth, &growth.iter().map(|&(bound, _)| (bound, count_within(&added, bound))).collect::<Vec<_>>());
    prop_assert_eq!(earlier.growth(&later), earlier, "fewer values than before are a new count");
}

#[rstest]
#[case::between_two_bounds(&[(0.1, 90), (0.3, 100)], 100, 0.95, Some((0.2, Some(0.1), Some(0.3))))]
#[case::at_a_bound(&[(0.1, 95), (0.3, 100)], 100, 0.95, Some((0.1, None, Some(0.1))))]
#[case::beyond_the_last_bound(&[(0.1, 90), (0.3, 94)], 100, 0.95, Some((0.3, Some(0.3), None)))]
#[case::without_buckets(&[], 100, 0.95, None)]
#[case::without_values(&[(0.1, 0)], 0, 0.95, None)]
fn a_percentile_carries_the_bounds_that_are_certain(
    #[case] totals: &[(f64, u64)],
    #[case] count: u64,
    #[case] share: f64,
    #[case] expected: Option<(f64, Option<f64>, Option<f64>)>,
) -> Result<(), Failure> {
    let histogram = Histogram::new(count, None, Spacing::Linear, totals.iter().copied()).ok_or("buckets in order")?;
    let read = histogram.quantile(share).map(|estimate| ((estimate.value * 1.0e9).round() / 1.0e9, estimate.low, estimate.high));
    assert_eq!(read, expected, "{histogram:?}");
    Ok(())
}

// --- [POINTS]

#[property_test]
fn points_read_back_as_stated_under_one_metric_for_each_name(
    #[strategy = vec((select(vec!["done", "waiting"]), select(INSTRUMENTS.to_vec()), option::of(0..9_u64), 1..9_u64, 0..100_u32), 0..12)] sent: Vec<(&'static str, Instrument, Option<u64>, u64, u32)>,
) {
    let stated = sent.iter().map(|&(name, instrument, start, time, value)| Series { time: at(time), start: start.map(at), name, unit: "{job}", instrument }.point(number(value.into()), []));
    let held = zirbana_telemetry::metrics::metrics(stated);
    prop_assert_eq!(held.len(), sent.iter().map(|&(name, instrument, ..)| (name, instrument)).collect::<BTreeSet<_>>().len());
    let read = held.iter().flat_map(points).flat_map(Point::readings);
    let read = read.map(|reading| (reading.name.into_owned(), reading.instrument, reading.point.start_time_unix_nano, reading.point.time_unix_nano, reading.value));
    let expected = sent
        .into_iter()
        .sorted_by_key(|&(name, instrument, ..)| (name, instrument))
        .map(|(name, instrument, start, time, value)| (name.to_owned(), instrument, start.filter(|start| *start <= time).unwrap_or(0) * SECOND, time * SECOND, Some(f64::from(value))));
    prop_assert_eq!(read.sorted_by_key(|(name, instrument, ..)| (name.clone(), *instrument)).collect::<Vec<_>>(), expected.collect::<Vec<_>>());
}

#[test]
fn a_sum_of_an_unstated_period_claims_none() {
    let (_, point) = Series { time: at(1), start: None, name: "jobs", unit: "", instrument: Instrument::Counter }.point(number(4), []);
    let metric =
        Metric { data: Some(metric::Data::Sum(Sum { data_points: vec![point], aggregation_temporality: AggregationTemporality::Unspecified.into(), is_monotonic: true })), ..Metric::default() };
    assert_eq!(points(&metric).flat_map(Point::readings).map(|reading| (reading.instrument, reading.value)).collect::<Vec<_>>(), [(Instrument::Gauge, Some(4.0))]);
}

#[rstest]
#[case::left("down", &[("down", 1), ("up", 0)])]
#[case::unknown("lost", &[("down", 0), ("lost", 1), ("up", 0)])]
fn every_known_state_is_sent_beside_the_one_held(#[case] held: &str, #[case] expected: &[(&str, i64)]) {
    let link = Series { time: at(1), start: None, name: "link", unit: "", instrument: Instrument::UpDownCounter };
    let sent = link.states("state", &["down", "up"], [held]).map(|(_, point)| (point.attributes, point.value)).collect::<Vec<_>>();
    assert_eq!(sent, expected.iter().map(|(state, count)| (attributes(&[("state", *state)]), Some(Value::AsInt(*count)))).collect::<Vec<_>>());
}
