use core::error::Error;
use core::iter;
use core::num::NonZero;
use core::time::Duration;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::{NEVec, nev};
use proptest::collection::vec;
use proptest::prelude::any;
use proptest::test_runner::TestCaseError;
use proptest::{prop_assert, property_test};
use rstest::rstest;
use zirbana_rollouts::autoscaling::{Autoscaler, Backlog, Cause, Desired, Load, Policy, PolicyError, RequestRate, Requests, Target, Worker};
use zirbana_rollouts::copies::{Weight, WeightError};

// --- [VALUES] --------------------------------------------------------------------------

const MOST: NonZero<u16> = NonZero::new(20).unwrap();
const AGE: Target = Target::QueueAge(Duration::from_secs(30));

// --- [OPERATIONS] ----------------------------------------------------------------------

fn counts(policy: &Policy, first: usize, readings: impl IntoIterator<Item = Load>) -> Vec<usize> {
    let followed = readings.into_iter().zip(1..).scan(declared(first), |scaler, (load, at)| {
        *scaler = scaler.clone().advance(policy, &load, minute(at));
        Some(scaler.desired().copies)
    });
    followed.collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn cpu() -> Result<Target, WeightError> { Weight::try_from(0.7).map(Target::Cpu) }
fn requests() -> Result<Target, PolicyError> { RequestRate::try_from(50.0).map(Target::Requests) }

fn web() -> Result<Policy, Box<dyn Error>> { Ok(Policy::new(2, MOST, nev![cpu()?, requests()?], None)?) }
fn worker() -> Result<Policy, Box<dyn Error>> { Ok(Policy::new(0, MOST, nev![AGE], None)?) }
fn renderer() -> Result<Policy, Box<dyn Error>> { Ok(Policy::new(0, MOST, nev![AGE, cpu()?, Target::Memory(Weight::try_from(0.7)?)], None)?) }

fn minute(count: i64) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::from_mins(count) }

fn used(cpu: impl IntoIterator<Item = f64>, serving: usize, per_second: f64) -> Load {
    Load { serving, cpu: Some(cpu.into_iter().collect()), requests: Some(Requests { per_second, is_complete: true }), .. }
}

fn alike(serving: usize, cpu: f64, per_second: f64) -> Load { used(iter::repeat_n(cpu, serving), serving, per_second) }
fn filled(serving: usize, memory: f64) -> Load { Load { serving, memory: Some(vec![memory; serving]), queues: Some(vec![]), .. } }
fn queued(serving: usize, backlog: Backlog) -> Load { Load { serving, queues: Some(vec![backlog]), .. } }
fn jobs(serving: usize, ready: u64, leased: u64) -> Load { queued(serving, Backlog { ready, leased, .. }) }

fn paced(ready: u64, oldest_seconds: u64, attempt_milliseconds: u64, slots: u16) -> Backlog {
    let worker = NonZero::new(slots).map(|slots| Worker { slots, attempt: Duration::from_millis(attempt_milliseconds) });
    Backlog { ready, oldest_ready: Some(Duration::from_secs(oldest_seconds)), worker, .. }
}

fn declared(copies: usize) -> Autoscaler { Autoscaler::new(Desired { copies, since: minute(0), cause: Cause::Declared }, minute(0)) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::a_tenfold_peak_at_once_and_its_calm_after_five_minutes(2, vec![(1, alike(2, 0.05, 80.0), 2), (1, alike(2, 0.8, 800.0), 16), (4, alike(16, 0.05, 80.0), 16), (1, alike(16, 0.05, 80.0), 2)])]
#[case::copies_at_their_limit_by_doubling_once_those_it_asked_for_serve(2, vec![(2, alike(2, 1.0, 0.0), 4), (1, alike(4, 1.0, 0.0), 8)])]
#[case::one_target_unread_and_the_other_exceeded(10, vec![(19, Load { serving: 10, requests: Some(Requests { per_second: 900.0, is_complete: true }), .. }, 18)])]
#[case::copies_without_free_memory(10, vec![(1, filled(10, 1.0), 20)], renderer())]
#[case::a_worker_that_found_no_machine(0, vec![(1, jobs(0, 1, 0), 1), (1, jobs(0, 0, 1), 1), (4, jobs(0, 0, 0), 1), (1, jobs(0, 0, 0), 0)], worker())]
#[case::no_entrance_missed_once_in_a_calm(
    10,
    vec![(3, alike(10, 0.05, 10.0), 10), (1, Load { requests: Some(Requests { per_second: 5.0, is_complete: false }), ..alike(10, 0.05, 0.0) }, 10), (1, alike(10, 0.05, 10.0), 2)]
)]
#[case::no_target_missed_once_in_a_calm(10, vec![(3, alike(10, 0.05, 10.0), 10), (1, Load { cpu: None, ..used([], 10, 10.0) }, 10), (1, alike(10, 0.05, 10.0), 2)])]
#[case::no_use_within_a_tenth_of_the_target(10, vec![(19, alike(10, 0.75, 0.0), 10)])]
#[case::no_busy_copies_beside_silent_ones(10, vec![(19, used([0.85, 0.85], 10, 0.0), 10)])]
#[case::no_copy_at_its_limit_beside_silent_ones(10, vec![(19, used([1.0], 10, 0.0), 10)])]
#[case::no_visitors_who_find_no_copy(10, vec![(19, used([0.0; 10], 0, 0.0), 10)])]
#[case::no_loss_of_copies(16, vec![(1, alike(16, 0.65, 790.0), 16), (1, Load { requests: None, ..alike(4, 1.0, 0.0) }, 16), (17, used([], 0, 0.0), 16)])]
#[case::no_second_release_side_by_side(10, vec![(1, alike(10, 0.65, 480.0), 10), (1, alike(20, 0.325, 480.0), 10)])]
#[case::no_memory_of_a_second_release(3, vec![(19, filled(6, 0.6), 3)], renderer())]
#[case::no_full_copy_on_its_way_out(0, vec![(1, Load { cpu: Some(vec![1.0]), ..filled(1, 1.0) }, 0)], renderer())]
fn a_count_follows(#[case] first: usize, #[case] minutes: Vec<(usize, Load, usize)>, #[case(default(web()))] policy: Result<Policy, Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let (readings, expected) = minutes.into_iter().flat_map(|(minutes, load, copies)| iter::repeat_n((load, copies), minutes)).unzip::<_, _, Vec<_>, Vec<_>>();
    assert_eq!(counts(&policy?, first, readings), expected);
    Ok(())
}

#[rstest]
#[case::a_delayed_job_comes_due(0, Backlog { next_ready: Some(Duration::from_secs(20)), .. }, 1)]
#[case::a_delayed_job_lies_ahead(0, Backlog { next_ready: Some(Duration::from_hours(1)), .. }, 0)]
#[case::jobs_that_wait_since_long(0, paced(300, 3_600, 500, 1), 5)]
#[case::more_jobs_arrive_meanwhile(0, Backlog { arrivals_per_second: 6.0, ..paced(600, 0, 500, 1) }, 13)]
#[case::less_than_one_job_expected(0, Backlog { arrivals_per_second: 0.001, .. }, 0)]
#[case::more_jobs_arrive_than_wait(0, Backlog { arrivals_per_second: 5.0, ..paced(2, 0, 1_000, 1) }, 6)]
#[case::each_job_has_a_slot(1, paced(10, 3_600, 60_000, 10), 1)]
#[case::one_job_has_no_slot(1, paced(11, 3_600, 60_000, 10), 2)]
#[case::jobs_under_way_alone(4, Backlog { leased: 4, ..paced(0, 0, 500, 1) }, 4)]
#[case::the_pace_is_unknown(3, paced(1_000, 10, 0, 10), 3)]
#[case::the_pace_is_unknown_and_a_job_is_late(3, paced(1_000, 3_600, 0, 10), 6)]
fn a_queue_gets_the_workers_its_jobs_need(#[case] serving: usize, #[case] backlog: Backlog, #[case] expected: usize) -> Result<(), Box<dyn Error>> {
    assert_eq!(counts(&worker()?, serving, [queued(serving, backlog)]), [expected]);
    Ok(())
}

#[test]
fn a_count_that_a_former_need_holds_names_that_need() -> Result<(), Box<dyn Error>> {
    let readings = [(1, alike(2, 0.0, 800.0)), (3, alike(2, 0.0, 400.0)), (5, alike(2, 0.8, 0.0)), (6, alike(2, 0.8, 0.0))];
    let policy = web()?;
    let held = readings.iter().fold(declared(2), |scaler, (at, load)| scaler.advance(&policy, load, minute(*at)));
    assert_eq!(held.desired(), Desired { copies: 8, since: minute(6), cause: Cause::Target(requests()?) });
    Ok(())
}

#[test]
fn another_program_goes_on_from_the_recorded_count() -> Result<(), Box<dyn Error>> {
    let recorded = Desired { copies: 12, since: minute(0), cause: Cause::Target(cpu()?) };
    assert_eq!(Autoscaler::new(recorded, minute(60)).advance(&web()?, &alike(2, 0.05, 10.0), minute(61)).desired(), recorded);
    Ok(())
}

#[test]
fn another_range_holds_at_once_and_keeps_what_former_readings_needed() -> Result<(), Box<dyn Error>> {
    let range = |min: u16, max: u16| Ok::<_, Box<dyn Error>>(Policy::new(min, NonZero::new(max).ok_or("no copies")?, nev![requests()?], None)?);
    let calm = |scaler: Autoscaler, policy: &Policy, at: i64| scaler.advance(policy, &alike(16, 0.0, 80.0), minute(at));
    let peak = declared(2).advance(&range(2, 20)?, &alike(2, 0.0, 800.0), minute(1));
    let lowered = calm(peak, &range(2, 12)?, 2);
    let raised = calm(lowered.clone(), &range(2, 20)?, 3);
    let calmed = calm(raised.clone(), &range(5, 20)?, 6);
    assert_eq!([lowered, raised, calmed].map(|scaler| scaler.desired().copies), [12, 16, 5]);
    Ok(())
}

#[property_test]
fn a_count_stays_in_its_range_covers_each_need_of_the_window_and_falls_at_whole_readings_alone(#[strategy = vec((0..2_000_u16, any::<bool>()), 1..40)] readings: Vec<(u16, bool)>) {
    let policy = web().map_err(|failure| TestCaseError::fail(failure.to_string()))?;
    let loads = readings.iter().map(|&(rate, is_complete)| Load { requests: Some(Requests { per_second: rate.into(), is_complete }), ..alike(2, 0.0, 0.0) });
    let counts = iter::chain([2], counts(&policy, 2, loads)).tuple_windows();
    for (at, ((former, copies), (_, is_complete))) in counts.zip(&readings).enumerate() {
        let window = readings.iter().take(at + 1).rev().take(5).map(|(rate, _)| *rate).max().unwrap_or_default();
        prop_assert!((2..=20).contains(&copies) && copies * 55 >= usize::from(window).min(1_000), "{copies} copies for {window} requests per second");
        prop_assert!(copies >= former || *is_complete, "{former} copies fall to {copies} though an entrance was not read");
    }
}

#[rstest]
#[case::more_at_least_than_at_most(21, nev![AGE], PolicyError::Range)]
#[case::asleep_with_nothing_that_wakes(0, nev![Target::Cpu(Weight::WHOLE)], PolicyError::Asleep)]
#[case::one_measure_with_two_targets(1, nev![AGE, Target::QueueAge(Duration::from_secs(5))], PolicyError::Repeated)]
#[case::a_job_that_may_not_wait(1, nev![Target::QueueAge(Duration::ZERO)], PolicyError::Age)]
#[case::a_use_no_copy_goes_beyond(1, nev![Target::Memory(Weight::WHOLE)], PolicyError::Unreachable)]
fn a_policy_that_cannot_work_is_refused(#[case] min: u16, #[case] targets: NEVec<Target>, #[case] expected: PolicyError) {
    assert_eq!(Policy::new(min, MOST, targets, None), Err(expected));
}
