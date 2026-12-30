use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_accounts::{Difference, Identity, Location, Observation, Provider, Refusal, Resource, SyncStatus};
use zirbana_compute::addresses::{self, Address, Former};
use zirbana_compute::attachments::{Attachment, Move, Placement, Slot};
use zirbana_compute::disks::{self, Detachment, Disk, Exclusivity};
use zirbana_compute::fencing::{Evidence, Halted};
use zirbana_compute::hardware::Hardware;
use zirbana_compute::machines::{Change, DiskDisposition, DiskRetention, Lifecycle, LocalStorage, Machine, MachineDisk, NetworkInterface, Power, PowerState, Recovery, Size};

// --- [VALUES] --------------------------------------------------------------------------

const PENDING: Condition = Condition { is_ready: false, failure: None };
const READY: Condition = Condition { is_ready: true, failure: None };
const FAILED: Condition = Condition { is_ready: false, failure: Some("the image does not boot") };
const REFUSED: SyncStatus = SyncStatus::Refused(Refusal::State(""));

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

const fn without_reason(status: SyncStatus) -> SyncStatus {
    match status {
        SyncStatus::Refused(Refusal::State(_)) => REFUSED,
        SyncStatus::Refused(_) | SyncStatus::Synced | SyncStatus::Progressing | SyncStatus::OutOfSync => status,
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::off_while_it_starts(PowerState::Starting, PENDING, Power::Off, SyncStatus::Progressing)]
#[case::on_while_it_stops(PowerState::Stopping, PENDING, Power::On, SyncStatus::Progressing)]
#[case::off_while_its_provider_works_on_it(PowerState::Running, PENDING, Power::Off, SyncStatus::Progressing)]
#[case::off_once_it_stopped_and_is_still_locked(PowerState::Stopped, PENDING, Power::Off, SyncStatus::Progressing)]
#[case::cut_waits_for_nobody(PowerState::Stopping, PENDING, Power::Cut, SyncStatus::OutOfSync)]
#[case::cut_leaves_a_machine_that_may_start_again_to_its_provider(PowerState::Stopped, PENDING, Power::Cut, SyncStatus::Progressing)]
#[case::cut_ends_what_the_guest_left_on_its_host(PowerState::ShutDown, READY, Power::Cut, SyncStatus::OutOfSync)]
#[case::cut_of_one_that_is_suspended(PowerState::Suspended, READY, Power::Cut, SyncStatus::Synced)]
#[case::cut_once_it_goes(PowerState::Deleting, PENDING, Power::Cut, SyncStatus::Progressing)]
#[case::cut_of_one_nobody_can_read(PowerState::Unknown, FAILED, Power::Cut, SyncStatus::OutOfSync)]
#[case::off_while_it_goes(PowerState::Deleting, PENDING, Power::Off, SyncStatus::Synced)]
#[case::on_while_it_goes(PowerState::Deleting, PENDING, Power::On, REFUSED)]
#[case::on_resumes_it(PowerState::Suspended, READY, Power::On, SyncStatus::OutOfSync)]
#[case::on_continues_what_its_host_paused(PowerState::Paused, READY, Power::On, SyncStatus::OutOfSync)]
#[case::cut_ends_what_its_host_paused(PowerState::Paused, READY, Power::Cut, SyncStatus::OutOfSync)]
#[case::off_of_one_nobody_can_read(PowerState::Unknown, FAILED, Power::Off, REFUSED)]
fn a_machine_is_waited_for_while_something_else_changes_it(#[case] power: PowerState, #[case] condition: Condition, #[case] change: Power, #[case] want: SyncStatus) {
    assert_eq!(without_reason(Machine::compare(&machine(power, condition), &Change::Power(change), Provider::Aws, ()).status()), want);
}

#[rstest]
#[case::running(PowerState::Running, SyncStatus::Refused(Refusal::Unsupported("only its deletion ends it")))]
#[case::stopped(PowerState::Stopped, SyncStatus::Synced)]
fn a_machine_that_goes_with_its_power_is_stopped_by_no_change(#[case] power: PowerState, #[case] want: SyncStatus, #[values(Power::Off, Power::Cut)] change: Power) {
    let web = machine(power, READY).map(|observed| Machine { lifecycle: Lifecycle::Ephemeral, ..observed });
    assert_eq!(Machine::compare(&web, &Change::Power(change), Provider::Aws, ()).status(), want);
}

#[rstest]
#[case::stopped(PowerState::Stopped, READY, SyncStatus::OutOfSync)]
#[case::stopped_and_still_locked(PowerState::Stopped, PENDING, SyncStatus::Progressing)]
#[case::stopping(PowerState::Stopping, PENDING, SyncStatus::Progressing)]
#[case::running(PowerState::Running, READY, REFUSED)]
fn a_machine_changes_size_only_once_its_provider_released_it(#[case] power: PowerState, #[case] condition: Condition, #[case] want: SyncStatus) {
    assert_eq!(without_reason(Machine::compare(&machine(power, condition), &Change::Resize(&Size::Named("large".to_owned())), Provider::Aws, ()).status()), want);
}

#[rstest]
#[case::stopped(PowerState::Stopped, READY, SyncStatus::OutOfSync)]
#[case::stopping(PowerState::Stopping, PENDING, SyncStatus::Progressing)]
#[case::one_that_never_ran(PowerState::Unknown, FAILED, SyncStatus::OutOfSync)]
#[case::one_nobody_can_read(PowerState::Unknown, PENDING, REFUSED)]
#[case::running(PowerState::Running, READY, REFUSED)]
fn a_machine_is_removed_once_it_stopped_or_if_it_never_ran(#[case] power: PowerState, #[case] condition: Condition, #[case] want: SyncStatus) {
    assert_eq!(without_reason(Machine::removal(&machine(power, condition))), want);
}

#[rstest]
fn a_machine_its_provider_cannot_stop_is_removed_as_it_runs(
    #[values(PowerState::Starting, PowerState::Running, PowerState::Suspended)] power: PowerState,
    #[values(Lifecycle::Ephemeral, Lifecycle::Prepaid)] lifecycle: Lifecycle,
) {
    assert_eq!(Machine::removal(&machine(power, READY).map(|observed| Machine { lifecycle, ..observed })), SyncStatus::OutOfSync);
}

#[rstest]
#[case::that_go_with_it_already(PowerState::Running, READY, DiskRetention::Delete, SyncStatus::Synced)]
#[case::to_keep(PowerState::Running, READY, DiskRetention::Retain, SyncStatus::OutOfSync)]
#[case::to_keep_while_its_provider_works_on_it(PowerState::Stopping, PENDING, DiskRetention::Retain, SyncStatus::Progressing)]
#[case::to_keep_once_it_goes(PowerState::Deleting, PENDING, DiskRetention::Retain, SyncStatus::Synced)]
fn a_machine_is_told_which_disks_to_keep_before_it_goes(#[case] power: PowerState, #[case] condition: Condition, #[case] data: DiskRetention, #[case] want: SyncStatus) {
    let disks = [true, false].map(|boot| MachineDisk { retention: DiskRetention::Delete, boot, .. }).into();
    let web = machine(power, condition).map(|observed| Machine { disks, ..observed });
    assert_eq!(Machine::compare(&web, &Change::Retain(DiskDisposition { boot: DiskRetention::Delete, data }), Provider::Aws, ()).status(), want);
}

#[rstest]
#[case::stopped(PowerState::Stopped, READY, Some(Evidence::Off))]
#[case::stopped_while_its_provider_works_on_it(PowerState::Stopped, PENDING, None)]
#[case::suspended(PowerState::Suspended, READY, Some(Evidence::Suspended))]
#[case::paused_by_its_host(PowerState::Paused, READY, None)]
#[case::deleted(PowerState::Deleted, FAILED, Some(Evidence::Deleted))]
#[case::going(PowerState::Deleting, PENDING, None)]
#[case::stopping(PowerState::Stopping, PENDING, None)]
#[case::shut_down_by_its_guest(PowerState::ShutDown, READY, None)]
#[case::failed_without_a_power_state(PowerState::Unknown, FAILED, None)]
#[case::running(PowerState::Running, READY, None)]
fn a_machine_is_proven_halted_by_what_its_provider_released(#[case] power: PowerState, #[case] condition: Condition, #[case] want: Option<Evidence>) {
    assert_eq!(Halted::of(&machine(power, condition), Timestamp::UNIX_EPOCH).map(|halted| halted.evidence()), want);
}

#[rstest]
#[case::off(PowerState::Stopped, READY, None)]
#[case::suspended(PowerState::Suspended, READY, None)]
#[case::deleted(PowerState::Deleted, FAILED, Some(Evidence::Deleted))]
fn a_machine_that_can_run_again_without_its_owner_is_halted_by_its_deletion_alone(#[case] power: PowerState, #[case] condition: Condition, #[case] want: Option<Evidence>) {
    let web = machine(power, condition).map(|observed| Machine { recovery: Some(Recovery::Group("web".to_owned())), ..observed });
    assert_eq!(Halted::of(&web, Timestamp::UNIX_EPOCH).map(|halted| halted.evidence()), want);
}

#[rstest]
#[case::with_data_on_local_disks(Lifecycle::Persistent { local: LocalStorage::Data }, true)]
#[case::with_a_temporary_disk(Lifecycle::Persistent { local: LocalStorage::Temporary }, false)]
#[case::that_only_its_deletion_ends(Lifecycle::Ephemeral, true)]
#[case::sold_by_the_term(Lifecycle::Prepaid, false)]
fn a_stop_loses_data_only_where_a_disk_goes_with_the_power(#[case] lifecycle: Lifecycle, #[case] want: bool) {
    assert_eq!(lifecycle.loses_data_when_stopped(), want);
}

#[rstest]
#[case::attached_to_nobody(&[], READY, true)]
#[case::attached_to_the_successor_alone(&["next"], READY, true)]
#[case::attached_to_the_former_machine(&["web"], READY, false)]
#[case::attached_to_both(&["web", "next"], READY, false)]
#[case::on_its_way_from_one_to_the_other(&["next"], PENDING, false)]
fn a_disk_has_no_other_writer_once_its_provider_reports_the_successor_alone(#[case] machines: &[&str], #[case] condition: Condition, #[case] want: bool) {
    let attached = machines.iter().map(|machine| Attachment { machine: (*machine).to_owned(), .. }).collect();
    let disk = Observation::new("data", "data", None, condition.is_ready, Disk { bytes: None, kind: None, attached, .. });
    assert_eq!(Exclusivity::of(Provider::Aws, &disk, Some(Slot { machine: "next", .. }), Timestamp::UNIX_EPOCH).is_some(), want);
}

#[rstest]
#[case::stuck_in_its_detachment(&["web"], PENDING, SyncStatus::OutOfSync)]
#[case::shared_with_the_successor(&["web", "next"], READY, SyncStatus::OutOfSync)]
#[case::of_another_machine(&["next"], READY, SyncStatus::Synced)]
#[case::free(&[], READY, SyncStatus::Synced)]
fn a_halted_machine_gives_up_a_disk_that_does_not_leave_it(#[case] machines: &[&str], #[case] condition: Condition, #[case] want: SyncStatus) -> Result<(), &'static str> {
    let halted = Halted::of(&machine(PowerState::Stopped, READY), Timestamp::UNIX_EPOCH).ok_or("a stopped machine is halted")?;
    let attached = machines.iter().map(|machine| Attachment { machine: (*machine).to_owned(), .. }).collect();
    let disk = Observation::new("data", "data", None, condition.is_ready, Disk { bytes: None, kind: None, attached, .. });
    assert_eq!(Disk::compare(&disk, &disks::Change::ForceDetach(&halted), Provider::Aws, disks::Capabilities::default()).status(), want);
    Ok(())
}

#[rstest]
#[case::off(&["web"], READY, PowerState::Stopped, "next", |next: &Detachment| matches!(next, Detachment::Ready(_)))]
#[case::off_and_stuck_there(&["web"], PENDING, PowerState::Stopped, "next", |next: &Detachment| matches!(next, Detachment::Ready(_)))]
#[case::suspended_with_the_disk_in_its_memory(&["web"], READY, PowerState::Suspended, "next", |next: &Detachment| matches!(next, Detachment::Blocked))]
#[case::running(&["web"], READY, PowerState::Running, "next", |next: &Detachment| matches!(next, Detachment::Blocked))]
#[case::already_free(&[], READY, PowerState::Running, "next", |next: &Detachment| matches!(next, Detachment::Complete(_)))]
#[case::already_at_the_successor(&["next"], READY, PowerState::Running, "next", |next: &Detachment| matches!(next, Detachment::Complete(_)))]
#[case::on_its_way_there(&["next"], PENDING, PowerState::Running, "next", |next: &Detachment| matches!(next, Detachment::Underway))]
#[case::attached_by_somebody_else(&["other"], READY, PowerState::Stopped, "next", |next: &Detachment| matches!(next, Detachment::Elsewhere))]
#[case::shared_with_somebody_else(&["web", "other"], READY, PowerState::Stopped, "next", |next: &Detachment| matches!(next, Detachment::Elsewhere))]
#[case::to_stay_where_it_is(&["web"], READY, PowerState::Running, "web", |next: &Detachment| matches!(next, Detachment::Complete(_)))]
#[case::to_stay_where_it_still_arrives(&["web"], PENDING, PowerState::Running, "web", |next: &Detachment| matches!(next, Detachment::Underway))]
fn a_disk_is_taken_from_a_server_only_while_that_server_executes_nothing(
    #[case] machines: &[&str],
    #[case] condition: Condition,
    #[case] power: PowerState,
    #[case] successor: &str,
    #[case] is_expected: fn(&Detachment) -> bool,
) {
    let web = machine(power, READY);
    let attached = machines.iter().map(|machine| Attachment { machine: (*machine).to_owned(), .. }).collect();
    let disk = Observation::new("data", "data", None, condition.is_ready, Disk { bytes: None, kind: None, attached, .. });
    let change = Move { source: Some(Slot { machine: "web", .. }), target: Some(Slot { machine: successor, .. }) };
    let next = Detachment::of(Provider::Aws, &disk, change, Halted::of(&web, Timestamp::UNIX_EPOCH), Timestamp::UNIX_EPOCH);
    assert!(is_expected(&next), "{next:?}");
}

#[rstest]
#[case::regional_disk_of_a_supplier_that_moves_it(None, true, "web", SyncStatus::OutOfSync)]
#[case::zonal_disk_of_that_supplier(Some("a"), true, "web", SyncStatus::Refused(Refusal::Unsupported("")))]
#[case::regional_disk_of_any_other_supplier(None, false, "web", SyncStatus::Refused(Refusal::Unsupported("")))]
#[case::disk_the_machine_has_already(Some("a"), false, "next", SyncStatus::Synced)]
fn a_disk_is_forced_from_its_machine_only_where_its_supplier_does_that(#[case] zone: Option<&str>, #[case] takes_over_regional_disks: bool, #[case] holder: &str, #[case] want: SyncStatus) {
    let next = Observation { identity: Identity { id: "next".to_owned(), immutable: "next".to_owned() }, ..machine(PowerState::Running, READY) };
    let attached = vec![Attachment { machine: holder.to_owned(), .. }];
    let disk = Observation::new("data", "data", None, true, Disk { bytes: None, kind: None, attached, .. });
    let disk = Observation { location: Location { region: None, zone: zone.map(str::to_owned) }, ..disk };
    let change = disks::Change::ForceAttach(Placement { machine: &next, interface: None });
    let status = Disk::compare(&disk, &change, Provider::Google, disks::Capabilities { takes_over_regional_disks, .. }).status();
    assert_eq!(if let SyncStatus::Refused(Refusal::Unsupported(_)) = status { SyncStatus::Refused(Refusal::Unsupported("")) } else { status }, want);
}

#[test]
fn an_address_leaves_the_machine_of_its_zone_for_a_namesake_in_another() {
    let zoned = |zone: &str| Location { region: Some("us-central1".to_owned()), zone: Some(format!("us-central1-{zone}")) };
    let interfaces = || vec![NetworkInterface { id: "nic0".to_owned(), primary: true }];
    let [former, next] = ["a", "b"].map(|zone| Observation { location: zoned(zone), ..machine(PowerState::Running, READY).map(|observed| Machine { interfaces: interfaces(), ..observed }) });
    let [former, next] = [&former, &next].map(|machine| Placement { machine, interface: None });
    let assigned = vec![Attachment { machine: "web".to_owned(), location: Some(zoned("a")), interface: Some("nic0".to_owned()), .. }];
    let address = Observation::new("entry", "entry", None, true, Address { ip: None, assigned, .. });
    let status = |change| Address::compare(&address, &change, Provider::Google, addresses::Capabilities::default()).status();
    let changes = addresses::Change::between(Provider::Google, addresses::Capabilities::default(), Some(Former::Machine(former)), Some(next));
    assert_eq!(changes.collect::<Vec<_>>(), [addresses::Change::Unassign(former), addresses::Change::Assign(next)]);
    assert_eq!([former, next].map(|place| (status(addresses::Change::Assign(place)) == SyncStatus::Synced, status(addresses::Change::Unassign(place)))), [
        (true, SyncStatus::OutOfSync),
        (false, SyncStatus::Synced)
    ]);
}

#[rstest]
#[case::attached_disk(|machine: &Observation<Machine>, _| serde_json::to_value(disks::Change::Attach(Placement { machine, interface: Some("1") })))]
#[case::disk_of_a_machine_that_halted(|machine: &Observation<Machine>, read_at| serde_json::to_value(Halted::of(machine, read_at).as_ref().map(disks::Change::ForceDetach)))]
#[case::assigned_address(|machine: &Observation<Machine>, _| serde_json::to_value(addresses::Change::Assign(Placement { machine, interface: None })))]
fn a_change_names_its_machine_and_nothing_that_moves_there(#[case] written: fn(&Observation<Machine>, Timestamp) -> serde_json::Result<Value>) -> serde_json::Result<()> {
    let [stopped, suspended] = [PowerState::Stopped, PowerState::Suspended].map(|power| machine(power, READY));
    let another = Observation::new("next", "next", None, true, stopped.observed.clone());
    let (now, later, other) = (written(&stopped, Timestamp::UNIX_EPOCH)?, written(&suspended, Timestamp::MAX)?, written(&another, Timestamp::UNIX_EPOCH)?);
    assert_eq!(now, later);
    assert_ne!(now, other);
    Ok(())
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
