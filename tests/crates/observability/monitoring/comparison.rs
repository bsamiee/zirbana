use core::{iter, slice, time::Duration};
use std::collections::BTreeMap;

use proptest::collection::vec;
use proptest::{prop_assert, property_test};
use rstest::rstest;
use zirbana_monitoring::comparison::{Gap, Interval, Limits, Measure, Outcomes, Requests, Sample, Share, Signal, Traffic, Verdict};
use zirbana_telemetry::metrics::{Histogram, Spacing};
use zirbana_telemetry::storage::{self, ReleaseStatistics, RequestPeriod};

use crate::{Failure, at};

// --- [TYPES] ---------------------------------------------------------------------------

type Expected = fn(&Verdict) -> bool;

// --- [FIXTURES] ------------------------------------------------------------------------

const WITHIN: Expected = |verdict| matches!(verdict, Verdict::Within(_));
const EXCEEDED: Expected = |verdict| matches!(verdict, Verdict::Exceeded(_));
const UNDECIDED: Expected = |verdict| matches!(verdict, Verdict::Inconclusive(gaps) if gaps.iter().all(|gap| matches!(gap, Gap::Undecided(_))));
const COARSE: Expected = |verdict| matches!(verdict, Verdict::Inconclusive(gaps) if gaps.iter().all(|gap| matches!(gap, Gap::Coarse(_))));

const BEYOND: u64 = u64::MAX;
const TIMES: [(u64, u64); 4] = [(100, 900), (119, 80), (141, 14), (BEYOND, 6)];
const WORKER: Sample = Sample { requests: Requests::Unserved, restarts: None };

fn failures(periods: impl IntoIterator<Item = (u64, u64)>) -> Sample {
    let periods = periods.into_iter().map(|(requests, failed)| Traffic { outcomes: Some(Outcomes { succeeded: requests.saturating_sub(failed), failed }), ..Traffic::default() });
    Sample { requests: periods.collect(), restarts: None }
}

fn latencies<const BUCKETS: usize>(buckets: [(u64, u64); BUCKETS], periods: usize) -> Sample { served(buckets, 0, periods) }

fn served<const BUCKETS: usize>(buckets: [(u64, u64); BUCKETS], failed: u64, periods: usize) -> Sample {
    let bound = |milliseconds| if milliseconds == BEYOND { Duration::MAX } else { Duration::from_millis(milliseconds) };
    let latencies = BTreeMap::from(buckets.map(|(milliseconds, requests)| (bound(milliseconds), requests)));
    let outcomes = Outcomes { succeeded: latencies.values().sum(), failed };
    Sample { requests: vec![Traffic { outcomes: Some(outcomes), latencies }; periods].into_iter().collect(), restarts: None }
}

fn halved(sample: Sample, whole: usize) -> Sample {
    let half = |Traffic { outcomes, latencies }: Traffic| Traffic {
        outcomes: outcomes.map(|Outcomes { succeeded, failed }| Outcomes { succeeded: succeeded / 2, failed: failed / 2 }),
        latencies: latencies.into_iter().map(|(bound, requests)| (bound, requests / 2)).collect(),
    };
    let requests = match sample.requests {
        Requests::Periods(periods) => periods.into_iter().enumerate().map(|(index, period)| if index < whole { period } else { half(period) }).collect(),
        unread => unread,
    };
    Sample { requests, ..sample }
}

fn share(fraction: f64) -> Result<Share, Failure> { Ok(Share::try_from(fraction)?) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::five_times_the_failures(vec![(500, 25); 10], vec![(500, 5); 10], 0.01, EXCEEDED)]
#[case::the_same_failures(vec![(1_000, 10); 100], vec![(1_000, 10); 100], 0.01, WITHIN)]
#[case::one_failure_of_three(vec![(3, 1)], vec![(500, 5); 10], 0.01, UNDECIDED)]
#[case::requests_that_never_came(vec![(0, 0); 10], vec![(500, 5); 10], 0.01, UNDECIDED)]
#[case::requests_that_never_came_after_failures_alone(vec![(0, 0); 10], vec![(500, 500); 10], 0.01, UNDECIDED)]
#[case::bursts_the_predecessor_had_as_well(vec![(500, 50), (500, 0), (500, 50)], [(500, 50), (500, 0), (500, 0), (500, 0), (500, 0)].repeat(6), 0.0, UNDECIDED)]
#[case::one_bad_period([vec![(1_000, 10); 9], vec![(1_000, 400)]].concat(), vec![(1_000, 10); 30], 0.01, UNDECIDED)]
#[case::an_outage_after_a_calm_start([[(1_000, 0); 5], [(1_000, 1_000); 5]].concat(), vec![(1_000, 0); 30], 0.01, EXCEEDED)]
#[case::steady_failures_in_a_twentieth_of_the_traffic(vec![(500, 25); 30], [(10_000, 0), (10_000, 200)].repeat(15), 0.01, EXCEEDED)]
#[case::one_failed_request_in_a_quiet_period_before(vec![(5_000, 100); 10], [vec![(10_000, 1); 29], vec![(1, 1)]].concat(), 0.01, EXCEEDED)]
#[case::a_predecessor_that_always_fails(vec![(1_000, 1_000), (1_000, 0)], vec![(100, 100); 10], 0.01, WITHIN)]
#[case::a_predecessor_of_one_period(vec![(500, 25); 10], vec![(500, 5)], 0.01, UNDECIDED)]
fn failures_decide_once_neither_chance_nor_usual_bursts_explain_them(
    #[case] candidate: Vec<(u64, u64)>,
    #[case] stable: Vec<(u64, u64)>,
    #[case] limit: f64,
    #[case] is_expected: Expected,
) -> Result<(), Failure> {
    let verdict = Limits { errors: Some(share(limit)?), .. }.compare(&[(Some(&failures(stable)), &failures(candidate))]);
    assert!(is_expected(&verdict), "{verdict}");
    Ok(())
}

#[test]
fn a_first_release_is_measured_from_zero() -> Result<(), Failure> {
    let limits = Limits { errors: Some(share(0.01)?), latency: Some(share(0.2)?), .. };
    let verdict = limits.compare(&[(None, &failures([(200, 2); 10]))]);
    let Verdict::Inconclusive(gaps) = &verdict else { return Err(verdict.to_string().into()) };
    let (Gap::Undecided(Measure::Errors { candidate: Interval { low, high }, stable, .. }), []) = gaps.split_first() else { return Err(verdict.to_string().into()) };
    assert_eq!(*stable, Interval { low: 0.0, high: 0.0 });
    assert!((low - 0.003_580).abs() < 1.0e-6 && (high - 0.020_755).abs() < 1.0e-6, "{low} to {high}");
    Ok(())
}

#[rstest]
#[case::the_same_times(latencies(TIMES, 20), latencies(TIMES, 30), WITHIN)]
#[case::the_same_times_in_few_requests(latencies([(100, 45), (119, 4), (141, 1), (BEYOND, 0)], 1), latencies(TIMES, 30), UNDECIDED)]
#[case::slower_by_a_seventh(latencies([(100, 700), (119, 220), (141, 70), (BEYOND, 10)], 20), latencies(TIMES, 30), WITHIN)]
#[case::slower_by_two_fifths(latencies([(100, 600), (119, 180), (141, 140), (168, 60), (BEYOND, 20)], 20), latencies(TIMES, 30), EXCEEDED)]
#[case::slower_than_the_last_bound(latencies([(100, 0), (141, 0), (168, 0), (BEYOND, 1_000)], 10), latencies(TIMES, 30), EXCEEDED)]
#[case::beyond_a_last_bound_that_is_allowed(latencies([(100, 0), (119, 0), (BEYOND, 1_000)], 10), latencies([(100, 500), (119, 480), (BEYOND, 20)], 30), COARSE)]
#[case::one_bucket_wider_than_the_limit(latencies([(100, 0), (1_000, 1_000)], 20), latencies([(100, 0), (1_000, 1_000)], 30), COARSE)]
#[case::first_bucket_wider_than_the_limit(latencies([(1_000, 1_000), (BEYOND, 0)], 20), latencies([(1_000, 1_000), (BEYOND, 0)], 30), COARSE)]
#[case::first_bucket_nobody_would_notice(latencies([(1, 1_000), (2, 0)], 20), latencies([(1, 1_000), (2, 0)], 30), WITHIN)]
#[case::bound_the_new_release_lacks(latencies([(100, 0), (1_000, 1_000)], 20), latencies([(100, 0), (120, 950), (1_000, 50)], 30), COARSE)]
#[case::bound_the_predecessor_lacks(latencies([(100, 0), (120, 950), (1_000, 50)], 20), latencies([(100, 0), (1_000, 1_000)], 30), COARSE)]
#[case::no_bound_in_common(latencies([(200, 500), (BEYOND, 500)], 20), latencies([(300, 500), (BEYOND, 500)], 30), COARSE)]
#[case::other_bounds_around_empty_buckets(latencies([(300, 0), (330, 1_000)], 20), latencies([(80, 0), (90, 1_000)], 30), EXCEEDED)]
#[case::next_to_a_wide_bucket(latencies([(100, 0), (250, 0), (500, 1_000)], 20), latencies([(100, 0), (250, 1_000), (500, 0)], 30), COARSE)]
#[case::faster_than_a_wide_bucket(latencies([(50, 1_000), (100, 0), (1_000, 0)], 20), latencies([(50, 0), (100, 0), (1_000, 1_000)], 30), WITHIN)]
#[case::no_request_yet(latencies([], 20), latencies(TIMES, 30), UNDECIDED)]
#[case::no_success_before_to_compare_with(latencies(TIMES, 20), failures(vec![(1_000, 1_000); 30]), WITHIN)]
fn a_percentile_may_rise_by_a_fifth(#[case] candidate: Sample, #[case] stable: Sample, #[case] is_expected: Expected) -> Result<(), Failure> {
    let verdict = Limits { latency: Some(share(0.2)?), .. }.compare(&[(Some(&stable), &candidate)]);
    assert!(is_expected(&verdict), "{verdict}");
    Ok(())
}

#[rstest]
#[case::allowed(Some(2), WITHIN)]
#[case::one_too_many(Some(3), EXCEEDED)]
fn restarts_count_without_traffic(#[case] restarts: Option<u64>, #[case] is_expected: Expected) {
    let limits = Limits { restarts: Some(2), .. };
    let verdict = limits.compare(&[(Some(&Sample::default()), &Sample { restarts, ..Sample::default() })]);
    assert!(is_expected(&verdict), "{verdict}");
}

#[test]
fn a_reading_that_is_missing_holds_the_release() -> Result<(), Failure> {
    let limits = Limits { errors: Some(share(0.01)?), restarts: Some(0), .. };
    let verdict = limits.compare(&[(Some(&Sample::default()), &failures([(1_000, 0); 10]))]);
    let Verdict::Inconclusive(gaps) = &verdict else { return Err(verdict.to_string().into()) };
    assert_eq!(gaps.split_first(), (&Gap::Unread(Signal::Errors), &[Gap::Unread(Signal::Restarts)][..]));
    Ok(())
}

#[test]
fn a_breach_counts_beside_a_reading_that_is_missing() -> Result<(), Failure> {
    let verdict = Limits { errors: Some(share(0.01)?), restarts: Some(0), .. }.compare(&[(Some(&failures([(500, 5); 30])), &failures([(500, 25); 10]))]);
    assert!(EXCEEDED(&verdict), "{verdict}");
    Ok(())
}

#[rstest]
#[case::by_errors(Limits { errors: Some(share(0.01)?), .. })]
#[case::by_latency(Limits { latency: Some(share(0.2)?), .. })]
fn a_step_lasts_until_an_equal_release_is_within(#[case] limits: Limits) -> Result<(), Failure> {
    let stable = |periods| served([(100, 180), (119, 16), (141, 2), (BEYOND, 2)], 2, periods);
    let needed = usize::try_from(limits.needed(&[stable(30)], share(0.5)?).ok_or("no time is enough")?)?;
    let judged = |periods: usize| limits.compare(&[(Some(&halved(stable(30 + periods), 30)), &halved(stable(periods), 0))]);
    let (enough, short) = (judged(needed), judged(needed - 1));
    assert!(WITHIN(&enough), "after {needed} periods {enough}");
    assert!(UNDECIDED(&short), "after one less than {needed} periods {short}");
    Ok(())
}

#[test]
fn no_time_is_enough_for_a_limit_of_zero_without_a_predecessor_or_without_a_limit_on_requests() -> Result<(), Failure> {
    let stable = failures(vec![(500, 5); 30]);
    assert_eq!(Limits { errors: Some(share(0.0)?), .. }.needed(slice::from_ref(&stable), share(1.0)?), None);
    assert_eq!(Limits { restarts: Some(0), .. }.needed(&[stable], share(1.0)?), None);
    assert_eq!(Limits { errors: Some(share(0.01)?), .. }.needed(&[Sample::default()], share(1.0)?), None);
    Ok(())
}

#[test]
fn a_release_that_ends_an_outage_can_be_judged_in_time() -> Result<(), Failure> {
    let (limits, outage) = (Limits { errors: Some(share(0.01)?), latency: Some(share(0.2)?), .. }, failures(vec![(500, 500); 30]));
    assert!(limits.needed(slice::from_ref(&outage), share(1.0)?).is_some());
    let verdict = limits.compare(&[(Some(&outage), &latencies(TIMES, 20))]);
    assert!(WITHIN(&verdict), "{verdict}");
    Ok(())
}

// --- [PROGRAMS]

#[rstest]
#[case::one_is_worse([(500, 25); 10], EXCEEDED)]
#[case::one_has_no_requests_yet([(0, 0); 10], UNDECIDED)]
#[case::both_run_as_before([(5_000, 50); 10], WITHIN)]
fn a_release_is_as_good_as_the_worst_of_its_programs(#[case] mail: [(u64, u64); 10], #[case] is_expected: Expected) -> Result<(), Failure> {
    let (stable, shop) = (failures([(5_000, 50); 30]), failures([(5_000, 50); 10]));
    let verdict = Limits { errors: Some(share(0.01)?), .. }.compare(&[(Some(&stable), &shop), (Some(&stable), &failures(mail)), (Some(&WORKER), &WORKER)]);
    assert!(is_expected(&verdict), "{verdict}");
    Ok(())
}

#[rstest]
#[case::nothing_runs_yet(vec![], Limits { errors: Some(share(0.01)?), restarts: Some(0), .. }, &[Gap::Unread(Signal::Errors), Gap::Unread(Signal::Restarts)])]
#[case::nobody_read_it(vec![Sample::default()], Limits { errors: Some(share(0.01)?), .. }, &[Gap::Unread(Signal::Errors)])]
#[case::nobody_read_it_beside_a_worker(vec![WORKER, Sample::default()], Limits { errors: Some(share(0.01)?), .. }, &[Gap::Unread(Signal::Errors)])]
#[case::workers_alone(vec![WORKER, WORKER], Limits { errors: Some(share(0.01)?), latency: Some(share(0.2)?), .. }, &[])]
#[case::workers_whose_restarts_nobody_read(vec![WORKER], Limits { errors: Some(share(0.01)?), restarts: Some(0), .. }, &[Gap::Unread(Signal::Restarts)])]
fn what_nobody_read_is_undecided_and_what_serves_no_requests_is_not(#[case] programs: Vec<Sample>, #[case] limits: Limits, #[case] unread: &[Gap]) -> Result<(), Failure> {
    let verdict = limits.compare(&programs.iter().map(|sample| (Some(sample), sample)).collect::<Vec<_>>());
    let gaps = match &verdict {
        Verdict::Inconclusive(gaps) => gaps.iter().cloned().collect::<Vec<_>>(),
        Verdict::Within(_) | Verdict::Exceeded(_) => Vec::new(),
    };
    assert_eq!((gaps.as_slice(), limits.needed(&programs, share(1.0)?)), (unread, None), "{verdict}");
    Ok(())
}

#[test]
fn each_further_program_that_serves_requests_asks_for_more_of_them() -> Result<(), Failure> {
    let limits = Limits { errors: Some(share(0.01)?), .. };
    let stable = failures([(500, 5); 30]);
    let needed = |programs: &[Sample]| Ok::<_, Failure>(limits.needed(programs, share(1.0)?));
    let alone = needed(slice::from_ref(&stable))?;
    assert_eq!(needed(&[WORKER, stable.clone()])?, alone);
    assert!(needed(&[stable.clone(), stable])? > alone);
    Ok(())
}

#[test]
fn latencies_count_where_nobody_knows_which_requests_failed() -> Result<(), Failure> {
    let latencies = Histogram::new(1_000, None, Spacing::Linear, [(0.1, 900), (0.119, 980), (0.141, 994)]).ok_or("the buckets contradict each other")?;
    let period = |second, outcomes| RequestPeriod { since: at(second - 60), through: at(second), counted_after: at(second - 60) - Duration::from_mins(1), outcomes, latencies: latencies.clone() };
    let failed = Some(storage::Outcomes { succeeded: 0, failed: 1_000 });
    let periods = (1..=30).map(|minute| period(60 * minute, failed.filter(|_| minute < 10))).collect();
    let release = ReleaseStatistics { periods, restarts: BTreeMap::from([(at(540), 3), (at(600), 0)]), ..ReleaseStatistics::default() };
    let sample = Sample::since(&release, at(600));
    assert_eq!(sample.restarts, Some(0), "restarts before the step belong to nobody it judges");
    let verdict = Limits { errors: Some(share(0.01)?), latency: Some(share(0.2)?), restarts: Some(0), .. }.compare(&[(Some(&sample), &sample)]);
    assert_eq!(verdict, Verdict::from(Gap::Unread(Signal::Errors)));
    assert!(WITHIN(&Limits { latency: Some(share(0.2)?), .. }.compare(&[(Some(&sample), &sample)])));
    Ok(())
}

#[test]
fn a_sample_begins_with_the_first_period_that_lies_behind_its_start_as_a_whole() -> Result<(), Failure> {
    let latencies = Histogram::new(1_000, None, Spacing::Linear, [(0.1, 900), (0.100_000_000_1, 980), (0.2, 1_000)]).ok_or("the buckets contradict each other")?;
    let period = |second, succeeded, failed| {
        let outcomes = Some(storage::Outcomes { succeeded, failed });
        RequestPeriod { since: at(second - 60), through: at(second), counted_after: at(second - 60) - Duration::from_mins(1), outcomes, latencies: latencies.clone() }
    };
    let release = ReleaseStatistics { periods: vec![period(600, 0, 1_000), period(660, 1_000, 0)], restarts: BTreeMap::from([(at(540), 5)]), ..ReleaseStatistics::default() };
    let outcomes = Some(Outcomes { succeeded: 1_000, failed: 0 });
    let latencies = BTreeMap::from([(Duration::from_millis(100), 980), (Duration::from_millis(200), 20), (Duration::MAX, 0)]);
    let whole = Sample { requests: iter::once(Traffic { outcomes, latencies }).collect(), restarts: None };
    assert_eq!(Sample::since(&release, at(600)), whole, "no request leaves with a bound that a duration cannot tell from the next");
    Ok(())
}

// --- [RELATIONS]

#[property_test]
fn more_failures_never_improve_a_verdict(#[strategy = vec((1..400_u64, 0..400_u64), 1..12)] stable: Vec<(u64, u64)>, #[strategy = vec((0..400_u64, 0..400_u64), 1..12)] candidate: Vec<(u64, u64)>) {
    let limits = Limits { errors: Some(Share::try_from(0.05)?), .. };
    let stable = failures(stable.into_iter().map(|(requests, failed)| (requests, failed.min(requests))));
    let judged = |added: bool| {
        let periods = candidate.iter().map(|&(failed, more)| (400, if added { (failed + more).min(400) } else { failed }));
        limits.compare(&[(Some(&stable), &failures(periods))])
    };
    let (before, after) = (judged(false), judged(true));
    prop_assert!(!EXCEEDED(&before) || EXCEEDED(&after), "{before}, then {after}");
    prop_assert!(!WITHIN(&after) || WITHIN(&before), "{before}, then {after}");
}
