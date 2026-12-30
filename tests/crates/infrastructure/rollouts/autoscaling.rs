use core::error::Error;
use core::num::NonZero;
use core::time::Duration;

use jiff::{SignedDuration, Timestamp};
use nonempty_collections::{NEVec, nev};
use proptest::collection::vec;
use proptest::test_runner::TestCaseError;
use proptest::{prop_assert, property_test};
use rstest::rstest;
use zirbana_rollouts::autoscaling::{Autoscaler, Backlog, Cause, Load, Policy, PolicyError, RequestRate, Requests, Target, Worker};
use zirbana_rollouts::copies::{Weight, WeightError};

// --- [FIXTURES] ------------------------------------------------------------------------

const MOST: NonZero<u16> = NonZero::new(20).unwrap();
const AGE: Target = Target::QueueAge(Duration::from_secs(30));

fn cpu() -> Result<Target, WeightError> { Weight::try_from(0.7).map(Target::Cpu) }

fn requests() -> Result<Target, PolicyError> { RequestRate::try_from(50.0).map(Target::Requests) }

fn web(serving: usize) -> Result<Autoscaler, Box<dyn Error>> { Ok(Autoscaler::new(&Policy::new(2, MOST, nev![cpu()?, requests()?], None)?, None, serving, minute(0))) }

fn worker() -> Result<Autoscaler, PolicyError> { Ok(Autoscaler::new(&Policy::new(0, MOST, nev![AGE], None)?, None, 0, minute(0))) }

fn minute(count: i64) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::from_mins(count) }

fn used(cpu: impl IntoIterator<Item = f64>, serving: usize, per_second: f64) -> Load {
    Load { serving, cpu: Some(cpu.into_iter().collect()), requests: Some(Requests { per_second, is_complete: true }), .. }
}

fn queued(serving: usize, backlog: Backlog) -> Load { Load { serving, queues: Some(vec![backlog]), .. } }

const fn paced(ready: u64, oldest: u64, attempt: Duration) -> Backlog {
    Backlog { ready, oldest_ready: Some(Duration::from_secs(oldest)), worker: Some(Worker { slots: NonZero::<u16>::MIN, attempt }), .. }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_tenfold_peak_gets_its_copies_at_once_and_gives_them_back_after_the_window() -> Result<(), Box<dyn Error>> {
    let calm = |serving: usize| used(vec![0.05; serving], serving, 80.0);
    let peak = web(2)?.advance(&calm(2), minute(1)).advance(&used([0.8; 2], 2, 800.0), minute(2));
    assert_eq!(peak.desired().copies, 16);
    let ebbing = (3..7).fold(peak, |scaler, at| scaler.advance(&calm(16), minute(at)));
    assert_eq!(ebbing.desired().copies, 16, "a calm of four minutes stops no copy");
    let after = ebbing.advance(&calm(16), minute(7)).desired();
    assert_eq!((after.copies, after.cause), (2, Cause::Target(cpu()?)));
    Ok(())
}

#[test]
fn a_count_that_a_former_need_holds_names_that_need() -> Result<(), Box<dyn Error>> {
    let of_requests = |per_second: f64, at: i64| (used([0.0; 2], 2, per_second), minute(at));
    let loads = [of_requests(800.0, 1), of_requests(400.0, 3), (used([0.8; 2], 2, 0.0), minute(5)), (used([0.8; 2], 2, 0.0), minute(6))];
    let held = loads.iter().fold(web(2)?, |scaler, (load, at)| scaler.advance(load, *at)).desired();
    assert_eq!((held.copies, held.since, held.cause), (8, minute(6), Cause::Target(requests()?)));
    Ok(())
}

#[test]
fn copies_at_their_limit_double_until_they_have_room() -> Result<(), Box<dyn Error>> {
    let exhausted = |scaler: Autoscaler, serving: usize, at: i64| scaler.advance(&used(vec![1.0; serving], serving, 0.0), minute(at));
    let first = exhausted(web(2)?, 2, 1);
    let starting = exhausted(first.clone(), 2, 2);
    assert_eq!((first.desired().copies, starting.desired().copies), (4, 4), "copies that still start are not asked for again");
    assert_eq!(exhausted(starting, 4, 3).desired().copies, 8);
    Ok(())
}

#[rstest]
#[case::idle_copies_beside_silent_ones(used([0.1, 0.1], 10, 0.0), 10)]
#[case::busy_copies_beside_silent_ones(used([0.85, 0.85], 10, 0.0), 10)]
#[case::one_target_unread(Load { serving: 10, requests: Some(Requests { per_second: 10.0, is_complete: true }), .. }, 10)]
#[case::one_target_unread_and_the_other_exceeded(Load { serving: 10, requests: Some(Requests { per_second: 900.0, is_complete: true }), .. }, 18)]
#[case::one_entrance_of_two_unread(Load { requests: Some(Requests { per_second: 100.0, is_complete: false }), ..used([0.0; 10], 10, 0.0) }, 10)]
#[case::one_entrance_of_two_overrun(Load { requests: Some(Requests { per_second: 900.0, is_complete: false }), ..used([0.0; 10], 10, 0.0) }, 18)]
#[case::less_than_a_tenth_above_the_target(used([0.75; 10], 10, 0.0), 10)]
#[case::one_copy_at_its_limit_beside_silent_ones(used([1.0], 10, 0.0), 10)]
#[case::no_copy_that_serves(used([], 0, 0.0), 10)]
#[case::visitors_who_find_no_copy(Load { serving: 0, ..used([0.0; 10], 0, 0.0) }, 10)]
fn what_nobody_read_never_stops_a_copy(#[case] load: Load, #[case] expected: usize) -> Result<(), Box<dyn Error>> {
    let later = (1..20).fold(web(10)?, |scaler, at| scaler.advance(&load, minute(at)));
    assert_eq!(later.desired().copies, expected);
    Ok(())
}

#[test]
fn a_reading_that_is_missing_now_and_then_keeps_no_copy() -> Result<(), Box<dyn Error>> {
    let calm = |at: i64| if at % 4 == 0 { Load { cpu: None, ..used([], 14, 10.0) } } else { used([0.05; 14], 14, 10.0) };
    let later = (1..20).fold(web(14)?, |scaler, at| scaler.advance(&calm(at), minute(at)));
    assert_eq!(later.desired().copies, 2);
    Ok(())
}

#[rstest]
#[case::of_an_entrance(Load { requests: Some(Requests { per_second: 5.0, is_complete: false }), ..used([0.05; 10], 10, 0.0) })]
#[case::of_most_copies(used([0.05; 3], 10, 10.0))]
fn readings_that_are_missing_once_begin_no_new_window(#[case] partial: Load) -> Result<(), Box<dyn Error>> {
    let calm = |scaler: Autoscaler, at: i64| scaler.advance(&used([0.05; 10], 10, 10.0), minute(at));
    let missed = (1..4).fold(web(10)?, calm).advance(&partial, minute(4));
    assert_eq!((missed.desired().copies, calm(missed, 5).desired().copies), (10, 2));
    Ok(())
}

#[test]
fn copies_that_are_lost_leave_the_need_as_it_was() -> Result<(), Box<dyn Error>> {
    let (busy, left) = (used([0.65; 16], 16, 790.0), Load { serving: 4, cpu: Some(vec![1.0; 4]), requests: None, .. });
    let (after, nobody) = (web(16)?.advance(&busy, minute(1)).advance(&left, minute(2)), used([], 0, 0.0));
    let later = (3..20).fold(after, |scaler, at| scaler.advance(&nobody, minute(at)));
    assert_eq!(later.desired().copies, 16);
    Ok(())
}

#[test]
fn memory_of_two_releases_side_by_side_is_no_load() -> Result<(), Box<dyn Error>> {
    let policy = Policy::new(3, MOST, nev![Target::<Duration>::Memory(Weight::try_from(0.7)?)], None)?;
    let both = Load { serving: 6, memory: Some(vec![0.4; 6]), .. };
    let later = (1..30).fold(Autoscaler::new(&policy, None, 3, minute(0)), |scaler, at| scaler.advance(&both, minute(at)));
    assert_eq!(later.desired().copies, 3);
    Ok(())
}

#[rstest]
#[case::alone(10, 10, 20)]
#[case::beside_those_of_a_release(10, 20, 20)]
#[case::on_their_way_out(0, 1, 0)]
fn copies_without_free_memory_ask_for_more(#[case] desired: usize, #[case] serving: usize, #[case] expected: usize) -> Result<(), Box<dyn Error>> {
    let policy = Policy::new(0, MOST, nev![AGE, Target::Memory(Weight::try_from(0.7)?)], None)?;
    let full = Load { memory: Some(vec![1.0; serving]), ..queued(serving, Backlog { .. }) };
    assert_eq!(Autoscaler::new(&policy, None, desired, minute(0)).advance(&full, minute(1)).desired().copies, expected);
    Ok(())
}

#[test]
fn copies_of_two_releases_side_by_side_are_no_load() -> Result<(), Box<dyn Error>> {
    let alone = web(10)?.advance(&used([0.65; 10], 10, 480.0), minute(1));
    let together = alone.clone().advance(&used([0.325; 20], 20, 480.0), minute(2));
    assert_eq!((alone.desired().copies, together.desired().copies), (10, 10));
    Ok(())
}

#[rstest]
#[case::nothing_waits(Backlog { .. }, 0)]
#[case::one_job_waits(Backlog { ready: 1, .. }, 1)]
#[case::a_delayed_job_comes_due(Backlog { next_ready: Some(Duration::from_secs(20)), .. }, 1)]
#[case::a_delayed_job_lies_ahead(Backlog { next_ready: Some(Duration::from_hours(1)), .. }, 0)]
#[case::a_backlog_of_known_pace(paced(600, 0, Duration::from_millis(500)), 10)]
#[case::jobs_that_wait_since_long(paced(300, 3_600, Duration::from_millis(500)), 5)]
#[case::more_jobs_arrive_meanwhile(Backlog { arrivals_per_second: 6.0, ..paced(600, 0, Duration::from_millis(500)) }, 13)]
#[case::less_than_one_job_expected(Backlog { arrivals_per_second: 0.001, .. }, 0)]
#[case::one_old_job_that_takes_long(paced(1, 3_600, Duration::from_secs(1_000)), 1)]
#[case::more_jobs_arrive_than_wait(Backlog { arrivals_per_second: 5.0, ..paced(2, 0, Duration::from_secs(1)) }, 6)]
fn a_sleeping_worker_wakes_for_the_jobs_that_wait(#[case] backlog: Backlog, #[case] expected: usize) -> Result<(), Box<dyn Error>> {
    assert_eq!(worker()?.advance(&queued(0, backlog), minute(1)).desired().copies, expected);
    Ok(())
}

#[rstest]
#[case::each_has_a_slot(10, Duration::from_mins(1), 1, 1)]
#[case::one_has_none(11, Duration::from_mins(1), 1, 2)]
#[case::their_time_is_unknown(1_000, Duration::ZERO, 3, 6)]
fn a_worker_with_many_slots_counts_for_as_many_jobs(#[case] ready: u64, #[case] attempt: Duration, #[case] serving: usize, #[case] expected: usize) -> Result<(), Box<dyn Error>> {
    let worker = Some(Worker { slots: NonZero::new(10).ok_or("a worker has slots")?, attempt });
    let policy = Policy::new(0, MOST, nev![AGE], None)?;
    let backlog = Backlog { ready, oldest_ready: Some(Duration::from_hours(1)), worker, .. };
    let scaler = Autoscaler::new(&policy, None, serving, minute(0)).advance(&queued(serving, backlog), minute(1));
    assert_eq!(scaler.desired().copies, expected);
    Ok(())
}

#[test]
fn a_growing_backlog_gets_another_worker_before_its_jobs_are_late() -> Result<(), Box<dyn Error>> {
    let behind = Backlog { leased: 4, arrivals_per_second: 1.0, ..paced(6, 7, Duration::from_secs(5)) };
    assert_eq!(worker()?.advance(&queued(4, behind), minute(1)).desired().copies, 6);
    Ok(())
}

#[test]
fn a_worker_sleeps_once_its_jobs_are_done_and_the_window_has_passed() -> Result<(), Box<dyn Error>> {
    let awake = worker()?.advance(&queued(0, Backlog { ready: 1, .. }), minute(1));
    let working = (2..30).fold(awake, |scaler, at| scaler.advance(&queued(1, Backlog { leased: 1, .. }), minute(at)));
    let idle = |scaler: Autoscaler, at: i64| scaler.advance(&queued(1, Backlog { .. }), minute(at));
    let waiting = (30..34).fold(working, idle);
    assert_eq!(waiting.desired().copies, 1);
    assert_eq!(idle(waiting, 34).desired().copies, 0);
    Ok(())
}

#[test]
fn a_worker_that_found_no_machine_is_no_longer_wanted_once_nothing_waits() -> Result<(), Box<dyn Error>> {
    let wanted = worker()?.advance(&queued(0, Backlog { ready: 1, .. }), minute(1));
    let drained = (2..7).fold(wanted.clone(), |scaler, at| scaler.advance(&queued(0, Backlog { .. }), minute(at)));
    assert_eq!((wanted.desired().copies, drained.desired().copies), (1, 0));
    Ok(())
}

#[test]
fn another_program_goes_on_from_the_recorded_count_and_waits_a_whole_window() -> Result<(), Box<dyn Error>> {
    let policy = Policy::new(2, MOST, nev![cpu()?], None)?;
    let recorded = Autoscaler::new(&policy, None, 12, minute(0)).desired();
    let taken = Autoscaler::new(&policy, Some(recorded), 2, minute(60));
    assert_eq!(taken.desired(), recorded);
    let calm = |scaler: Autoscaler, at: i64| scaler.advance(&used([0.1; 12], 12, 0.0), minute(at));
    let waiting = (61..65).fold(taken, calm);
    assert_eq!(waiting.desired().copies, 12);
    assert_eq!(calm(waiting, 65).desired().copies, 2);
    Ok(())
}

#[property_test]
fn a_count_stays_in_its_range_and_never_falls_below_a_need_of_the_window(#[strategy = vec(0..2_000_u16, 1..40)] requests: Vec<u16>) {
    let counts = requests.iter().zip(1..).scan(web(2).map_err(|failure| TestCaseError::fail(failure.to_string()))?, |scaler, (&rate, at)| {
        *scaler = scaler.clone().advance(&used([0.0; 2], 2, rate.into()), minute(at));
        Some(scaler.desired().copies)
    });
    for (at, copies) in counts.enumerate() {
        let window = requests.iter().take(at + 1).rev().take(5).max().copied().unwrap_or_default();
        prop_assert!((2..=20).contains(&copies) && copies * 55 >= usize::from(window).min(1_000), "{copies} copies for {window} requests per second");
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
