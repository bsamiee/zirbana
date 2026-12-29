use core::num::NonZero;

use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;
use zirbana_machine::maintenance::{Boot, Command, Failure, Maintenance, Observation, Outstanding, PackageCommand, Stop, System, Update, Work};

// --- [FIXTURES] ------------------------------------------------------------------------

const HOST: Uuid = Uuid::from_u128(1);
const FIRST_BOOT: Uuid = Uuid::from_u128(2);
const SECOND_BOOT: Uuid = Uuid::from_u128(3);

fn system(boot: Uuid, kernel_packages: &str) -> System {
    let (kernel, boot) = ("6.1".to_owned(), Boot { host: HOST, id: boot });
    System { boot, kernel: kernel.clone(), kernel_packages: kernel_packages.to_owned(), default_kernel: Some(kernel), reboot_required: false, is_stopping: false }
}

fn commands(maintenance: Maintenance, observations: impl IntoIterator<Item = (i64, System, Update)>) -> Vec<Command> {
    let steps = observations.into_iter().scan(Some(maintenance), |state, (seconds, system, update)| {
        let (next, command) = state.take()?.step(Observation { system, update }, Timestamp::UNIX_EPOCH + SignedDuration::from_secs(seconds));
        *state = Some(next);
        Some(command)
    });
    steps.collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_kernel_from_an_attempt_that_failed_halfway_still_brings_the_reboot_and_an_ignored_request_is_reported_and_sent_again() {
    let (before, after) = ("linux-image-6.1\t1", "linux-image-6.1\t2");
    let maintenance = Maintenance::new(&system(FIRST_BOOT, before), Uuid::from_u128(4));
    let failure = Failure::Package { command: PackageCommand::Docker, code: NonZero::<u8>::MIN };
    let failed = Stop::Failed { unit: maintenance.attempt.unit(), failure: failure.clone() };
    let observations = [
        (0, system(FIRST_BOOT, before), Update::Absent),
        (1, system(FIRST_BOOT, after), Update::Running),
        (2, system(FIRST_BOOT, after), Update::Failed(failure.clone())),
        (3, system(FIRST_BOOT, after), Update::Failed(failure)),
        (4, system(FIRST_BOOT, after), Update::Finished),
        (5, system(FIRST_BOOT, after), Update::Finished),
        (64, system(FIRST_BOOT, after), Update::Finished),
        (65, System { is_stopping: true, ..system(FIRST_BOOT, after) }, Update::Finished),
        (120, system(FIRST_BOOT, after), Update::Finished),
        (121, system(FIRST_BOOT, after), Update::Finished),
        (122, system(SECOND_BOOT, after), Update::Finished),
    ];
    let want = [
        Command::Start(Work::Updates),
        Command::Wait,
        Command::Restore(Some(failed)),
        Command::Start(Work::Updates),
        Command::Restore(None),
        Command::Start(Work::Reboot),
        Command::Wait,
        Command::Wait,
        Command::Restore(Some(Stop::Ignored { requested: Timestamp::UNIX_EPOCH + SignedDuration::from_secs(5) })),
        Command::Start(Work::Reboot),
        Command::Finish { rebooted: true },
    ];
    assert_eq!(commands(maintenance, observations), want);
}

#[test]
fn a_reboot_during_an_undecided_command_restores_the_host_again_and_waits_for_the_same_decision() {
    let maintenance = Maintenance::new(&system(FIRST_BOOT, ""), Uuid::from_u128(4));
    let outstanding = Outstanding { attempt: maintenance.attempt, invocation: Uuid::from_u128(5), command: PackageCommand::Security };
    let uncertain = || Update::Uncertain(outstanding);
    let observations = [
        (0, system(FIRST_BOOT, ""), Update::Absent),
        (1, system(FIRST_BOOT, ""), uncertain()),
        (2, system(FIRST_BOOT, ""), uncertain()),
        (3, system(SECOND_BOOT, ""), uncertain()),
        (4, system(SECOND_BOOT, ""), uncertain()),
        (5, system(SECOND_BOOT, ""), Update::Interrupted),
        (6, system(SECOND_BOOT, ""), Update::Finished),
    ];
    let (restore, stop) = (Command::Restore(Some(Stop::Uncertain(outstanding))), Command::Stop(Stop::Uncertain(outstanding)));
    let start = Command::Start(Work::Updates);
    assert_eq!(commands(maintenance, observations), [start.clone(), restore.clone(), stop.clone(), restore, stop, start, Command::Finish { rebooted: true }]);
}

#[test]
fn a_host_that_returns_with_another_identity_or_kernel_does_not_finish() {
    let maintenance = Maintenance::new(&system(FIRST_BOOT, ""), Uuid::from_u128(4));
    let replaced = System { boot: Boot { host: Uuid::from_u128(9), id: FIRST_BOOT }, ..system(FIRST_BOOT, "") };
    let due = System { reboot_required: true, ..system(FIRST_BOOT, "") };
    let former = System { default_kernel: Some("6.2".to_owned()), reboot_required: true, ..system(SECOND_BOOT, "") };
    let observations = [(0, replaced, Update::Finished), (1, due.clone(), Update::Finished), (2, due, Update::Finished), (3, former.clone(), Update::Finished), (4, former, Update::Finished)];
    let kernel = Command::Restore(Some(Stop::Kernel { booted: "6.1".to_owned(), selected: "6.2".to_owned() }));
    assert_eq!(commands(maintenance, observations), [Command::Stop(Stop::Replaced), Command::Restore(None), Command::Start(Work::Reboot), kernel.clone(), kernel]);
}

#[test]
fn a_host_that_missed_its_kernel_reboots_once_more_for_a_person_and_never_by_itself() {
    let look = |maintenance: Maintenance, current: &System| maintenance.step(Observation { system: current.clone(), update: Update::Finished }, Timestamp::UNIX_EPOCH);
    let due = System { reboot_required: true, ..system(FIRST_BOOT, "") };
    let missed = System { default_kernel: Some("6.2".to_owned()), reboot_required: true, ..system(SECOND_BOOT, "") };
    let repaired = System { kernel: "6.2".to_owned(), default_kernel: missed.default_kernel.clone(), ..system(Uuid::from_u128(5), "") };
    let (waiting, _) = look(Maintenance::new(&due, Uuid::from_u128(4)), &due);
    let (rebooting, _) = look(waiting, &due);
    let (stopped, first) = look(rebooting, &missed);
    let (stopped, again) = look(stopped, &missed);
    let (retried, asked) = look(stopped.retry(&missed), &missed);
    let (_, finished) = look(retried, &repaired);
    let kernel = Command::Restore(Some(Stop::Kernel { booted: "6.1".to_owned(), selected: "6.2".to_owned() }));
    assert_eq!([first, again, asked, finished], [kernel.clone(), kernel, Command::Start(Work::Reboot), Command::Finish { rebooted: true }]);
}
