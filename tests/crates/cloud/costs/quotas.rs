use jiff::Timestamp;
use rstest::rstest;
use zirbana_accounts::Provider;
use zirbana_accounts::quotas::{Quota, QuotaScope, Reservation};
use zirbana_costs::{Partial, quotas::QuotaDemand};

// --- [FIXTURES] ------------------------------------------------------------------------

fn vcpus(&(used, required, slots): &(u64, u64, Option<u32>)) -> Quota {
    let scope = QuotaScope { provider: Provider::Aws, account: "1".to_owned(), region: None };
    let slots = slots.map(|available| Reservation { id: "web".to_owned(), account: "1".to_owned(), zone: "a".to_owned(), available, observed: Timestamp::UNIX_EPOCH });
    Quota { scope, name: "vCPUs".to_owned(), used, limit: 16, required, observed: Timestamp::UNIX_EPOCH, reservations: slots.into_iter().collect() }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::without_a_reservation(&[(4, 4, None)], &[0], (4, 12, true))]
#[case::with_a_free_slot(&[(4, 4, Some(1))], &[0], (0, 12, true))]
#[case::with_every_slot_in_use(&[(4, 4, Some(0))], &[0], (4, 12, true))]
#[case::that_are_more_than_the_slots(&[(4, 4, Some(1)), (4, 4, Some(1))], &[0, 1], (4, 12, true))]
#[case::of_which_one_stays_closed(&[(4, 4, Some(1)), (4, 4, Some(1))], &[1], (0, 12, true))]
#[case::whose_quota_was_read_while_its_use_changed(&[(4, 2, None), (6, 2, None)], &[0, 1], (4, 10, false))]
fn machines_take_free_slots_and_then_from_what_the_lowest_reading_leaves(#[case] machines: &[(u64, u64, Option<u32>)], #[case] ordered: &[usize], #[case] want: (u64, u64, bool)) {
    let quotas = machines.iter().map(|machine| [vcpus(machine)]).collect::<Vec<_>>();
    let demands = QuotaDemand::of(quotas.iter().map(<[Quota; 1]>::as_slice).enumerate());
    let told = demands.iter().map(|demand| (demand.units(|machine| ordered.contains(machine)), demand.remaining, demand.is_steady)).collect::<Vec<_>>();
    assert_eq!(told, [want], "units from the quota, what is left of it, and whether every reading agrees");
}

#[rstest]
#[case::until_the_first_quota_ends(&[(0, 4, None), (13, 1, None)], Some(3))]
#[case::with_free_slots_beside_the_quota(&[(0, 4, Some(2))], Some(6))]
#[case::without_an_end_where_an_order_takes_nothing(&[(0, 0, None)], None)]
#[case::without_an_end_where_no_quota_is_known(&[], None)]
fn limits_have_room(#[case] quotas: &[(u64, u64, Option<u32>)], #[case] want: Option<u64>) {
    let limits = quotas.iter().map(vcpus).collect::<Partial<Quota>>();
    assert_eq!(limits.headroom().map(|(orders, _)| orders), want, "{limits}");
}
