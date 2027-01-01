use core::time::Duration;

use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use uuid::Uuid;
use zirbana_maintenance::Answer::{self, Unreachable, Working};
use zirbana_maintenance::{Boot, Maintenance, Next, Stop, System, Updates};
use zirbana_service_manager::{Execution, UnitResult};

// --- [VALUES] --------------------------------------------------------------------------

const FIRST: Boot = Boot { host: Uuid::from_u128(1), id: Uuid::from_u128(2) };
const SECOND: Boot = Boot { host: FIRST.host, id: Uuid::from_u128(3) };
const THIRD: Boot = Boot { host: FIRST.host, id: Uuid::from_u128(4) };
const ELSEWHERE: Boot = Boot { host: Uuid::from_u128(7), id: FIRST.id };

// --- [OPERATIONS] ----------------------------------------------------------------------

fn follow(maintenance: Maintenance, answers: impl IntoIterator<Item = (i64, Answer)>) -> Result<Maintenance, (i64, Result<bool, Stop>)> {
    answers.into_iter().try_fold(maintenance, |maintenance, (seconds, answer)| match maintenance.next(answer, at(seconds)) {
        Next::Wait(next) | Next::Restart { maintenance: next, .. } => Ok(next),
        Next::Complete { restarted } => Err((seconds, Ok(restarted))),
        Next::Stopped(stop) => Err((seconds, Err(stop))),
    })
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn at(seconds: i64) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::from_secs(seconds) }
fn system(boot: Boot, pending: &[&str]) -> System { System { boot, kernel: "6.1".to_owned(), missed_kernel: None, pending: pending.iter().copied().map(str::to_owned).collect() } }
fn passed_over(boot: Boot) -> System { System { missed_kernel: Some("6.2".to_owned()), ..system(boot, &[]) } }
fn kernel() -> Stop { Stop::Kernel { booted: "6.1".to_owned(), selected: "6.2".to_owned() } }
const fn settled(system: System) -> Answer { Answer::Settled { system, updates: None } }
const fn finished(system: System) -> Answer { Answer::Settled { system, updates: Some(Execution { is_running: false, result: UnitResult::Success, commands: Vec::new() }) } }
fn updating(boot: Boot) -> Maintenance { Maintenance::new(boot, Updates::default(), Duration::from_mins(30)) }
fn retrying(boot: Boot) -> Maintenance { Maintenance::new(boot, Updates { retries_kernel: true, ..Updates::default() }, Duration::from_mins(30)) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::the_host_restarted_and_ran_updates_of_somebody_else(updating(FIRST), vec![(5, Working), (60, finished(system(SECOND, &["glibc"])))], (60, Err(Stop::Interrupted { since: at(5) })))]
#[case::nobody_acts_on_the_restart(
    updating(FIRST), vec![(5, finished(system(FIRST, &["glibc"]))), (10, Working), (69, settled(system(FIRST, &["glibc"]))), (70, settled(system(FIRST, &["glibc"])))],
    (70, Err(Stop::Ignored { requested: at(10) }))
)]
#[case::the_boot_loader_passed_a_kernel_over(updating(FIRST), vec![(5, finished(system(FIRST, &["glibc"]))), (10, Working), (30, settled(passed_over(SECOND)))], (30, Err(kernel())))]
#[case::the_kernel_is_still_passed_over(updating(SECOND), vec![(40, finished(passed_over(SECOND)))], (40, Err(kernel())))]
#[case::the_boot_loader_was_repaired(
    retrying(SECOND), vec![(40, finished(passed_over(SECOND))), (41, Working), (70, settled(System { kernel: "6.2".to_owned(), ..system(THIRD, &[]) }))], (70, Ok(true))
)]
#[case::one_more_restart_did_not_help(retrying(SECOND), vec![(40, finished(passed_over(SECOND))), (41, Working), (70, settled(passed_over(THIRD)))], (70, Err(kernel())))]
#[case::another_machine_has_the_address(updating(FIRST), vec![(10, finished(system(ELSEWHERE, &["glibc"])))], (10, Err(Stop::Replaced)))]
#[case::another_machine_came_back(updating(FIRST), vec![(5, finished(system(FIRST, &["glibc"]))), (10, settled(system(ELSEWHERE, &["glibc"])))], (10, Err(Stop::Replaced)))]
fn a_maintenance_ends_when(#[case] maintenance: Maintenance, #[case] answers: Vec<(i64, Answer)>, #[case] end: (i64, Result<bool, Stop>)) {
    assert_eq!(follow(maintenance, answers), Err(end));
}

#[test]
fn silence_counts_from_the_last_answer_and_work_from_its_first_one() {
    let answers = [(1, Unreachable), (2, Unreachable), (3, Working), (900, Unreachable), (905, Unreachable), (910, Working)];
    let times = |heard: usize| follow(updating(FIRST), answers.iter().take(heard).cloned()).map(|maintenance| (maintenance.since, maintenance.silent_since));
    assert_eq!([2, 5, 6].map(times), [(None, Some(at(1))), (Some(at(3)), Some(at(900))), (Some(at(3)), None)].map(Ok));
}
