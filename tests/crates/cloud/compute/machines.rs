use rstest::rstest;
use serde_json::json;
use zirbana_accounts::{Difference, Observation, Provider, Refusal, Resource, SyncStatus};
use zirbana_compute::addresses::{self, Address, Former};
use zirbana_compute::disks::{self, Attachment, Disk, Placement};
use zirbana_compute::hardware::Hardware;
use zirbana_compute::machines::{Capabilities, Change, Machine, NetworkInterface, Power, PowerState, Removal, Size};

// --- [VALUES] --------------------------------------------------------------------------

const PENDING: Condition = Condition { is_ready: false, failure: None };
const READY: Condition = Condition { is_ready: true, failure: None };
const FAILED: Condition = Condition { is_ready: false, failure: Some("the image does not boot") };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Condition {
    is_ready: bool,
    failure: Option<&'static str>,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn machine(power: PowerState, condition: Condition) -> Observation<Machine> {
    let observed = Machine { state: power.to_string(), power, size: Some("small".to_owned()), hardware: Hardware::default(), .. };
    Observation { failure: condition.failure.map(str::to_owned), ..Observation::new("web", "web", None, condition.is_ready, observed) }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::off_while_it_starts(PowerState::Starting, PENDING, Power::Off, SyncStatus::Progressing)]
#[case::on_while_it_stops(PowerState::Stopping, PENDING, Power::On, SyncStatus::Progressing)]
#[case::off_while_its_provider_works_on_it(PowerState::Running, PENDING, Power::Off, SyncStatus::Progressing)]
#[case::off_once_it_stopped_and_is_still_locked(PowerState::Stopped, PENDING, Power::Off, SyncStatus::Progressing)]
#[case::cut_waits_for_nobody(PowerState::Stopping, PENDING, Power::Cut, SyncStatus::OutOfSync)]
#[case::off_while_it_goes(PowerState::Deleting, PENDING, Power::Off, SyncStatus::Synced)]
#[case::on_while_it_goes(PowerState::Deleting, PENDING, Power::On, SyncStatus::Refused(Refusal::State("it is being deleted")))]
#[case::on_resumes_it(PowerState::Suspended, READY, Power::On, SyncStatus::OutOfSync)]
#[case::off_of_one_that_never_ran(PowerState::Unknown, FAILED, Power::Off, SyncStatus::Synced)]
fn a_machine_is_waited_for_while_something_else_changes_it(#[case] power: PowerState, #[case] condition: Condition, #[case] change: Power, #[case] want: SyncStatus) {
    assert_eq!(Machine::compare(&machine(power, condition), &Change::Power(change), Provider::Aws, Capabilities::default()).status(), want);
}

#[rstest]
#[case::stopped(PowerState::Stopped, READY, SyncStatus::OutOfSync)]
#[case::stopped_and_still_locked(PowerState::Stopped, PENDING, SyncStatus::Progressing)]
#[case::stopping(PowerState::Stopping, PENDING, SyncStatus::Progressing)]
#[case::running(PowerState::Running, READY, SyncStatus::Refused(Refusal::State("it changes size while stopped")))]
fn a_machine_changes_size_only_once_its_provider_released_it(#[case] power: PowerState, #[case] condition: Condition, #[case] want: SyncStatus) {
    assert_eq!(Machine::compare(&machine(power, condition), &Change::Resize(&Size::Named("large".to_owned())), Provider::Aws, Capabilities::default()).status(), want);
}

#[rstest]
#[case::stopped(PowerState::Stopped, READY, SyncStatus::OutOfSync)]
#[case::stopping(PowerState::Stopping, PENDING, SyncStatus::Progressing)]
#[case::one_that_never_ran(PowerState::Unknown, FAILED, SyncStatus::OutOfSync)]
#[case::one_nobody_can_read(PowerState::Unknown, PENDING, SyncStatus::Refused(Refusal::State("it must be stopped first")))]
#[case::running(PowerState::Running, READY, SyncStatus::Refused(Refusal::State("it must be stopped first")))]
fn a_machine_is_removed_once_it_stopped_or_if_it_never_ran(#[case] power: PowerState, #[case] condition: Condition, #[case] want: SyncStatus) {
    assert_eq!(Machine::removal(&machine(power, condition)), want);
}

#[rstest]
#[case::running(PowerState::Running, READY, SyncStatus::OutOfSync)]
#[case::starting(PowerState::Starting, PENDING, SyncStatus::OutOfSync)]
#[case::stopping(PowerState::Stopping, PENDING, SyncStatus::Progressing)]
#[case::one_nobody_can_read(PowerState::Unknown, PENDING, SyncStatus::Refused(Refusal::State("it must be stopped first")))]
fn a_machine_its_provider_cannot_stop_is_removed_as_it_runs(#[case] power: PowerState, #[case] condition: Condition, #[case] want: SyncStatus) {
    let removals = [Removal::Running, Removal::TermEnd].map(|removal| Machine::removal(&machine(power, condition).map(|observed| Machine { removal, ..observed })));
    assert_eq!(removals, [want; 2]);
}

#[test]
fn an_attachment_at_another_slot_of_the_same_machine_differs_by_its_slot() {
    let interfaces = [("nic0", true), ("nic1", false)].map(|(id, primary)| NetworkInterface { id: id.to_owned(), primary }).into();
    let web = machine(PowerState::Stopped, READY).map(|observed| Machine { interfaces, ..observed });
    let at = |interface: &str| vec![Attachment { machine: "web".to_owned(), interface: Some(interface.to_owned()), .. }];
    let slots = |interface: &str| json!([{ "machine": "web", "interface": interface }]);
    let disk = Observation::new("data", "data", None, true, Disk { bytes: None, kind: None, attached: at("2"), .. });
    let attached = Disk::compare(&disk, &disks::Change::Attach(Placement { machine: &web, interface: Some("1") }), Provider::Aws, disks::Capabilities::default());
    assert_eq!(attached.differences, [Difference::new("attached", slots("1"), slots("2"))]);
    let address = Observation::new("entry", "entry", None, true, Address { ip: None, assigned: at("nic1"), .. });
    let assigned = Address::compare(&address, &addresses::Change::Assign(Placement { machine: &web, interface: None }), Provider::Aws, addresses::Capabilities::default());
    assert_eq!(assigned.differences, [Difference::new("assigned", slots("nic0"), slots("nic1"))]);
}

#[test]
fn an_address_changes_its_place_in_the_calls_its_supplier_takes() {
    let interfaces = [("nic0", true), ("nic1", false)].map(|(id, primary)| NetworkInterface { id: id.to_owned(), primary });
    let [web, next] = ["web", "next"].map(|id| Observation::new(id, id, None, true, Machine { interfaces: interfaces.to_vec(), ..machine(PowerState::Running, READY).observed }));
    let [primary, named, second, target] = [(&web, None), (&web, Some("nic0")), (&web, Some("nic1")), (&next, None)].map(|(machine, interface)| Placement { machine, interface });
    let (former, gone) = (Former::Machine(primary), Former::Gone("web"));
    for (moves_directly, from, to, want) in [
        (true, former, target, vec![addresses::Change::Move { from: "web", to: target }]),
        (false, former, target, vec![addresses::Change::Unassign(primary), addresses::Change::Assign(target)]),
        (true, former, second, vec![addresses::Change::Move { from: "web", to: second }]),
        (false, former, named, vec![addresses::Change::Assign(named)]),
        (true, gone, target, vec![addresses::Change::Move { from: "web", to: target }]),
        (false, gone, target, vec![addresses::Change::Assign(target)]),
    ] {
        let changes = addresses::Change::between(Provider::Aws, addresses::Capabilities { moves_directly }, Some(from), Some(to));
        assert_eq!(changes.collect::<Vec<_>>(), want, "from {from:?}, moving directly: {moves_directly}");
    }
}
