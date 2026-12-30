use core::{iter, time::Duration};

use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use uuid::Uuid;
use zirbana_maintenance::{Answer, Boot, Failure, Maintenance, Next, Stop, System, Updates, Work};
use zirbana_service_manager::{ExecutedCommand, Execution, UnitResult};
use zirbana_terminal::process::ExitStatus;

// --- [FIXTURES] ------------------------------------------------------------------------

const FIRST: Boot = Boot { host: Uuid::from_u128(1), id: Uuid::from_u128(2) };

const SECOND: Boot = Boot { host: FIRST.host, id: Uuid::from_u128(3) };

#[derive(Debug, PartialEq)]
enum Event {
    Wait,
    Restart(Vec<String>),
    Complete { restarted: bool },
    Stopped(Stop),
}

fn at(seconds: i64) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::from_secs(seconds) }

fn system(boot: Boot, pending: &[&str]) -> System { System { boot, kernel: "6.1".to_owned(), missed_kernel: None, pending: pending.iter().copied().map(str::to_owned).collect() } }

const fn settled(system: System) -> Answer { Answer::Settled { system, updates: None } }

fn finished(system: System, exits: [u32; 2]) -> Answer {
    let commands = iter::zip(["refresh", "upgrade"], exits).map(|(command, exit)| ExecutedCommand { command: vec![command.to_owned()], exit: Some(ExitStatus::Exited(exit)) });
    let result = if exits == [0, 0] { UnitResult::Success } else { UnitResult::ExitCode };
    Answer::Settled { system, updates: Some(Execution { is_running: false, result, commands: commands.collect() }) }
}

fn follow(maintenance: Maintenance, answers: impl IntoIterator<Item = (i64, Answer)>) -> (Maintenance, Vec<Event>) {
    answers.into_iter().fold((maintenance, Vec::new()), |(maintenance, events), (seconds, answer)| {
        let (next, event) = match maintenance.clone().next(answer, at(seconds)) {
            Next::Wait(next) => (next, Event::Wait),
            Next::Restart { maintenance, pending } => (maintenance, Event::Restart(pending.into_iter().collect())),
            Next::Complete { restarted } => (maintenance, Event::Complete { restarted }),
            Next::Stopped(stop) => (maintenance, Event::Stopped(stop)),
        };
        (next, events.into_iter().chain([event]).collect())
    })
}

fn updating() -> Maintenance { Maintenance::new(FIRST, Updates::default(), Duration::from_mins(30)) }

fn restarting() -> Maintenance { follow(updating(), [(0, Answer::Working), (5, finished(system(FIRST, &["glibc"]), [0, 0]))]).0 }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_host_restarts_for_what_its_updates_left_pending() {
    let (maintenance, events) = follow(updating(), [(1, Answer::Working), (90, finished(system(FIRST, &["glibc", "vmlinuz-6.2"]), [0, 0]))]);
    assert_eq!((events, maintenance.work()), (vec![Event::Wait, Event::Restart(vec!["glibc".to_owned(), "vmlinuz-6.2".to_owned()])], Work::Restart));
    let (_, events) = follow(maintenance, [(91, Answer::Working), (120, Answer::Unreachable), (150, settled(system(SECOND, &[])))]);
    assert_eq!(events, [Event::Wait, Event::Wait, Event::Complete { restarted: true }]);
    assert_eq!(follow(updating(), [(2, finished(system(FIRST, &[]), [0, 0]))]).1, [Event::Complete { restarted: false }], "nothing is left pending");
}

#[test]
fn silence_counts_from_the_last_answer_and_work_from_its_first_one() {
    let times = |maintenance: &Maintenance| (maintenance.since(), maintenance.silent_since());
    let (unconfirmed, _) = follow(updating(), [(1, Answer::Unreachable), (2, Answer::Unreachable)]);
    let (silent, _) = follow(unconfirmed.clone(), [(3, Answer::Working), (900, Answer::Unreachable), (905, Answer::Unreachable)]);
    let (heard, _) = follow(silent.clone(), [(910, Answer::Working)]);
    assert_eq!([&unconfirmed, &silent, &heard].map(times), [(None, Some(at(1))), (Some(at(3)), Some(at(900))), (Some(at(3)), None)]);
}

#[rstest]
#[case::by_a_restart_of_the_host(SECOND)]
#[case::by_somebody_who_took_the_unit_away(FIRST)]
fn a_run_without_a_result_was_interrupted(#[case] boot: Boot) {
    let (_, events) = follow(updating(), [(5, Answer::Working), (60, settled(system(boot, &["glibc"])))]);
    assert_eq!(events, [Event::Wait, Event::Stopped(Stop::Interrupted { since: at(5) })]);
}

#[test]
fn a_failure_names_its_command_and_restarts_nothing() {
    let (_, events) = follow(updating(), [(1, Answer::Working), (2, finished(system(FIRST, &["glibc"]), [0, 100]))]);
    let failure = Failure::Command { command: vec!["upgrade".to_owned()], exit: ExitStatus::Exited(100) };
    assert_eq!(events, [Event::Wait, Event::Stopped(Stop::Failed(failure))]);
}

#[test]
fn a_restart_nobody_acts_on_is_reported_after_a_minute() {
    let due = || settled(system(FIRST, &["glibc"]));
    let (_, events) = follow(restarting(), [(10, Answer::Working), (69, due()), (70, due())]);
    assert_eq!(events, [Event::Wait, Event::Wait, Event::Stopped(Stop::Ignored { requested: at(10) })]);
}

#[test]
fn a_kernel_the_boot_loader_passed_over_is_reported_and_causes_no_further_restart() {
    let missed = |boot| System { missed_kernel: Some("6.2".to_owned()), ..system(boot, &[]) };
    let stop = || Event::Stopped(Stop::Kernel { booted: "6.1".to_owned(), selected: "6.2".to_owned() });
    assert_eq!(follow(restarting(), [(10, Answer::Working), (30, settled(missed(SECOND)))]).1, [Event::Wait, stop()]);
    let again = Maintenance::new(SECOND, Updates::default(), Duration::from_mins(30));
    assert_eq!(follow(again.clone(), [(40, finished(missed(SECOND), [0, 0]))]).1, [stop()], "the next maintenance installs its updates and leaves the host up");

    let third = Boot { id: Uuid::from_u128(4), ..SECOND };
    let retried = |answer| follow(again.clone().with_kernel_retry(true), [(40, finished(missed(SECOND), [0, 0])), (41, Answer::Working), (70, settled(answer))]).1;
    let restart = || [Event::Restart(vec!["vmlinuz-6.2".to_owned()]), Event::Wait];
    assert_eq!(
        retried(System { kernel: "6.2".to_owned(), ..system(third, &[]) }),
        restart().into_iter().chain([Event::Complete { restarted: true }]).collect::<Vec<_>>(),
        "after a repair of the boot loader"
    );
    assert_eq!(retried(missed(third)), restart().into_iter().chain([stop()]).collect::<Vec<_>>(), "one restart per maintenance, also where the kernel is passed over again");
}

#[rstest]
#[case::updates(updating())]
#[case::restart(restarting())]
fn another_machine_at_the_same_address_ends_the_maintenance(#[case] maintenance: Maintenance) {
    let other = system(Boot { host: Uuid::from_u128(7), ..FIRST }, &["glibc"]);
    assert_eq!(follow(maintenance, [(10, finished(other, [0, 0]))]).1, [Event::Stopped(Stop::Replaced)]);
}
