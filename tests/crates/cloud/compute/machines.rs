use core::num::NonZero;

use jiff::Timestamp;
use rstest::rstest;
use zirbana_accounts::Condition::{self, Failed, Pending, Ready};
use zirbana_accounts::SyncStatus::{self, OutOfSync, Progressing, Synced};
use zirbana_accounts::{Identity, Location, Observation, Provider, ProviderError, Refusal, Resource};
use zirbana_compute::addresses::Address;
use zirbana_compute::attachments::Position::{self, Elsewhere, Free, Source, Target};
use zirbana_compute::attachments::{self, Attachment, Placement};
use zirbana_compute::disks::{self, Disk, Snapshot};
use zirbana_compute::fencing::{Evidence, Halted};
use zirbana_compute::hardware::Hardware;
use zirbana_compute::machines::PowerState::{self, Deleted, Deleting, Paused, Running, ShutDown, Starting, Stopped, Stopping, Suspended, Unknown};
use zirbana_compute::machines::{Change, DiskDisposition, DiskRetention, Lifecycle, Machine, MachineDisk, NetworkInterface, Power, Recovery, Size};

// --- [VALUES] --------------------------------------------------------------------------

const LATER: SyncStatus = SyncStatus::Refused(Refusal::State(""));
const NEVER: SyncStatus = SyncStatus::Refused(Refusal::Unsupported(""));

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) const fn without_reason(refusal: Refusal) -> Refusal {
    match refusal {
        Refusal::State(_) => Refusal::State(""),
        Refusal::Unsupported(_) => Refusal::Unsupported(""),
        Refusal::Invalid(_) => Refusal::Invalid(""),
        Refusal::Absent | Refusal::Replaced | Refusal::Foreign | Refusal::Unproven => refusal,
    }
}

const fn answer(status: SyncStatus) -> SyncStatus {
    match status {
        SyncStatus::Refused(refusal) => SyncStatus::Refused(without_reason(refusal)),
        Synced | Progressing | OutOfSync => status,
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn powered(power: PowerState) -> Machine {
    let disks = [true, false].map(|boot| MachineDisk { retention: DiskRetention::Delete, boot, .. }).into();
    Machine { state: power.to_string(), power, size: Some("small".to_owned()), hardware: Hardware::default(), disks, .. }
}

fn web(condition: Condition, machine: Machine) -> Observation<Machine> { Observation::new("web", "web", None, condition, machine) }
fn on(machine: &str) -> Attachment { Attachment { machine: machine.to_owned(), .. } }
fn disk(condition: Condition, attached: Vec<Attachment>) -> Observation<Disk> { Observation::new("data", "data", None, condition, Disk { bytes: None, kind: None, attached, .. }) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::running(powered(Running), Ready, [Synced, OutOfSync, OutOfSync, LATER, OutOfSync, LATER], None)]
#[case::starting(powered(Starting), Pending, [Progressing, Progressing, OutOfSync, Progressing, Progressing, LATER], None)]
#[case::stopping(powered(Stopping), Pending, [Progressing, Progressing, OutOfSync, Progressing, Progressing, Progressing], None)]
#[case::off(powered(Stopped), Ready, [OutOfSync, Synced, Synced, OutOfSync, OutOfSync, OutOfSync], Some(Evidence::Off))]
#[case::off_and_still_locked(powered(Stopped), Pending, [Progressing; 6], None)]
#[case::shut_down_by_its_guest(powered(ShutDown), Ready, [OutOfSync, OutOfSync, OutOfSync, LATER, OutOfSync, OutOfSync], None)]
#[case::suspended(powered(Suspended), Ready, [OutOfSync, OutOfSync, Synced, LATER, OutOfSync, LATER], Some(Evidence::Suspended))]
#[case::paused_by_its_host(powered(Paused), Ready, [OutOfSync, OutOfSync, OutOfSync, LATER, OutOfSync, LATER], None)]
#[case::going(powered(Deleting), Pending, [LATER, Synced, Progressing, LATER, Synced, Progressing], None)]
#[case::deleted_and_replaced_by_its_group(
    Machine { recovery: Some(Recovery::Group("web".to_owned())), ..powered(Deleted) },
    Failed(String::new()),
    [LATER, Synced, Synced, LATER, Synced, Synced],
    Some(Evidence::Gone)
)]
#[case::failed_before_it_ever_ran(powered(Unknown), Failed(String::new()), [LATER, LATER, OutOfSync, LATER, OutOfSync, OutOfSync], None)]
#[case::unreadable(powered(Unknown), Pending, [LATER, LATER, OutOfSync, LATER, Progressing, LATER], None)]
#[case::that_only_its_deletion_ends(Machine { lifecycle: Lifecycle::Ephemeral, ..powered(Running) }, Ready, [Synced, NEVER, NEVER, LATER, OutOfSync, OutOfSync], None)]
#[case::sold_by_the_term(Machine { lifecycle: Lifecycle::Prepaid, ..powered(Running) }, Ready, [Synced, OutOfSync, OutOfSync, NEVER, OutOfSync, OutOfSync], None)]
fn a_server_takes_each_change_by_what_it_does_now(#[case] machine: Machine, #[case] condition: Condition, #[case] want: [SyncStatus; 6], #[case] evidence: Option<Evidence>) {
    let (web, large) = (web(condition, machine), Size::Named("large".to_owned()));
    let kept = DiskDisposition { boot: DiskRetention::Delete, .. };
    let changes = [Change::Power(Power::On), Change::Power(Power::Off), Change::Power(Power::Cut), Change::Resize(&large), Change::Retain(kept)];
    let [on, off, cut, resized, retained] = changes.map(|change| answer(Machine::compare(&web, &change, ()).status()));
    assert_eq!([on, off, cut, resized, retained, answer(Machine::removal(&web))], want, "on, off, cut, another size, its data disk to keep, and its removal");
    assert_eq!(Halted::of(&web, Timestamp::UNIX_EPOCH).map(|halted| halted.evidence), evidence);
}

#[test]
fn a_boot_disk_without_an_id_goes_with_its_server() {
    let kept = DiskDisposition { boot: DiskRetention::Retain, .. };
    assert_eq!(answer(Machine::compare(&web(Ready, powered(Stopped)), &Change::Retain(kept), ()).status()), NEVER);
}

#[rstest]
#[case::off(&[("web", None)], Ready, Stopped, Source, OutOfSync)]
#[case::off_and_stuck_there(&[("web", None)], Pending, Stopped, Source, OutOfSync)]
#[case::suspended_with_the_disk_in_its_memory(&[("web", None)], Ready, Suspended, Source, LATER)]
#[case::off_beside_the_successor_that_has_it_too(&[("web", None), ("next", None)], Ready, Stopped, Source, OutOfSync)]
#[case::off_without_the_disk(&[], Ready, Stopped, Free, Synced)]
#[case::off_while_its_successor_has_it(&[("next", None)], Ready, Stopped, Target, Synced)]
#[case::off_while_somebody_else_has_it(&[("other", None)], Ready, Stopped, Elsewhere, Synced)]
#[case::off_and_shared_with_somebody_else(&[("web", None), ("other", None)], Ready, Stopped, Elsewhere, OutOfSync)]
#[case::off_under_another_name(&[("former", Some("web"))], Ready, Stopped, Source, OutOfSync)]
#[case::off_while_its_namesake_has_it(&[("web", Some("another"))], Ready, Stopped, Elsewhere, Synced)]
fn a_disk_is_taken_by_force_from_a_server_that_is(
    #[case] machines: &[(&str, Option<&str>)],
    #[case] condition: Condition,
    #[case] power: PowerState,
    #[case] position: Position,
    #[case] want: SyncStatus,
) -> Result<(), &'static str> {
    let halted = Halted::of(&web(Ready, powered(power)), Timestamp::UNIX_EPOCH).ok_or("a server that executes nothing is halted")?;
    let disk = disk(condition, machines.iter().map(|(name, immutable)| Attachment { immutable: immutable.map(str::to_owned), ..on(name) }).collect());
    let forced = disks::Change::Attachment(attachments::Change::Detach { from: &halted.place, halted: Some(&halted) });
    let status = answer(Disk::compare(&disk, &forced, disks::Capabilities::default()).status());
    assert_eq!((Position::of(&disk.observed.attached, Some(&halted.place), Some(&on("next"))), status), (position, want));
    Ok(())
}

#[rstest]
#[case::regional_disk_of_a_supplier_that_moves_it(None, true, OutOfSync)]
#[case::zonal_disk_of_that_supplier(Some("a"), true, NEVER)]
#[case::regional_disk_of_any_other_supplier(None, false, NEVER)]
fn a_disk_is_forced_from_its_server_only_where_its_supplier_does_that(#[case] zone: Option<&str>, #[case] takes_over_regional_disks: bool, #[case] want: SyncStatus) {
    let next = Observation { identity: Identity { id: "next".to_owned(), immutable: "next".to_owned() }, ..web(Ready, powered(Running)) };
    let disk = Observation { location: Location { region: None, zone: zone.map(str::to_owned) }, ..disk(Ready, vec![on("web")]) };
    let former = on("web");
    let change = disks::Change::Attachment(attachments::Change::Attach { to: Placement { machine: &next, interface: None }, from: Some(&former) });
    assert_eq!(answer(Disk::compare(&disk, &change, disks::Capabilities { takes_over_regional_disks, .. }).status()), want);
}

#[rstest]
#[case::that_is_still_taken(Pending, 10, |refusal| matches!(refusal, Refusal::State(_)))]
#[case::larger_than_the_disk(Ready, 20, |refusal| matches!(refusal, Refusal::Unsupported(_)))]
fn no_disk_is_ordered_from_a_snapshot(#[case] condition: Condition, #[case] gibibytes: u64, #[case] is_expected: fn(Refusal) -> bool) {
    let snapshot = Observation::new("daily", "daily", None, condition, Snapshot { bytes: Some(gibibytes << 30), source: None, created_at: None, .. });
    let request = disks::Request { bytes: const { NonZero::new(10 << 30).unwrap() }, kind: None, snapshot: Some(&snapshot) };
    let reviewed = Disk::review(&request, Provider::Google, disks::Capabilities::default());
    assert!(reviewed.as_ref().err().and_then(ProviderError::refusal).is_some_and(is_expected), "{reviewed:?}");
}

#[rstest]
#[case::where_it_is("a", None, None, [Synced, OutOfSync])]
#[case::at_a_namesake_in_another_zone("b", None, None, [LATER, Synced])]
#[case::for_a_namesake_in_another_zone("b", None, Some("a"), [OutOfSync, Synced])]
#[case::at_another_interface_of_its_server("a", Some("nic1"), None, [LATER, LATER])]
fn an_address_is_at_one_interface_of_one_server(#[case] zone: &str, #[case] interface: Option<&str>, #[case] from: Option<&str>, #[case] want: [SyncStatus; 2]) {
    let zoned = |zone: &str| Location { region: Some("us-central1".to_owned()), zone: Some(format!("us-central1-{zone}")) };
    let interfaces = [("nic0", true), ("nic1", false)].map(|(id, primary)| NetworkInterface { id: id.to_owned(), primary }).into();
    let machine = Observation { location: zoned(zone), ..web(Ready, Machine { interfaces, ..powered(Running) }) };
    let attached = vec![Attachment { location: zoned("a"), interface: Some("nic0".to_owned()), ..on("web") }];
    let address = Observation::new("entry", "entry", None, Ready, Address { ip: None, attached, .. });
    let (place, former) = (Placement { machine: &machine, interface }, from.map(|zone| Attachment { location: zoned(zone), ..on("web") }));
    let changes = [attachments::Change::Attach { to: place, from: former.as_ref() }, attachments::Change::Detach { from: &place.into(), .. }];
    assert_eq!(changes.map(|change| answer(Address::compare(&address, &change, ()).status())), want, "to attach it there, and to take it away from there");
}

#[test]
fn an_interrupted_change_stays_the_same_order_whatever_its_server_does_meanwhile() -> serde_json::Result<()> {
    let written = |web: &Observation<Machine>, read_at| {
        let (from, halted) = (Placement { machine: web, interface: Some("1") }.into(), Halted::of(web, read_at));
        serde_json::to_value(attachments::Change::Detach { from: &from, halted: halted.as_ref() })
    };
    let [stopped, suspended] = [Stopped, Suspended].map(|power| web(Ready, powered(power)));
    let another = Observation::new("next", "next", None, Ready, powered(Stopped));
    let order = written(&stopped, Timestamp::UNIX_EPOCH)?;
    assert_eq!(order, written(&suspended, Timestamp::MAX)?);
    assert_ne!(order, written(&another, Timestamp::UNIX_EPOCH)?);
    Ok(())
}
