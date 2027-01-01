use core::{iter, time::Duration};
use std::collections::BTreeMap;

use proptest::collection::vec;
use proptest::{prop_assert, property_test};
use rstest::rstest;
use zirbana_monitoring::comparison::{Gap, Histogram, Interval, Limits, Measure, Outcomes, Sample, Share, Signal, Traffic, Verdict};
use zirbana_telemetry::storage::{ReleaseStatistics, RequestPeriod};

use crate::{Failure, at};

// --- [TYPES] ---------------------------------------------------------------------------

type Expected = fn(&Verdict) -> bool;

// --- [VALUES] --------------------------------------------------------------------------

const WITHIN: Expected = |verdict| matches!(verdict, Verdict::Within(_));
const EXCEEDED: Expected = |verdict| matches!(verdict, Verdict::Exceeded(_));
const UNDECIDED: Expected = |verdict| matches!(verdict, Verdict::Inconclusive(gaps) if gaps.iter().all(|gap| matches!(gap, Gap::Undecided(_))));
const COARSE: Expected = |verdict| matches!(verdict, Verdict::Inconclusive(gaps) if gaps.iter().all(|gap| matches!(gap, Gap::Coarse(_))));

const BEYOND: u64 = u64::MAX;
const TIMES: [(u64, u64); 4] = [(100, 900), (119, 80), (141, 14), (BEYOND, 6)];
const WORKER: Sample = Sample { requests: None, restarts: None };

// --- [FIXTURES] ------------------------------------------------------------------------

fn failures(periods: impl IntoIterator<Item = (u64, u64)>) -> Sample {
    let periods = periods.into_iter().map(|(requests, failed)| Traffic { outcomes: Outcomes { succeeded: requests.saturating_sub(failed), failed, .. }, ..Traffic::default() });
    Sample { requests: Some(periods.collect()), restarts: Some(0) }
}

const fn restarted(times: u64) -> Sample { Sample { requests: None, restarts: Some(times) } }
fn twice(sample: Sample) -> [Sample; 2] { [sample.clone(), sample] }
fn latencies<const BUCKETS: usize>(buckets: [(u64, u64); BUCKETS], periods: usize) -> Sample { served(buckets, 0, periods) }
fn steady(periods: usize) -> Sample { failures(iter::repeat_n((5_000, 50), periods)) }

fn served<const BUCKETS: usize>(buckets: [(u64, u64); BUCKETS], failed: u64, periods: usize) -> Sample {
    let bound = |milliseconds| if milliseconds == BEYOND { Duration::MAX } else { Duration::from_millis(milliseconds) };
    let latencies = buckets.into_iter().map(|(milliseconds, requests)| (bound(milliseconds), requests)).collect::<Histogram>();
    let outcomes = Outcomes { succeeded: latencies.count(), failed, .. };
    Sample { requests: Some(vec![Traffic { outcomes, latencies }; periods]), restarts: Some(0) }
}

fn unjudged(sample: Sample) -> Sample {
    let unknown = |period: Traffic| Traffic { outcomes: Outcomes { unknown: period.outcomes.total(), .. }, ..period };
    Sample { requests: sample.requests.map(|periods| periods.into_iter().map(unknown).collect()), ..sample }
}

fn halved(sample: Sample, whole: usize) -> Sample {
    let half = |Traffic { outcomes, latencies }: Traffic| Traffic {
        outcomes: Outcomes { succeeded: outcomes.succeeded / 2, failed: outcomes.failed / 2, .. },
        latencies: latencies.buckets().map(|(bound, requests)| (Duration::try_from_secs_f64(bound).unwrap_or(Duration::MAX), requests / 2)).collect(),
    };
    let requests = sample.requests.map(|periods| periods.into_iter().enumerate().map(|(index, period)| if index < whole { period } else { half(period) }).collect());
    Sample { requests, ..sample }
}

fn share(fraction: f64) -> Result<Share, Failure> { Ok(Share::try_from(fraction)?) }
fn by_errors(limit: f64) -> Result<Limits, Failure> { Ok(Limits { errors: Some(share(limit)?), .. }) }
fn by_latency() -> Result<Limits, Failure> { Ok(Limits { latency: Some(share(0.2)?), .. }) }
fn by_errors_and_latency() -> Result<Limits, Failure> { Ok(Limits { errors: Some(share(0.01)?), ..by_latency()? }) }
fn by_errors_and_restarts() -> Result<Limits, Failure> { Ok(Limits { restarts: Some(2), ..by_errors(0.01)? }) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [VERDICTS]

#[rstest]
#[case::five_times_the_failures(by_errors(0.01), vec![[failures([(500, 5); 10]), failures([(500, 25); 10])]], EXCEEDED)]
#[case::the_same_failures(by_errors(0.01), vec![[failures([(1_000, 10); 100]), failures([(1_000, 10); 100])]], WITHIN)]
#[case::one_failure_of_three(by_errors(0.01), vec![[failures([(500, 5); 10]), failures([(3, 1)])]], UNDECIDED)]
#[case::requests_that_never_came(by_errors(0.01), vec![[failures([(500, 5); 10]), failures([(0, 0); 10])]], UNDECIDED)]
#[case::requests_that_never_came_after_failures_alone(by_errors(0.01), vec![[failures([(500, 500); 10]), failures([(0, 0); 10])]], UNDECIDED)]
#[case::bursts_the_predecessor_had_as_well(by_errors(0.0), vec![[failures([(500, 50), (500, 0), (500, 0), (500, 0), (500, 0)].repeat(6)), failures([(500, 50), (500, 0), (500, 50)])]], UNDECIDED)]
#[case::one_bad_period(by_errors(0.01), vec![[failures([(1_000, 10); 30]), failures([vec![(1_000, 10); 9], vec![(1_000, 400)]].concat())]], UNDECIDED)]
#[case::an_outage_after_a_calm_start(by_errors(0.01), vec![[failures([(1_000, 0); 30]), failures([[(1_000, 0); 5], [(1_000, 1_000); 5]].concat())]], EXCEEDED)]
#[case::steady_failures_in_a_twentieth_of_the_traffic(by_errors(0.01), vec![[failures([(10_000, 0), (10_000, 200)].repeat(15)), failures([(500, 25); 30])]], EXCEEDED)]
#[case::one_failed_request_in_a_quiet_period_before(by_errors(0.01), vec![[failures([vec![(10_000, 1); 29], vec![(1, 1)]].concat()), failures([(5_000, 100); 10])]], EXCEEDED)]
#[case::a_predecessor_that_always_fails(by_errors(0.01), vec![[failures([(100, 100); 10]), failures([(1_000, 1_000), (1_000, 0)])]], WITHIN)]
#[case::a_predecessor_of_one_period(by_errors(0.01), vec![[failures([(5_000, 50)]), failures([(500, 25); 10])]], UNDECIDED)]
#[case::the_same_times(by_latency(), vec![[latencies(TIMES, 30), latencies(TIMES, 20)]], WITHIN)]
#[case::the_same_times_in_few_requests(by_latency(), vec![[latencies(TIMES, 30), latencies([(100, 45), (119, 4), (141, 1), (BEYOND, 0)], 1)]], UNDECIDED)]
#[case::slower_by_a_seventh(by_latency(), vec![[latencies(TIMES, 30), latencies([(100, 700), (119, 220), (141, 70), (BEYOND, 10)], 20)]], WITHIN)]
#[case::slower_by_two_fifths(by_latency(), vec![[latencies(TIMES, 30), latencies([(100, 600), (119, 180), (141, 140), (168, 60), (BEYOND, 20)], 20)]], EXCEEDED)]
#[case::slower_than_the_last_bound(by_latency(), vec![[latencies(TIMES, 30), latencies([(100, 0), (141, 0), (168, 0), (BEYOND, 1_000)], 10)]], EXCEEDED)]
#[case::beyond_a_last_bound_that_is_allowed(by_latency(), vec![[latencies([(100, 500), (119, 480), (BEYOND, 20)], 30), latencies([(100, 0), (119, 0), (BEYOND, 1_000)], 10)]], COARSE)]
#[case::one_bucket_wider_than_the_limit(by_latency(), vec![[latencies([(100, 0), (1_000, 1_000)], 30), latencies([(100, 0), (1_000, 1_000)], 20)]], COARSE)]
#[case::first_bucket_wider_than_the_limit(by_latency(), vec![[latencies([(1_000, 1_000), (BEYOND, 0)], 30), latencies([(1_000, 1_000), (BEYOND, 0)], 20)]], COARSE)]
#[case::first_bucket_nobody_would_notice(by_latency(), vec![[latencies([(1, 1_000), (2, 0)], 30), latencies([(1, 1_000), (2, 0)], 20)]], WITHIN)]
#[case::bound_the_new_release_lacks(by_latency(), vec![[latencies([(100, 0), (120, 950), (1_000, 50)], 30), latencies([(100, 0), (1_000, 1_000)], 20)]], COARSE)]
#[case::bound_the_predecessor_lacks(by_latency(), vec![[latencies([(100, 0), (1_000, 1_000)], 30), latencies([(100, 0), (120, 950), (1_000, 50)], 20)]], COARSE)]
#[case::no_bound_in_common(by_latency(), vec![[latencies([(300, 500), (BEYOND, 500)], 30), latencies([(200, 500), (BEYOND, 500)], 20)]], COARSE)]
#[case::other_bounds_around_empty_buckets(by_latency(), vec![[latencies([(80, 0), (90, 1_000)], 30), latencies([(300, 0), (330, 1_000)], 20)]], EXCEEDED)]
#[case::next_to_a_wide_bucket(by_latency(), vec![[latencies([(100, 0), (250, 1_000), (500, 0)], 30), latencies([(100, 0), (250, 0), (500, 1_000)], 20)]], COARSE)]
#[case::faster_than_a_wide_bucket(by_latency(), vec![[latencies([(50, 0), (100, 0), (1_000, 1_000)], 30), latencies([(50, 1_000), (100, 0), (1_000, 0)], 20)]], WITHIN)]
#[case::no_request_yet(by_latency(), vec![[latencies(TIMES, 30), latencies([], 20)]], UNDECIDED)]
#[case::no_success_before_to_compare_with(by_latency(), vec![[failures([(1_000, 1_000); 30]), latencies(TIMES, 20)]], WITHIN)]
#[case::restarts_that_are_allowed(by_errors_and_restarts(), vec![[WORKER, restarted(2)]], WITHIN)]
#[case::one_restart_too_many(by_errors_and_restarts(), vec![[WORKER, restarted(3)]], EXCEEDED)]
#[case::failures_whose_restarts_nobody_read(by_errors_and_restarts(), vec![[steady(30), Sample { restarts: None, ..failures([(500, 25); 10]) }]], EXCEEDED)]
#[case::one_program_is_worse(by_errors_and_restarts(), vec![[steady(30), steady(10)], [steady(30), failures([(500, 25); 10])], [WORKER, restarted(0)]], EXCEEDED)]
#[case::one_program_has_no_requests_yet(by_errors_and_restarts(), vec![[steady(30), steady(10)], [steady(30), failures([(0, 0); 10])], [WORKER, restarted(0)]], UNDECIDED)]
#[case::every_program_runs_as_before(by_errors_and_restarts(), vec![[steady(30), steady(10)], [steady(30), steady(10)], [WORKER, restarted(0)]], WITHIN)]
fn a_release_is_as_good_as_the_worst_of_its_programs_and_worse_once_neither_chance_nor_usual_bursts_nor_wide_buckets_explain_it(
    #[case] limits: Result<Limits, Failure>,
    #[case] programs: Vec<[Sample; 2]>,
    #[case] is_expected: Expected,
) -> Result<(), Failure> {
    let verdict = limits?.compare(programs.iter().map(|[stable, candidate]| (Some(stable), candidate)));
    assert!(is_expected(&verdict), "{verdict}");
    Ok(())
}

#[test]
fn a_first_release_is_measured_from_zero() -> Result<(), Failure> {
    let limits = by_errors_and_latency()?;
    let verdict = limits.compare([(None, &failures([(200, 2); 10]))]);
    let Verdict::Inconclusive(gaps) = &verdict else { return Err(verdict.to_string().into()) };
    let (Gap::Undecided(Measure::Errors { candidate: Interval { low, high }, stable, .. }), []) = gaps.split_first() else { return Err(verdict.to_string().into()) };
    assert_eq!(*stable, Interval { low: 0.0, high: 0.0 });
    assert!((low - 0.003_580).abs() < 1.0e-6 && (high - 0.020_755).abs() < 1.0e-6, "{low} to {high}");
    Ok(())
}

#[rstest]
#[case::nothing_runs_yet(vec![], &[Signal::Errors, Signal::Latency, Signal::Restarts])]
#[case::a_program_beside_a_worker(vec![twice(restarted(0)), twice(Sample::default())], &[Signal::Errors, Signal::Latency, Signal::Restarts])]
#[case::a_predecessor(vec![[Sample::default(), failures([(1_000, 0); 10])]], &[Signal::Errors, Signal::Latency])]
#[case::which_requests_failed(vec![twice(unjudged(latencies(TIMES, 30)))], &[Signal::Errors])]
#[case::restarts_of_a_worker(vec![twice(WORKER)], &[Signal::Restarts])]
#[case::nothing_where_workers_run_alone(vec![twice(restarted(0)), twice(restarted(0))], &[])]
fn what_nobody_read_is_undecided_and_what_serves_no_requests_is_not(#[case] programs: Vec<[Sample; 2]>, #[case] unread: &[Signal]) -> Result<(), Failure> {
    let limits = Limits { restarts: Some(0), ..by_errors_and_latency()? };
    let verdict = limits.compare(programs.iter().map(|[stable, candidate]| (Some(stable), candidate)));
    let gaps = match &verdict {
        Verdict::Inconclusive(gaps) => gaps.iter().cloned().collect::<Vec<_>>(),
        Verdict::Within(_) | Verdict::Exceeded(_) => Vec::new(),
    };
    assert_eq!(gaps, unread.iter().copied().map(Gap::Unread).collect::<Vec<_>>(), "{verdict}");
    Ok(())
}

#[test]
fn a_sample_begins_with_the_first_period_that_lies_behind_its_start_as_a_whole() {
    let latencies = Histogram::from_iter([(Duration::from_millis(100), 980), (Duration::from_millis(200), 20)]);
    let period = |second, succeeded, failed| {
        let traffic = Traffic { outcomes: Outcomes { succeeded, failed, .. }, latencies: latencies.clone() };
        (at(second - 60), RequestPeriod { through: at(second), counted_after: at(second - 60) - Duration::from_mins(1), traffic })
    };
    let release = ReleaseStatistics { periods: BTreeMap::from([period(600, 0, 1_000), period(660, 1_000, 0)]), restarts: BTreeMap::from([(at(540), 3), (at(600), 0)]), ..ReleaseStatistics::default() };
    let whole = Sample { requests: Some(vec![Traffic { outcomes: Outcomes { succeeded: 1_000, .. }, latencies }]), restarts: Some(0) };
    assert_eq!(Sample::since(&release, at(600)), whole);
}

// --- [DURATIONS]

#[rstest]
#[case::at_the_whole_traffic(by_errors(0.01), vec![failures([(500, 5); 30])], 1.0, Some(10))]
#[case::at_a_twentieth_of_it(by_errors(0.01), vec![failures([(500, 5); 30])], 0.05, Some(134))]
#[case::for_two_programs(by_errors(0.01), vec![failures([(500, 5); 30]), failures([(500, 5); 30])], 1.0, Some(11))]
#[case::beside_a_worker(by_errors(0.01), vec![failures([(500, 5); 30]), WORKER], 1.0, Some(10))]
#[case::after_failures_alone(by_errors_and_latency(), vec![failures([(500, 500); 30])], 1.0, Some(1))]
#[case::while_no_failure_is_allowed(by_errors(0.0), vec![failures([(500, 5); 30])], 1.0, None)]
#[case::where_requests_have_no_limit(Ok(Limits { restarts: Some(0), .. }), vec![failures([(500, 5); 30])], 1.0, None)]
#[case::after_a_release_nobody_read(by_errors(0.01), vec![Sample::default()], 1.0, None)]
fn a_step_lasts_as_many_periods_as_an_equal_release_needs(
    #[case] limits: Result<Limits, Failure>,
    #[case] stable: Vec<Sample>,
    #[case] traffic: f64,
    #[case] periods: Option<u32>,
) -> Result<(), Failure> {
    assert_eq!(limits?.needed(&stable, share(traffic)?), periods);
    Ok(())
}

#[rstest]
#[case::by_errors(by_errors(0.01))]
#[case::by_latency(by_latency())]
fn a_step_lasts_until_an_equal_release_is_within(#[case] limits: Result<Limits, Failure>) -> Result<(), Failure> {
    let limits = limits?;
    let stable = |periods| served([(100, 180), (119, 16), (141, 2), (BEYOND, 2)], 2, periods);
    let needed = usize::try_from(limits.needed(&[stable(30)], share(0.5)?).ok_or("no time is enough")?)?;
    let judged = |periods: usize| limits.compare([(Some(&halved(stable(30 + periods), 30)), &halved(stable(periods), 0))]);
    let (enough, short) = (judged(needed), judged(needed - 1));
    assert!(WITHIN(&enough), "after {needed} periods {enough}");
    assert!(UNDECIDED(&short), "after one less than {needed} periods {short}");
    Ok(())
}

// --- [RELATIONS]

#[property_test]
fn more_failures_never_improve_a_verdict(#[strategy = vec((1..400_u64, 0..400_u64), 1..12)] stable: Vec<(u64, u64)>, #[strategy = vec((0..400_u64, 0..400_u64), 1..12)] candidate: Vec<(u64, u64)>) {
    let limits = Limits { errors: Some(Share::try_from(0.05)?), .. };
    let stable = failures(stable.into_iter().map(|(requests, failed)| (requests, failed.min(requests))));
    let judged = |added: bool| {
        let periods = candidate.iter().map(|&(failed, more)| (400, if added { (failed + more).min(400) } else { failed }));
        limits.compare([(Some(&stable), &failures(periods))])
    };
    let (before, after) = (judged(false), judged(true));
    prop_assert!(!EXCEEDED(&before) || EXCEEDED(&after), "{before}, then {after}");
    prop_assert!(!WITHIN(&after) || WITHIN(&before), "{before}, then {after}");
}
