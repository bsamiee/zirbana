use core::num::NonZero;

use bytesize::GIB;
use futures::TryStreamExt;
use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_accounts::{Location, Provider, aws, aws_sdk::AccessKey};
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, google_key, online};
use zirbana_compute::addresses::AddressFamily;
use zirbana_compute::disks::{self, DiskKind};
use zirbana_compute::machines::Size;
use zirbana_compute::quotas::{Allowance, Order, Quota, QuotaScope, Reservation, charges};

use crate::google::project;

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

fn elastic_block_store(request: &Request<Bytes>) -> Option<Value> {
    let limit = |name: &str, value: u32| json!({ "ServiceCode": "ebs", "QuotaCode": name, "QuotaName": name, "Value": value, "Unit": "None" });
    let quotas = || {
        json!({ "Quotas": [
            limit("Storage for General Purpose SSD (gp3) volumes, in TiB", 50),
            limit("Storage for General Purpose SSD (gp3) volumes in multi-az-1 configuration, in TiB", 20),
            limit("Storage modifications for Provisioned IOPS SSD (io2) volumes, in TiB", 500),
            limit("Storage for Provisioned IOPS SSD (io2) volumes, in TiB", 20),
            limit("Storage for Provisioned IOPS Adaptive SSD (io2a) volumes, in TiB", 30),
            limit("IOPS for Provisioned IOPS SSD (io2) volumes", 100_000)
        ] })
    };
    let volumes = "<DescribeVolumesResponse><volumeSet><item><size>500</size><iops>4000</iops></item><item><size>24</size><iops>1000</iops></item></volumeSet></DescribeVolumesResponse>";
    let caller = "<GetCallerIdentityResponse><GetCallerIdentityResult><Account>123456789012</Account></GetCallerIdentityResult></GetCallerIdentityResponse>";
    match request.headers().get("x-amz-target") {
        Some(target) => target.as_bytes().ends_with(b"ServiceQuotas").then(quotas),
        None =>
            [(b"Action=DescribeVolumes".as_slice(), volumes), (b"Action=GetCallerIdentity", caller)].into_iter().find_map(|(action, answer)| request.body().starts_with(action).then(|| json!(answer))),
    }
}

fn compute_engine(request: &Request<Bytes>) -> Option<Value> {
    let usage = |rows: &[(&str, u32, u32)]| json!({ "quotas": rows.iter().map(|(metric, limit, used)| json!({ "metric": metric, "limit": limit, "usage": used })).collect::<Value>() });
    match request.uri().path() {
        "/compute/v1/projects/shop" => Some(usage(&[("CPUS_ALL_REGIONS", 32, 8)])),
        "/compute/v1/projects/shop/regions/us-central1" => Some(usage(&[("CPUS", 24, 2), ("N2_CPUS", 16, 4), ("INSTANCES", 24, 1), ("HDB_TOTAL_GB", 500, 100)])),
        "/v1/projects/shop/locations/global/services/compute.googleapis.com/quotaInfos" => {
            let limit = |dimensions: Value, value: &str| json!({ "dimensions": dimensions, "details": { "value": value }, "applicableLocations": ["us-central1"] });
            let limits =
                [limit(json!({}), "12"), limit(json!({ "vm_family": "C4" }), "24"), limit(json!({ "region": "us-east1" }), "96"), limit(json!({ "region": "us-central1", "vm_family": "C4" }), "48")];
            Some(json!({ "quotaInfos": [{ "metric": "compute.googleapis.com/cpus_per_vm_family", "dimensions": ["region", "vm_family"], "dimensionsInfos": limits }] }))
        }
        "/v3/projects/shop/timeSeries" => Some(json!({ "timeSeries": [] })),
        path => {
            let name = path.strip_prefix("/compute/v1/projects/shop/zones/us-central1-a/machineTypes/")?;
            Some(json!({ "name": name, "guestCpus": name.rsplit('-').next()?.parse::<u32>().ok()?, "memoryMb": 16_384 }))
        }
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
    let quota = [Quota { scope, name: "vCPUs".to_owned(), used: 4, limit: 5, required: 4, observed: Timestamp::UNIX_EPOCH, counts_reservations }];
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
        let team = Team::new(Client::connect("token")?, Some("nyc3".to_owned()));
        let quotas = team.quotas(order, Timestamp::UNIX_EPOCH).try_collect::<Vec<_>>().await?;
        assert_eq!(quotas.iter().map(|quota| (quota.name.as_str(), quota.used, quota.limit)).collect::<Vec<_>>(), want, "{order}");
        assert!(quotas.iter().all(|quota| quota.required == 1), "{quotas:?}");
        Ok(())
    })
}

#[rstest]
#[case::by_its_size("gp3", None, &[(524, 51_200, 10)])]
#[case::kind_newer_than_this_library("io2a", None, &[(524, 30_720, 10)])]
#[case::by_its_rate_too("io2", NonZero::new(8_000), &[(524, 20_480, 10), (5_000, 100_000, 8_000)])]
fn an_ebs_volume_counts_against_the_quotas_aws_names_for_its_kind(#[case] name: &str, #[case] iops: Option<NonZero<u32>>, #[case] want: &[(u64, u64, u64)]) -> Outcome {
    online(Answers(elastic_block_store), async |internet| {
        let config = aws::connect(aws::Credential::Key(AccessKey { id: "testing", secret: "testing", session_token: None }), Some("eu-central-1")).await;
        let account = aws::Account::new(&config.into_builder().endpoint_url(&internet.address).build(), Location::default());
        let kind = DiskKind { name: name.to_owned(), iops, throughput: None };
        let order = Order::Disk(disks::Request { bytes: const { NonZero::new(10 << 30).unwrap() }, kind: Some(&kind), snapshot: None });
        let quotas = account.quotas(order, Timestamp::UNIX_EPOCH).try_collect::<Vec<_>>().await?;
        assert_eq!(quotas.iter().map(|quota| (quota.used, quota.limit, quota.required)).collect::<Vec<_>>(), want, "10 GiB of {name}");
        Ok(())
    })
}

#[rstest]
#[case::shared_by_the_first_families("e2-standard-4", &[(8, 32, 4), (1, 24, 1), (2, 24, 4)])]
#[case::regional_quota_of_the_family("n2-standard-8", &[(8, 32, 8), (1, 24, 1), (4, 16, 8)])]
#[case::first_machine_of_a_family("c4-standard-8", &[(8, 32, 8), (1, 24, 1), (0, 48, 8)])]
#[case::family_with_the_default_limit("n4-standard-2", &[(8, 32, 2), (1, 24, 1), (0, 12, 2)])]
fn a_compute_engine_machine_counts_against_the_quota_of_its_family(#[case] name: &str, #[case] want: &[(u64, u64, u64)]) -> Outcome {
    let size = Size::Named(name.to_owned());
    assert_compute_engine(Order::Machine(&size), want)
}

#[rstest]
#[case::in_one_zone("hyperdisk-balanced", &[(100, 500, 10)])]
#[case::copied_to_a_second_zone("hyperdisk-balanced-high-availability", &[(100, 500, 20)])]
fn a_compute_engine_disk_counts_each_of_its_copies(#[case] name: &str, #[case] want: &[(u64, u64, u64)]) -> Outcome {
    let kind = DiskKind { name: name.to_owned(), iops: None, throughput: None };
    assert_compute_engine(Order::Disk(disks::Request { bytes: const { NonZero::new(10 << 30).unwrap() }, kind: Some(&kind), snapshot: None }), want)
}

fn assert_compute_engine(order: Order<'_>, want: &[(u64, u64, u64)]) -> Outcome {
    project(Answers(compute_engine), &google_key("shop")?, async |project| {
        let quotas = project.quotas(order, "2026-12-24T00:00:00Z".parse()?).try_collect::<Vec<_>>().await?;
        assert_eq!(quotas.iter().map(|quota| (quota.used, quota.limit, quota.required)).collect::<Vec<_>>(), want, "{order}");
        Ok(())
    })
}
