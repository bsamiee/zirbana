use core::assert_matches;
use core::num::NonZero;
use std::collections::BTreeMap;

use bytesize::GIB;
use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_accounts::quotas::{Quota, QuotaScope};
use zirbana_accounts::{Location, Provider, Refusal};
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, accounts, online};
use zirbana_compute::addresses::AddressFamily;
use zirbana_compute::hardware::{DiskKind, Hardware};
use zirbana_compute::machines::{self, Size};
use zirbana_compute::offers::{Availability, Catalog, CurrentDisk, DiskOrder, Headroom, MachineOrder, Offer, Offering, Order, Place};
use zirbana_compute::quotas::{Reservation, demands};
use zirbana_costs::Gap;

use crate::accounts::google;

// --- [FIXTURES] ------------------------------------------------------------------------

const TEN_GIBIBYTES: NonZero<u64> = NonZero::new(10 << 30).unwrap();

fn slots(available: u32) -> Reservation { Reservation { id: "web".to_owned(), account: "1".to_owned(), zone: "a".to_owned(), available, observed: Timestamp::UNIX_EPOCH } }

fn vcpus(used: u64, required: u64) -> Quota {
    let scope = QuotaScope { provider: Provider::Aws, account: "1".to_owned(), region: None };
    Quota { scope, name: "vCPUs".to_owned(), used, limit: 16, required, observed: Timestamp::UNIX_EPOCH, counts_reservations: true }
}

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

fn amazon(request: &Request<Bytes>) -> Option<Value> {
    let limit = |name: &str, value: f64| json!({ "ServiceCode": "ebs", "QuotaCode": name, "QuotaName": name, "Value": value, "Unit": "None" });
    let quotas = || {
        json!({ "Quotas": [
            limit("Storage for General Purpose SSD (gp3) volumes, in TiB", 50.5),
            limit("Storage for General Purpose SSD (gp3) multi-az-1 configuration volumes, in TiB", 20.0),
            limit("Storage modifications for General Purpose SSD (gp3) volumes, in TiB", 500.0),
            limit("Storage modifications for Provisioned IOPS SSD (io2) volumes, in TiB", 20.0),
            limit("Storage for Provisioned IOPS SSD (io2) volumes, in TiB", 20.0),
            limit("Provisioned storage for Provisioned IOPS Adaptive SSD (io2a) volumes, in TiB", 30.0),
            limit("IOPS for Provisioned IOPS SSD (io2) volumes", 100_000.0)
        ] })
    };
    let changes = "<DescribeVolumesModificationsResponse><volumeModificationSet><item><originalSize>100</originalSize></item></volumeModificationSet></DescribeVolumesModificationsResponse>";
    let copied = "<multiAvailabilityZoneConfiguration><configurationType>multi-az-1</configurationType></multiAvailabilityZoneConfiguration>";
    let volumes = [(500, 4_000, ""), (24, 1_000, ""), (900, 9_000, copied)].map(|(size, iops, configuration)| format!("<item><size>{size}</size><iops>{iops}</iops>{configuration}</item>"));
    let volumes = format!("<DescribeVolumesResponse><volumeSet>{}</volumeSet></DescribeVolumesResponse>", volumes.concat());
    let caller = "<GetCallerIdentityResponse><GetCallerIdentityResult><Account>123456789012</Account></GetCallerIdentityResult></GetCallerIdentityResponse>";
    let subnets =
        "<DescribeSubnetsResponse><subnetSet><item><availabilityZone>eu-central-1b</availabilityZone><availabilityZoneId>euc1-az3</availabilityZoneId></item></subnetSet></DescribeSubnetsResponse>";
    let reservations = "<DescribeCapacityReservationsResponse><capacityReservationSet>\
        <item><capacityReservationId>cr-a</capacityReservationId><ownerId>1</ownerId><availabilityZoneId>euc1-az2</availabilityZoneId><availableInstanceCount>2</availableInstanceCount></item>\
        <item><capacityReservationId>cr-b</capacityReservationId><ownerId>1</ownerId><availabilityZoneId>euc1-az3</availabilityZoneId><availableInstanceCount>3</availableInstanceCount></item>\
        </capacityReservationSet></DescribeCapacityReservationsResponse>";
    let image = |platform: &str| format!("<DescribeImagesResponse><imagesSet><item><platformDetails>{platform}</platformDetails></item></imagesSet></DescribeImagesResponse>");
    let (linux, rhel) = (image("Linux/UNIX"), image("Red Hat Enterprise Linux"));
    let is_for_linux = str::from_utf8(request.body()).is_ok_and(|body| body.contains("Linux%2FUNIX"));
    let reservations = if is_for_linux { reservations } else { "<DescribeCapacityReservationsResponse></DescribeCapacityReservationsResponse>" };
    let answers = [
        ("Action=DescribeVolumesModifications", changes),
        ("Action=DescribeVolumes", &volumes),
        ("Action=GetCallerIdentity", caller),
        ("Action=DescribeSubnets", subnets),
        ("Action=DescribeCapacityReservations", reservations),
    ];
    let images = [("ImageId.1=ami-1", linux.as_str()), ("ImageId.1=ami-2", rhel.as_str())];
    let body = str::from_utf8(request.body()).ok()?;
    match request.headers().get("x-amz-target") {
        Some(target) => target.as_bytes().ends_with(b"ServiceQuotas").then(quotas),
        None => answers.into_iter().chain(images).find_map(|(asked, answer)| body.contains(asked).then(|| json!(answer))),
    }
}

fn microsoft(request: &Request<Bytes>) -> Option<Value> {
    let usage = |name: &str, used: u32| json!({ "name": { "value": name }, "currentValue": used, "limit": 50_000 });
    match request.uri().path() {
        "/api/retail/prices" => {
            let meter = json!({
                "productName": "Standard HDD Managed Disks", "skuName": "Snapshots ZRS", "skuId": "S", "meterName": "ZRS Snapshots", "meterId": "Z", "armSkuName": "", "armRegionName": "westeurope",
                    "effectiveStartDate": null,
                "currencyCode": "USD", "unitOfMeasure": "1 GB/Month", "tierMinimumUnits": 0.0, "retailPrice": 0.05
            });
            let is_sold = request.uri().query().is_some_and(|query| query.contains("westeurope"));
            Some(json!({ "Items": is_sold.then_some(meter).as_slice(), "NextPageLink": null }))
        }
        path => path.ends_with("/usages").then(|| json!({ "value": [usage("StandardSnapshotCount", 3), usage("ZRSSnapshotCount", 7)] })),
    }
}

fn compute_engine(request: &Request<Bytes>) -> Option<Value> {
    let usage = |rows: &[(&str, u32, u32)]| json!({ "quotas": rows.iter().map(|(metric, limit, used)| json!({ "metric": metric, "limit": limit, "usage": used })).collect::<Value>() });
    match request.uri().path() {
        "/compute/v1/projects/shop" => Some(usage(&[("CPUS_ALL_REGIONS", 32, 8)])),
        "/compute/v1/projects/shop/regions/us-central1" => Some(usage(&[
            ("CPUS", 24, 2),
            ("N2_CPUS", 16, 4),
            ("TPU_V5P_CHIPS", 16, 4),
            ("INSTANCES", 24, 1),
            ("IN_USE_ADDRESSES", 8, 2),
            ("STATIC_ADDRESSES", 8, 3),
            ("STATIC_EXTERNAL_IPV6_ADDRESS_RANGES", 8, 4),
            ("DISKS_TOTAL_GB", 500, 50),
            ("HDB_TOTAL_GB", 500, 100),
            ("HDB_TOTAL_IOPS", 160_000, 6_000),
            ("HDB_TOTAL_THROUGHPUT", 2_000, 150),
        ])),
        "/compute/v1/projects/debian-cloud/global/images/family/debian-13" => Some(json!({ "name": "debian-13", "diskSizeGb": "10" })),
        "/compute/v1/projects/shop/zones/us-central1-a" => Some(json!({ "status": "UP" })),
        "/compute/v1/projects/shop/zones/us-central1-a/reservations" => Some(json!({})),
        "/v1/projects/shop/locations/global/services/compute.googleapis.com/quotaInfos" => {
            let limit = |dimensions: Value, value: &str| json!({ "dimensions": dimensions, "details": { "value": value }, "applicableLocations": ["us-central1"] });
            let limits =
                [limit(json!({}), "12"), limit(json!({ "vm_family": "C4" }), "24"), limit(json!({ "region": "us-east1" }), "96"), limit(json!({ "region": "us-central1", "vm_family": "C4" }), "48")];
            Some(json!({ "quotaInfos": [
                { "metric": "compute.googleapis.com/cpus_per_vm_family", "dimensions": ["region", "vm_family"], "dimensionsInfos": limits },
                { "metric": "compute.googleapis.com/tpus_per_tpu_family", "dimensions": ["region", "tpu_family"], "dimensionsInfos": [limit(json!({}), "0")] },
                { "metric": "compute.googleapis.com/tpu_v5p_chips", "metricDisplayName": "TPU v5p chips", "dimensions": ["region"] }
            ] }))
        }
        "/v3/projects/shop/timeSeries" => Some(json!({ "timeSeries": [] })),
        path => {
            let name = path.strip_prefix("/compute/v1/projects/shop/zones/us-central1-a/machineTypes/")?;
            Some(json!({ "name": name, "selfLink": path, "guestCpus": name.rsplit('-').next()?.trim_end_matches('t').parse::<u32>().ok()?, "memoryMb": 16_384 }))
        }
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CHARGES]

#[rstest]
#[case::no_reservation(&[4], None, &[0], 4)]
#[case::free_slot(&[4], Some(1), &[0], 0)]
#[case::slots_in_full_use(&[4], Some(0), &[0], 4)]
#[case::fewer_slots_than_machines(&[4, 4], Some(1), &[0, 1], 4)]
#[case::slot_of_a_machine_that_stays_closed(&[4, 4], Some(1), &[1], 0)]
fn machines_take_free_slots_before_the_quota(#[case] machines: &[u64], #[case] available: Option<u32>, #[case] ordered: &[usize], #[case] want: u64) {
    let quotas = machines.iter().map(|required| [vcpus(4, *required)]).collect::<Vec<_>>();
    let reservations = available.map(slots);
    let demands = demands(quotas.iter().enumerate().map(|(machine, quota)| (machine, quota.as_slice(), reservations.as_slice())));
    assert_eq!(demands.iter().map(|demand| demand.units(|machine| ordered.contains(machine))).collect::<Vec<_>>(), [want], "{ordered:?} of {machines:?} with {available:?} free");
}

#[test]
fn a_quota_that_no_reservation_fills_is_charged_beside_a_free_slot() {
    let (quota, slots) = ([Quota { counts_reservations: false, ..vcpus(4, 1) }], [slots(1)]);
    assert_eq!(demands([("web", quota.as_slice(), slots.as_slice())]).iter().map(|demand| demand.units(|_| true)).collect::<Vec<_>>(), [1]);
}

#[test]
fn the_lowest_of_two_readings_counts_and_is_called_unsteady() {
    let (earlier, later) = ([vcpus(4, 2)], [vcpus(6, 2)]);
    let demands = demands([("web", earlier.as_slice(), <&[_]>::default()), ("api", later.as_slice(), <&[_]>::default())]);
    assert_eq!(demands.iter().map(|demand| (demand.remaining, demand.is_steady)).collect::<Vec<_>>(), [(10, false)]);
}

// --- [DIGITALOCEAN]

#[rstest]
#[case::new_disk(Order::Disk(DiskOrder { bytes: TEN_GIBIBYTES, .. }), &[("volume_count", 2, 10, 1), ("volume_global_capacity_bytes", 30 * GIB, 100 * GIB, 10 * GIB)])]
#[case::growing_disk(Order::Disk(DiskOrder { bytes: TEN_GIBIBYTES, current: Some(CurrentDisk { id: "data", bytes: 4 * GIB }), .. }), &[("volume_global_capacity_bytes", 30 * GIB, 100 * GIB, 6 * GIB)])]
#[case::ipv4_address(Order::Address(AddressFamily::Ipv4), &[("floating_ip_count", 3, 3, 1)])]
#[case::ipv6_address(Order::Address(AddressFamily::Ipv6(None)), &[("floating_ip_reserved_ipv6_count", 1, 5, 1)])]
#[case::snapshot_without_a_published_limit(Order::Snapshot, &[])]
fn an_order_reads_the_quotas_it_takes_from(#[case] order: Order<'static>, #[case] want: &[(&str, u64, u64, u64)]) -> Outcome {
    online(Answers(team), async |_| {
        let quotas = accounts::digitalocean(Some("nyc3"))?.quotas(&order, Timestamp::UNIX_EPOCH).await?.into_iter().collect::<Result<Vec<_>, _>>()?;
        assert_eq!(quotas.iter().map(|quota| (quota.name.as_str(), quota.used, quota.limit, quota.required)).collect::<Vec<_>>(), want, "{order}");
        Ok(())
    })
}

// --- [AWS]

#[rstest]
#[case::by_its_size("gp3", None, None, &[(524, 51_712, 10)])]
#[case::kind_newer_than_this_library("io2a", None, None, &[(524, 30_720, 10)])]
#[case::by_its_rate_too("io2", NonZero::new(8_000), None, &[(524, 20_480, 10), (5_000, 100_000, 8_000)])]
#[case::growing("io2", NonZero::new(8_000), Some(4), &[(524, 20_480, 6), (100, 20_480, 4)])]
fn an_ebs_volume_counts_against_the_quotas_aws_names_for_its_kind(#[case] name: &str, #[case] iops: Option<NonZero<u32>>, #[case] current: Option<u64>, #[case] want: &[(u64, u64, u64)]) -> Outcome {
    online(Answers(amazon), async |internet| {
        let kind = DiskKind { name: name.to_owned(), iops, throughput: None };
        let current = current.map(|gibibytes| CurrentDisk { id: "vol-1", bytes: gibibytes * GIB });
        let order = Order::Disk(DiskOrder { bytes: TEN_GIBIBYTES, kind: Some(kind), current });
        let quotas = accounts::aws(internet, "eu-central-1").await.quotas(&order, Timestamp::UNIX_EPOCH).await?.into_iter().collect::<Result<Vec<_>, _>>()?;
        assert_eq!(quotas.iter().map(|quota| (quota.used, quota.limit, quota.required)).collect::<Vec<_>>(), want, "10 GiB of {name}");
        Ok(())
    })
}

#[rstest]
#[case::zone_of_its_subnet("ami-1", Some("subnet-1"), Some(&[("cr-b", 3)][..]))]
#[case::slots_for_another_system("ami-2", Some("subnet-1"), Some(&[][..]))]
#[case::zone_that_ec2_picks("ami-1", None, None)]
fn an_ec2_machine_counts_the_free_slots_for_its_system_in_the_zone_it_starts_in(#[case] image: &str, #[case] subnet: Option<&str>, #[case] want: Option<&[(&str, u32)]>) -> Outcome {
    let size = Size::Named("c8g.large".to_owned());
    let launch = machines::aws::Launch { image: image.to_owned(), subnet: subnet.map(str::to_owned), security_groups: Vec::new(), ssh_key: None, public_ip: None };
    online(Answers(amazon), async |internet| {
        let slots = match accounts::aws(internet, "eu-central-1").await.reservations(&MachineOrder { size: &size, launch: Some(&launch), .. }, Timestamp::UNIX_EPOCH).await {
            Err(error) if matches!(error.refusal(), Some(Refusal::Unsupported(_))) => None,
            slots => Some(slots?),
        };
        let slots = slots.as_ref().map(|slots| slots.iter().map(|slots| (slots.id.as_str(), slots.available)).collect::<Vec<_>>());
        assert_eq!(slots.as_deref(), want, "{image} in {subnet:?}");
        Ok(())
    })
}

// --- [AZURE]

#[rstest]
#[case::in_every_zone("westeurope", "ZRSSnapshotCount", 7)]
#[case::in_a_region_without_zones("westus", "StandardSnapshotCount", 3)]
fn an_azure_snapshot_counts_with_the_redundancy_its_region_gives_it(#[case] region: &str, #[case] name: &str, #[case] used: u64) -> Outcome {
    online(Answers(microsoft), async |_| {
        let quotas = accounts::azure(None, Some(region))?.quotas(&Order::Snapshot, "2026-12-24T00:00:00Z".parse()?).await?.into_iter().collect::<Result<Vec<_>, _>>()?;
        assert_eq!(quotas.iter().map(|quota| (quota.name.as_str(), quota.used)).collect::<Vec<_>>(), [(name, used)], "{region}");
        Ok(())
    })
}

// --- [GOOGLE]

#[rstest]
#[case::shared_by_the_first_families("e2-standard-4", &[(8, 32, 4), (1, 24, 1), (2, 24, 4)])]
#[case::regional_quota_of_the_family("n2-standard-8", &[(8, 32, 8), (1, 24, 1), (4, 16, 8)])]
#[case::first_machine_of_a_family("c4-standard-8", &[(8, 32, 8), (1, 24, 1), (0, 48, 8)])]
#[case::family_with_the_default_limit("n4-standard-2", &[(8, 32, 2), (1, 24, 1), (0, 12, 2)])]
#[case::tpu_with_a_quota_of_its_version("ct5p-hightpu-4t", &[(1, 24, 1), (4, 16, 4)])]
fn a_compute_engine_machine_counts_against_the_quota_of_its_family(#[case] name: &str, #[case] want: &[(u64, u64, u64)]) -> Outcome {
    assert_compute_engine(&Order::Server(&MachineOrder { size: &Size::Named(name.to_owned()), .. }), want)
}

#[rstest]
#[case::with_the_rates_its_size_gives_beyond_the_free_ones("hyperdisk-balanced", None, None, &[(100, 500, 10), (6_000, 160_000, 60), (150, 2_000, 15)])]
#[case::with_a_rate_of_its_own("hyperdisk-balanced", NonZero::new(4_000), None, &[(100, 500, 10), (6_000, 160_000, 1_000), (150, 2_000, 15)])]
#[case::copied_to_a_second_zone("hyperdisk-balanced-high-availability", None, None, &[(100, 500, 20), (6_000, 160_000, 60), (150, 2_000, 15)])]
#[case::growing_in_two_zones("pd-standard", None, Some("projects/shop/regions/us-central1/disks/data"), &[(50, 500, 12)])]
fn a_compute_engine_disk_counts_each_of_its_copies(#[case] name: &str, #[case] iops: Option<NonZero<u32>>, #[case] current: Option<&str>, #[case] want: &[(u64, u64, u64)]) -> Outcome {
    let kind = DiskKind { name: name.to_owned(), iops, throughput: None };
    let current = current.map(|id| CurrentDisk { id, bytes: 4 * GIB });
    assert_compute_engine(&Order::Disk(DiskOrder { bytes: TEN_GIBIBYTES, kind: Some(kind), current }), want)
}

#[rstest]
#[case::of_a_server(Order::PublicAddress, &[(2, 8, 1)])]
#[case::reserved(Order::Address(AddressFamily::Ipv4), &[(3, 8, 1)])]
#[case::range(Order::Address(AddressFamily::Ipv6(None)), &[(4, 8, 1)])]
fn compute_engine_counts_each_kind_of_address_by_itself(#[case] order: Order<'static>, #[case] want: &[(u64, u64, u64)]) -> Outcome { assert_compute_engine(&order, want) }

#[rstest]
#[case::with_a_persistent_disk("e2-standard-4", &[("CPUS", 4), ("CPUS_ALL_REGIONS", 4), ("DISKS_TOTAL_GB", 10)], (5, "CPUS"))]
#[case::with_the_hyperdisk_its_series_needs(
    "c4-standard-8",
    &[("cpus_per_vm_family/C4", 8), ("CPUS_ALL_REGIONS", 8), ("HDB_TOTAL_GB", 10), ("HDB_TOTAL_IOPS", 60), ("HDB_TOTAL_THROUGHPUT", 15)],
    (3, "CPUS_ALL_REGIONS")
)]
fn an_offering_counts_the_boot_disk_of_its_image_and_the_address_beside_the_server(#[case] name: &str, #[case] own: &[(&str, u64)], #[case] first: (u64, &str)) -> Outcome {
    let size = Size::Named(name.to_owned());
    let image = "projects/debian-cloud/global/images/family/debian-13".to_owned();
    let launch = machines::google::Launch { image, network: None, subnetwork: None, external_ip: true };
    online(Answers(compute_engine), async |_| {
        let offering = google()?.offering(&MachineOrder { size: &size, launch: Some(&launch), .. }, "2026-12-24T00:00:00Z".parse()?).await?;
        let required = offering.quotas.iter().map(|quota| (quota.name.as_str(), quota.required)).collect::<BTreeMap<_, _>>();
        assert_eq!(required, own.iter().copied().chain([("INSTANCES", 1), ("IN_USE_ADDRESSES", 1)]).collect::<BTreeMap<_, _>>(), "{offering}");
        assert_matches!(offering.headroom(), Headroom::Limited { machines, quota, is_complete: true } if (machines, quota.name.as_str()) == first, "{offering}");
        Ok(())
    })
}

fn assert_compute_engine(order: &Order<'_>, want: &[(u64, u64, u64)]) -> Outcome {
    online(Answers(compute_engine), async |_| {
        let quotas = google()?.quotas(order, "2026-12-24T00:00:00Z".parse()?).await?.into_iter().collect::<Result<Vec<_>, _>>()?;
        assert_eq!(quotas.iter().map(|quota| (quota.used, quota.limit, quota.required)).collect::<Vec<_>>(), want, "{order}");
        Ok(())
    })
}

// --- [HEADROOM]

#[rstest]
#[case::nowhere_sold(Availability::Unavailable, &[(16, 4)], None, |headroom: Headroom<'_>| matches!(headroom, Headroom::Unavailable))]
#[case::quota_that_ends_first(Availability::Offered, &[(16, 4), (3, 1)], None, |headroom: Headroom<'_>| matches!(headroom, Headroom::Limited { machines: 3, is_complete: true, .. }))]
#[case::quota_beside_one_nobody_read(Availability::Offered, &[(16, 4)], Some(Gap::Unread("addresses".to_owned())),
    |headroom: Headroom<'_>| matches!(headroom, Headroom::Limited { machines: 6, is_complete: false, .. }))]
#[case::quota_beside_one_nobody_publishes(Availability::Offered, &[(16, 4)], Some(Gap::Omitted("addresses".to_owned())),
    |headroom: Headroom<'_>| matches!(headroom, Headroom::Limited { machines: 6, is_complete: false, .. }))]
#[case::quota_the_machine_takes_nothing_of(Availability::Offered, &[(16, 0)], None, |headroom: Headroom<'_>| matches!(headroom, Headroom::Unlimited))]
#[case::nothing_read(Availability::Offered, &[], Some(Gap::Unread("quotas".to_owned())), |headroom: Headroom<'_>| matches!(headroom, Headroom::Unknown))]
fn headroom_tells_an_unknown_limit_from_none(#[case] availability: Availability, #[case] quotas: &[(u64, u64)], #[case] gap: Option<Gap>, #[case] is_expected: fn(Headroom<'_>) -> bool) {
    let place = Place { location: Location { region: Some("fra1".to_owned()), zone: None }, availability, .. };
    let offer = Offer { provider: Provider::Aws, name: "small".to_owned(), hardware: Hardware::default(), storage: None, locations: [place].into(), .. };
    let quotas = quotas.iter().map(|&(remaining, required)| Quota { limit: 20, used: 20 - remaining, counts_reservations: required > 1, ..vcpus(0, required) });
    let offering = Offering { offer, quotas: quotas.collect(), reservations: vec![slots(2)], gaps: gap.into_iter().collect() };
    assert!(is_expected(offering.headroom()), "{:?} of {offering}", offering.headroom());
}
