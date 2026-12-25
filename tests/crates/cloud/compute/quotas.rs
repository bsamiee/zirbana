#![cfg(target_os = "linux")]

use core::num::NonZero;

use bytesize::GIB;
use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_accounts::{Provider, ProviderError};
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, online};
use zirbana_compute::addresses::AddressFamily;
use zirbana_compute::disks;
use zirbana_compute::quotas::{Allowance, Order, Quota, QuotaScope, Reservation, charges};

// --- [FIXTURES] ------------------------------------------------------------------------

fn slots((zone, available): (&str, u32)) -> Reservation { Reservation { id: "web".to_owned(), account: "1".to_owned(), zone: zone.to_owned(), available, observed: Timestamp::UNIX_EPOCH } }

fn team(request: &Request<Bytes>) -> Option<Value> {
    match request.uri().path() {
        "/v2/account" => Some(json!({ "account": { "status": "active", "team": { "uuid": "1" } } })),
        "/v2/account/resource_limits" => {
            let limits = [("volume_count", 10), ("volume_global_capacity_bytes", 100 * GIB), ("floating_ip_count", 3), ("floating_ip_reserved_ipv6_count", 5)];
            Some(json!({ "resource_limits": limits.map(|(resource, limit)| json!({ "resource": resource, "limit": limit.to_string() })) }))
        }
        "/v2/volumes" => Some(json!({ "volumes": [{ "size_gigabytes": 10 }, { "size_gigabytes": 20 }] })),
        "/v2/reserved_ips" => Some(json!({ "reserved_ips": [], "meta": { "total": 3 } })),
        "/v2/reserved_ipv6" => Some(json!({ "reserved_ipv6s": [], "meta": { "total": 1 } })),
        _ => None,
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::no_reservation(true, vec![vec![]], &[(0, 4)])]
#[case::one_free_slot(true, vec![vec![("a", 1)]], &[])]
#[case::reservation_in_full_use(true, vec![vec![("a", 0)]], &[(0, 4)])]
#[case::fewer_slots_than_machines(true, vec![vec![("a", 1)], vec![("a", 1)]], &[(1, 4)])]
#[case::machine_with_a_choice_leaves_the_slot_another_needs(true, vec![vec![("a", 1), ("b", 1)], vec![("a", 1)]], &[])]
#[case::quota_that_no_reservation_fills(false, vec![vec![("a", 1)]], &[(0, 4)])]
fn a_machine_takes_a_free_slot_before_the_quota(#[case] counts_reservations: bool, #[case] machines: Vec<Vec<(&str, u32)>>, #[case] want: &[(usize, u64)]) {
    let scope = QuotaScope { provider: Provider::Aws, account: "1".to_owned(), region: None };
    let quota = [Quota { scope, name: "vCPUs".to_owned(), used: 4, limit: 5, required: 4, observed: None, counts_reservations }];
    let reservations = machines.into_iter().map(|held| held.into_iter().map(slots).collect::<Vec<_>>()).collect::<Vec<_>>();
    let charged = charges(reservations.iter().enumerate().map(|(machine, held)| (machine, quota.as_slice(), held.as_slice())));
    let got = charged.into_iter().flat_map(|charge| charge.required).collect::<Vec<_>>();
    assert_eq!(got, want, "machines with {reservations:?}");
}

#[rstest]
#[case::disk(Order::Disk(disks::Request { bytes: NonZero::<u64>::MIN, kind: None, snapshot: None }), &[("volume_count", 2, 10), ("volume_global_capacity_bytes", 30 * GIB, 100 * GIB)])]
#[case::ipv4_address(Order::Address(AddressFamily::Ipv4), &[("floating_ip_count", 3, 3)])]
#[case::ipv6_address(Order::Address(AddressFamily::Ipv6(None)), &[("floating_ip_reserved_ipv6_count", 1, 5)])]
#[case::snapshot_without_a_published_limit(Order::Snapshot, &[])]
fn an_order_reads_the_quotas_it_takes_from(#[case] order: Order<'static>, #[case] want: &[(&str, u64, u64)]) -> Outcome {
    online(Answers(team), async |_| {
        let quotas = Team::new(Client::connect("token")?, Some("nyc3".to_owned())).quotas(order, Timestamp::UNIX_EPOCH).await?;
        let quotas = quotas.into_iter().collect::<Result<Vec<_>, ProviderError>>()?;
        assert_eq!(quotas.iter().map(|quota| (quota.name.as_str(), quota.used, quota.limit)).collect::<Vec<_>>(), want, "{order}");
        assert!(quotas.iter().all(|quota| quota.required == 1), "{quotas:?}");
        Ok(())
    })
}
