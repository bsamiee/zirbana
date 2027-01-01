use core::num::NonZero;

use bytesize::GIB;
use jiff::Timestamp;
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::json;
use zirbana_accounts::{Provider, ProviderError, Refusal, quotas::Quota};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, accounts, online};
use zirbana_compute::Compute;
use zirbana_compute::addresses::AddressFamily;
use zirbana_compute::hardware::DiskKind;
use zirbana_compute::machines::{self, BootDisk, MachineOrder, azure::Image, azure::Interface};
use zirbana_compute::offers::{Catalog, CurrentDisk, DiskOrder, Offering, Order};
use zirbana_costs::Partial;
use zirbana_costs::prices::{Charge, Price};
use zirbana_costs::rates::Period::{self, Hour, Month};

use crate::accounts::{account, azure, order};

// --- [MODULES] -------------------------------------------------------------------------

mod google;

// --- [VALUES] --------------------------------------------------------------------------

const TODAY: Timestamp = Timestamp::constant(1_798_070_400, 0);
const SMALLER: Option<CurrentDisk<'static>> = Some(CurrentDisk { id: "projects/shop/regions/us-central1/disks/data", bytes: 4 << 30 });

// --- [OPERATIONS] ----------------------------------------------------------------------

fn assert_answer(answer: Result<(Partial<Price>, Partial<Quota>), ProviderError>, price: Option<(&str, Period)>, quotas: Option<Vec<(u64, u64, u64)>>) -> Outcome {
    let (amount, period) = (price.map(|(amount, _)| amount.parse::<Decimal>()).transpose()?, price.map_or(Hour, |(_, period)| period));
    let shown = format!("{answer:?}");
    let told = match answer {
        Err(error) if matches!(error.refusal(), Some(Refusal::Unsupported(_))) => None,
        answer => {
            let (estimate, limits) = answer?;
            let amount = match estimate.whole().unwrap_or_default() {
                [Price { charge: Charge::Metered { price }, .. }] => price.tiers.first().map(|tier| tier.amount),
                _ => estimate.cost().ok().map(|cost| cost.over(period).round_dp(9)),
            };
            Some((amount, limits.items.iter().map(|quota| (quota.used, quota.limit, quota.required)).collect::<Vec<_>>()))
        }
    };
    assert_eq!(told, quotas.map(|quotas| (amount, quotas)), "{shown}");
    Ok(())
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [LISTS]

fn list(provider: Provider) -> Shelf {
    match provider {
        Provider::Aws => Shelf::aws(list_aws),
        Provider::Azure => Shelf::azure(list_azure),
        Provider::Google => google::list(|_, rate| vec![Some(rate)]),
        _ => Shelf::digitalocean(list_digitalocean),
    }
}

fn list_aws(objects: &mut Objects) {
    let volume = |family: &str, kind: &str, group: &str, usage: &str| {
        json!({
            "regionCode": "eu-central-1", "ebsAzConfiguration": "single-az",
            "productFamily": family, "volumeApiName": kind, "group": group, "usagetype": usage
        })
    };
    let server = |operation: &str| {
        json!({
            "regionCode": "eu-central-1", "instanceType": "m7i.large", "marketoption": "OnDemand",
            "tenancy": "Shared", "capacitystatus": "Used", "operation": operation
        })
    };
    let products = [
        (volume("Storage", "gp3", "EBS Storage", "VolumeUsage.gp3"), "GB-Mo", "0.0952"),
        (volume("System Operation", "gp3", "EBS IOPS", "VolumeP-IOPS.gp3"), "IOPS-Mo", "0.006"),
        (volume("Provisioned Throughput", "gp3", "EBS Throughput", "VolumeP-Throughput.gp3"), "GiBps-mo", "48.7424"),
        (volume("Storage", "gp3a", "EBS Storage", "VolumeConsumedUsage.gp3a"), "GB-Mo", "0.0952"),
        (volume("Storage", "gp3a", "EBS Storage Tier2", "VolumeConsumedUsage.gp3a.tier2"), "GB-Mo", "0.0714"),
        (volume("Storage", "io2", "EBS Storage", "VolumeUsage.io2"), "GB-month", "0.149"),
        (volume("System Operation", "io2", "EBS IOPS", "VolumeP-IOPS.io2"), "IOPS-Mo", "0.078"),
        (volume("System Operation", "io2", "EBS IOPS Tier 2", "VolumeP-IOPS.io2.tier2"), "IOPS-Mo", "0.0546"),
        (volume("System Operation", "io2", "EBS IOPS Tier 3", "VolumeP-IOPS.io2.tier3"), "IOPS-Mo", "0.03822"),
        (server("RunInstances"), "Hrs", "0.12075"),
        (server("RunInstances:0010"), "Hrs", "0.14955"),
    ];
    for (attributes, unit, price) in products {
        objects.publish_product("AmazonEC2", &attributes, unit, &[(0, price)]);
    }
    for (service, name, limit) in [
        ("ebs", "Storage for General Purpose SSD (gp3) volumes, in TiB", 50.5),
        ("ebs", "Storage for General Purpose SSD (gp3) multi-az-1 configuration volumes, in TiB", 20.0),
        ("ebs", "Provisioned storage for General Purpose Adaptive SSD (gp3a) volumes, in TiB", 50.0),
        ("ebs", "Storage for Provisioned IOPS SSD (io2) volumes, in TiB", 20.0),
        ("ebs", "Storage modifications for Provisioned IOPS SSD (io2) volumes, in TiB", 20.0),
        ("ebs", "IOPS for Provisioned IOPS SSD (io2) volumes", 100_000.0),
        ("ec2", "Running On-Demand Standard (A, C, D, H, I, M, R, T, Z) instances", 32.0),
    ] {
        objects.publish_limit(service, name, limit);
    }
    for (id, kind, gibibytes, iops) in [("data", "gp3", 500, 4_000), ("logs", "gp3", 24, 3_000), ("ledger", "io2", 1_000, 5_000)] {
        objects.stock(&format!("Volumes/{id}"), &json!({ "volumeType": kind, "size": gibibytes, "iops": iops }));
    }
    objects.stock("Volumes/copied", &json!({ "size": 900, "multiAvailabilityZoneConfiguration": { "configurationType": "multi-az-1" } }));
    objects.stock("VolumesModifications/ledger", &json!({ "originalSize": 100, "originalVolumeType": "io2" }));
    objects.stock("Subnets/subnet-1", &json!({ "availabilityZone": "eu-central-1b", "availabilityZoneId": "euc1-az3" }));
    for (zone, slots) in [("euc1-az2", 2), ("euc1-az3", 3)] {
        let reservation = json!({ "instanceType": "m7i.large", "availabilityZoneId": zone, "totalInstanceCount": slots, "availableInstanceCount": slots });
        objects.stock(&format!("CapacityReservations/{zone}"), &reservation);
    }
    objects.stock("InstanceTypes/m7i.large", &json!({}));
    objects.publish("Images", &json!({ "rootDeviceName": "/dev/xvda", "blockDeviceMapping": { "item": [{ "deviceName": "/dev/xvda", "ebs": { "volumeSize": 8 } }] } }));
    objects.stock("Images/ami-linux", &json!({}));
    objects.stock("Images/ami-rhel", &json!({ "usageOperation": "RunInstances:0010", "platformDetails": "Red Hat Enterprise Linux" }));
    objects.stock("Images/ami-sold", &json!({ "productCodes": { "item": [{ "productCode": "1x2y", "type": "marketplace" }] } }));
}

fn list_azure(objects: &mut Objects) {
    let stored: [(&str, &str, &str, &[(f64, f64)]); 15] = [
        ("Premium SSD Managed Disks", "P6 LRS Disk", "1/Month", &[(0.0, 11.2272)]),
        ("Premium SSD Managed Disks", "P6 ZRS Disk", "1/Month", &[(0.0, 16.8408)]),
        ("Premium SSD Managed Disks", "P10 LRS Disk", "1/Month", &[(0.0, 21.68)]),
        ("Premium SSD Managed Disks", "P10 LRS Disk Mount", "1/Month", &[(0.0, 1.183)]),
        ("Premium Page Blob", "P10 LRS Disk", "1/Month", &[(0.0, 21.68)]),
        ("Standard HDD Managed Disks", "S4 LRS Disk", "1/Month", &[(0.0, 1.536)]),
        ("Standard HDD Managed Disks", "S4 LRS Disk Operations", "10K", &[(0.0, 0.0005)]),
        ("Standard SSD Managed Disks", "E80 ZRS Disk", "1/Month", &[(0.0, 3686.4)]),
        ("Azure Premium SSD v2", "Premium LRS Provisioned Capacity", "1 GiB/Hour", &[(0.0, 0.000_13)]),
        ("Azure Premium SSD v2", "Premium LRS Provisioned IOPS", "1/Hour", &[(0.0, 0.0), (3_000.0, 0.000_008)]),
        ("Azure Premium SSD v2", "Premium LRS Provisioned Throughput (MBps)", "1/Hour", &[(0.0, 0.0), (125.0, 0.000_065)]),
        ("Ultra Disks", "Ultra LRS Provisioned Capacity", "1 GiB/Hour", &[(0.0, 0.000_213)]),
        ("Ultra Disks", "Ultra LRS Provisioned IOPS", "1/Hour", &[(0.0, 0.000_088)]),
        ("Premium SSD Managed Disks", "ZRS Snapshots", "1 GB/Month", &[(0.0, 0.145)]),
        ("Standard HDD Managed Disks", "ZRS Snapshots", "1 GB/Month", &[(0.0, 0.05)]),
    ];
    for (product, meter, unit, tiers) in stored {
        objects.publish_meter(&json!({ "serviceName": "Storage", "armRegionName": "westeurope", "productName": product, "meterName": meter }), unit, tiers);
    }
    for (product, kind, price) in [("IP Addresses", "Standard", 0.005), ("IP Addresses", "Basic", 0.0036), ("Public IP Prefix", "Standard", 0.006)] {
        let meter = json!({ "serviceName": "Virtual Network", "armRegionName": "westeurope", "productName": product, "meterName": format!("{kind} IPv4 Static Public IP") });
        objects.publish_meter(&meter, "1 Hour", &[(0.0, price)]);
    }
    for (sold, price) in [("D2s v6", 0.115), ("D2s v6 Spot", 0.0213)] {
        let meter = json!({ "serviceName": "Virtual Machines", "armRegionName": "westeurope", "productName": "Dsv6 Series", "meterName": sold, "armSkuName": "Standard_D2s_v6" });
        objects.publish_meter(&meter, "1 Hour", &[(0.0, price)]);
    }
    let disks = [
        ("Standard_LRS", "S4", "Standard", 0, 32),
        ("Premium_LRS", "P6", "Premium", 32, 64),
        ("Premium_LRS", "P10", "Premium", 64, 128),
        ("StandardSSD_ZRS", "E80", "Standard", 16_384, 32_767),
        ("PremiumV2_LRS", "P", "Premium", 1, 65_536),
        ("UltraSSD_LRS", "U", "Ultra", 4, 65_536),
    ];
    let compute = "subscriptions/prod/providers/microsoft.compute";
    for (name, size, tier, least, most) in disks {
        let limits = [("MinSizeGiB", least), ("MaxSizeGiB", most)].map(|(limit, value)| json!({ "name": limit, "value": value.to_string() }));
        objects.stock(&format!("{compute}/skus/{size}"), &json!({ "resourceType": "disks", "name": name, "size": size, "tier": tier, "locationInfo": [{ "zones": ["1"] }], "capabilities": limits }));
    }
    for (size, has_premium) in [("Standard_D2s_v6", "True"), ("Standard_D2_v3", "False")] {
        let capabilities = [("PremiumIO", has_premium), ("vCPUs", "2")].map(|(name, value)| json!({ "name": name, "value": value }));
        objects.stock(&format!("{compute}/skus/{size}"), &json!({ "resourceType": "virtualMachines", "name": size, "family": "standardDsv6Family", "capabilities": capabilities }));
    }
    let names = [
        "virtualMachines",
        "cores",
        "standardDsv6Family",
        "StandardDiskCount",
        "PremiumDiskCount",
        "StandardSSDZRSDiskCount",
        "PremiumV2DiskCount",
        "PremiumV2DiskSizeInGB",
        "UltraSSDDiskCount",
        "ZRSSnapshotCount",
    ];
    let usage = |name: &str, used: usize| json!({ "name": { "value": name }, "currentValue": used });
    for (used, name) in (1..).zip(names) {
        objects.stock(&format!("{compute}/locations/westeurope/usages/{name}"), &usage(name, used));
    }
    objects.stock(&format!("{compute}/locations/westus/usages/snapshots"), &usage("StandardSnapshotCount", 11));
    objects.stock("subscriptions/prod/providers/microsoft.network/locations/westeurope/usages/addresses", &usage("StandardSkuPublicIpAddresses", 12));
    for (version, plan) in [("24.04.1", None), ("24.04.1-sold", Some(json!({ "publisher": "canonical", "name": "pro", "product": "ubuntu" })))] {
        let place = format!("{compute}/locations/westeurope/publishers/canonical/artifacttypes/vmimage/offers/ubuntu/skus/server/versions/{version}");
        objects.stock(&place, &json!({ "properties": { "plan": plan, "osDiskImage": { "operatingSystem": "Linux", "sizeInBytes": 32_213_303_808_u64 } } }));
    }
    let captured = json!({ "properties": { "storageProfile": { "osDisk": { "osType": "Linux", "diskSizeGB": 64, "storageAccountType": "StandardSSD_LRS" } } } });
    objects.stock("subscriptions/prod/resourcegroups/shop/providers/microsoft.compute/images/web", &captured);
}

fn list_digitalocean(objects: &mut Objects) {
    objects.publish_rate("volume-volumes", "1-SP-BLOCK-VOLUM", &[], "GIB_PER_HOUR", "0.00015", "0.10");
    objects.publish_rate("reserved-ips", "1-NW-0FLIP-00RES", &[], "ITEM_PER_HOUR", "0.00744", "5.00");
    for (slug, hourly, monthly, gpus) in [("s-1vcpu-1gb", 0.008_93, 6.0, None), ("gpu-h100x1-80gb", 4.41, 3_281.04, Some(json!({ "count": 1 })))] {
        let size = json!({ "slug": slug, "available": true, "regions": ["fra1"], "vcpus": 1, "memory": 1_024, "disk": 25, "gpu_info": gpus, "price_hourly": hourly, "price_monthly": monthly });
        objects.stock(&format!("sizes/{slug}"), &size);
    }
    let limits = [("droplet_count", 10), ("droplet_gpu_count", 4), ("volume_count", 10), ("volume_global_capacity_bytes", 100 * GIB), ("floating_ip_count", 3), ("floating_ip_reserved_ipv6_count", 5)];
    objects.publish("resource_limits", &json!({ "resource_limits": limits.map(|(resource, limit)| json!({ "resource": resource, "limit": limit.to_string() })) }));
    objects.stock("droplets/3", &json!({ "size_slug": "gpu-h100x1-80gb" }));
    objects.stock("volumes/logs", &json!({ "size_gigabytes": 20 }));
    let plain = ["droplets/1", "droplets/2", "volumes/data", "reserved_ips/203.0.113.1", "reserved_ips/203.0.113.2", "reserved_ips/203.0.113.3", "reserved_ipv6/2001:db8::1"];
    plain.into_iter().for_each(|place| objects.stock(place, &json!({})));
}

// --- [ORDERS]

fn disk(kind: Option<&str>, gibibytes: u64, [iops, throughput]: [u32; 2]) -> DiskOrder<'static> {
    let kind = kind.map(|name| DiskKind { name: name.to_owned(), iops: NonZero::new(iops), throughput: NonZero::new(throughput) });
    DiskOrder { bytes: NonZero::new(gibibytes << 30).unwrap_or(NonZero::<u64>::MIN), kind, .. }
}

fn ec2(image: &str, subnet: Option<&str>) -> MachineOrder { order("m7i.large", machines::aws::Launch { image: image.to_owned(), subnet: subnet.map(str::to_owned), public_ip: Some(false), .. }) }
fn droplet(size: &str) -> MachineOrder { order(size, machines::digitalocean::Launch { image: "debian-13-x64".to_owned(), .. }) }
fn ubuntu(version: &str) -> Image { Image::Marketplace { publisher: "canonical".to_owned(), offer: "ubuntu".to_owned(), sku: "server".to_owned(), version: version.to_owned() } }
fn captured() -> Image { Image::Id("/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Compute/images/web".to_owned()) }

fn virtual_machine(size: &str, image: Image, gibibytes: u64, kind: Option<&str>) -> MachineOrder {
    let boot = BootDisk { bytes: NonZero::new(gibibytes << 30), kind: kind.map(|name| DiskKind { name: name.to_owned(), .. }) };
    MachineOrder { boot, ..order(size, machines::azure::Launch { image, interface: Interface::New { public_ip: true }, .. }) }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::azure_disk_without_a_kind(Provider::Azure, Order::Disk(disk(None, 1, [0, 0])), ("1.536", Month), vec![(4, 50_000, 1)])]
#[case::azure_disk_of_a_whole_tier(Provider::Azure, Order::Disk(disk(Some("Premium_LRS"), 64, [0, 0])), ("11.2272", Month), vec![(5, 50_000, 1)])]
#[case::azure_disk_past_a_whole_tier(Provider::Azure, Order::Disk(disk(Some("premium_LRS"), 65, [0, 0])), ("21.68", Month), vec![(5, 50_000, 1)])]
#[case::azure_disk_of_the_last_tier(Provider::Azure, Order::Disk(disk(Some("StandardSSD_ZRS"), 32_767, [0, 0])), ("3686.4", Month), vec![(6, 50_000, 1)])]
#[case::azure_disk_past_the_last_tier(Provider::Azure, Order::Disk(disk(Some("StandardSSD_ZRS"), 32_768, [0, 0])))]
#[case::azure_disk_by_the_gibibyte(Provider::Azure, Order::Disk(disk(Some("PremiumV2_LRS"), 100, [0, 0])), ("0.013", Hour), vec![(7, 50_000, 1), (8, 50_000, 100)])]
#[case::azure_disk_with_iops_beyond_the_free_ones(Provider::Azure, Order::Disk(disk(Some("PremiumV2_LRS"), 100, [4_000, 0])), ("0.021", Hour), vec![(7, 50_000, 1), (8, 50_000, 100)])]
#[case::azure_disk_whose_rates_the_order_leaves_out(Provider::Azure, Order::Disk(disk(Some("UltraSSD_LRS"), 100, [0, 0])), _, vec![(9, 50_000, 1)])]
#[case::azure_snapshot_in_every_zone(Provider::Azure, Order::Snapshot, ("0.05", Month), vec![(10, 50_000, 1)])]
#[case::azure_snapshot_in_a_region_without_zones(Provider::Azure, Order::Snapshot, _, vec![(11, 50_000, 1)], "westus")]
#[case::ebs_volume_with_rates_beyond_the_free_ones(Provider::Aws, Order::Disk(disk(Some("gp3"), 100, [4_000, 250])), ("21.47", Month), vec![(524, 51_712, 100)])]
#[case::ebs_volume_with_iops_of_two_tiers(Provider::Aws, Order::Disk(disk(Some("io2"), 100, [40_000, 0])), ("2947.7", Month), vec![(1_000, 20_480, 100), (5_000, 100_000, 40_000)])]
#[case::ebs_volume_whose_iops_the_order_leaves_out(Provider::Aws, Order::Disk(disk(Some("io2"), 100, [0, 0])), _, vec![(1_000, 20_480, 100)])]
#[case::ebs_volume_billed_for_the_data_it_stores(Provider::Aws, Order::Disk(disk(Some("gp3a"), 100, [0, 0])), _, vec![(0, 51_200, 100)])]
#[case::ebs_volume_that_grows(Provider::Aws, Order::Disk(DiskOrder { current: SMALLER, ..disk(Some("io2"), 10, [8_000, 0]) }), ("625.49", Month), vec![(1_000, 20_480, 6), (100, 20_480, 4)])]
#[case::google_disk_by_its_size(Provider::Google, Order::Disk(disk(Some("pd-ssd"), 10, [0, 0])), ("1.7", Month), vec![(70, 500, 10)])]
#[case::google_disk_with_a_rate_of_its_own(
    Provider::Google,
    Order::Disk(disk(Some("hyperdisk-balanced"), 10, [4_000, 0])),
    ("7.4", Month),
    vec![(100, 500, 10), (6_000, 160_000, 1_000), (150, 2_000, 15)]
)]
#[case::google_disk_whose_iops_the_order_leaves_out(Provider::Google, Order::Disk(disk(Some("pd-extreme"), 10, [0, 0])), _, vec![(70, 500, 10)])]
#[case::google_disk_copied_to_a_second_zone(
    Provider::Google,
    Order::Disk(disk(Some("hyperdisk-balanced-high-availability"), 10, [0, 0])),
    _,
    vec![(100, 500, 20), (6_000, 160_000, 60), (150, 2_000, 15)]
)]
#[case::google_disk_that_grows_in_two_zones(Provider::Google, Order::Disk(DiskOrder { current: SMALLER, ..disk(None, 10, [0, 0]) }), _, vec![(50, 500, 12)])]
#[case::google_reserved_address(Provider::Google, Order::Address(AddressFamily::Ipv4), ("0.01", Hour), vec![(3, 8, 1)])]
#[case::google_range(Provider::Google, Order::Address(AddressFamily::Ipv6(None)), ("0", Hour), vec![(4, 8, 1)])]
#[case::digitalocean_volume_below_its_monthly_cap(Provider::Digitalocean, Order::Disk(disk(None, 50, [0, 0])), ("0.0075", Hour), vec![(2, 10, 1), (30 * GIB, 100 * GIB, 50 * GIB)])]
#[case::digitalocean_volume_that_grows(Provider::Digitalocean, Order::Disk(DiskOrder { current: SMALLER, ..disk(None, 10, [0, 0]) }), ("0.0015", Hour), vec![(30 * GIB, 100 * GIB, 6 * GIB)])]
#[case::digitalocean_address_of_a_droplet(Provider::Digitalocean, Order::PublicAddress, ("0", Hour), vec![])]
#[case::digitalocean_address_without_a_droplet(Provider::Digitalocean, Order::Address(AddressFamily::Ipv4), ("0.00744", Hour), vec![(3, 3, 1)])]
#[case::digitalocean_ipv6_address(Provider::Digitalocean, Order::Address(AddressFamily::Ipv6(None)), ("0", Hour), vec![(1, 5, 1)])]
fn an_order_costs_what_its_supplier_lists_and_takes_from_the_quotas_of_its_kind(
    #[case] provider: Provider,
    #[case] order: Order<'static>,
    #[case(opt)] price: Option<(&str, Period)>,
    #[case(opt)] quotas: Option<Vec<(u64, u64, u64)>>,
    #[case(opt)] region: Option<&str>,
) -> Outcome {
    online(list(provider), async |internet| {
        let account: Box<dyn Compute> = match region {
            Some(region) => Box::new(accounts::azure(None, Some(region))?),
            None => account(provider, internet).await?,
        };
        let answer = match account.quote(&order, TODAY).await {
            Ok(quote) => Ok(quote.read().await),
            Err(refused) => Err(refused),
        };
        assert_answer(answer, price, quotas)
    })
}

#[rstest]
#[case::ec2_in_the_zone_of_its_subnet(Provider::Aws, ec2("ami-linux", Some("subnet-1")), ("0.121793288", Hour), vec![(10, 32, 2), (524, 51_712, 8)], &[3])]
#[case::ec2_with_the_license_of_its_system(Provider::Aws, ec2("ami-rhel", Some("subnet-1")), ("0.150593288", Hour), vec![(10, 32, 2), (524, 51_712, 8)])]
#[case::ec2_with_software_of_a_seller(Provider::Aws, ec2("ami-sold", Some("subnet-1")), _, vec![(10, 32, 2), (524, 51_712, 8)], &[3])]
#[case::ec2_in_a_zone_that_aws_picks(Provider::Aws, ec2("ami-linux", None), ("0.121793288", Hour), vec![(10, 32, 2), (524, 51_712, 8)], &[], 1)]
#[case::azure_vm_with_the_address_of_its_launch(
    Provider::Azure,
    virtual_machine("Standard_D2s_v6", ubuntu("24.04.1"), 64, None),
    ("0.135379726", Hour),
    vec![(1, 50_000, 1), (2, 50_000, 2), (3, 50_000, 2), (5, 50_000, 1), (12, 50_000, 1)]
)]
#[case::azure_vm_with_software_of_a_seller(
    Provider::Azure,
    virtual_machine("Standard_D2s_v6", ubuntu("24.04.1-sold"), 64, Some("Premium_LRS")),
    _,
    vec![(1, 50_000, 1), (2, 50_000, 2), (3, 50_000, 2), (5, 50_000, 1), (12, 50_000, 1)]
)]
#[case::google_vm_with_free_slots_for_its_vcpus(
    Provider::Google,
    google::server("e2-standard-2"),
    ("0.072559365", Hour),
    vec![(1, 24, 1), (8, 32, 2), (2, 24, 2), (50, 500, 10), (2, 8, 1)],
    &[2, 2]
)]
#[case::google_vm_with_a_regional_quota_of_its_family(
    Provider::Google,
    google::server("m2-ultramem-208"),
    ("42.117483945", Hour),
    vec![(1, 24, 1), (8, 32, 208), (4, 416, 208), (50, 500, 10), (2, 8, 1)]
)]
#[case::google_vm_that_is_the_first_of_its_family(
    Provider::Google,
    google::server("c4d-standard-2"),
    ("0.099091397", Hour),
    vec![(1, 24, 1), (8, 32, 2), (0, 48, 2), (100, 500, 10), (6_000, 160_000, 60), (150, 2_000, 15), (2, 8, 1)]
)]
#[case::google_vm_of_a_family_with_the_default_limit(
    Provider::Google,
    google::server("m4-ultramem-224"),
    ("41.095410959", Hour),
    vec![(1, 24, 1), (8, 32, 224), (0, 12, 224), (100, 500, 10), (6_000, 160_000, 60), (150, 2_000, 15), (2, 8, 1)]
)]
#[case::google_tpu_with_a_quota_of_its_version(
    Provider::Google,
    google::server("ct5p-hightpu-4t"),
    _,
    vec![(1, 24, 1), (4, 16, 4), (100, 500, 10), (6_000, 160_000, 60), (150, 2_000, 15), (2, 8, 1)]
)]
#[case::google_custom_vm_with_cards(
    Provider::Google,
    google::server("g2-custom-24-98304"),
    _,
    vec![(1, 24, 1), (1, 4, 2), (0, 8, 2), (50, 500, 10), (2, 8, 1)]
)]
#[case::google_custom_vm_of_a_shape_the_zone_does_not_sell(Provider::Google, google::server("g2-custom-64-131072"))]
#[case::droplet_up_to_its_monthly_cap(Provider::Digitalocean, droplet("s-1vcpu-1gb"), ("6", Month), vec![(2, 10, 1)])]
#[case::droplet_with_a_gpu_and_a_cap_for_31_days(Provider::Digitalocean, droplet("gpu-h100x1-80gb"), ("3219.3", Month), vec![(1, 4, 1)])]
fn a_server_costs_what_comes_with_it_and_takes_from_the_quotas_of_its_family(
    #[case] provider: Provider,
    #[case] order: MachineOrder,
    #[case(opt)] price: Option<(&str, Period)>,
    #[case(opt)] quotas: Option<Vec<(u64, u64, u64)>>,
    #[case(default(&[]))] free_slots: &[u32],
    #[case(default(0))] gaps: usize,
) -> Outcome {
    online(list(provider), async |internet| {
        let offering = account(provider, internet).await?.offering(&order, TODAY).await;
        let limits = offering.as_ref().ok().map(|offering| &offering.limits);
        let reserved = limits.iter().flat_map(|limits| &limits.items).flat_map(|quota| &quota.reservations).map(|slots| slots.available).collect::<Vec<_>>();
        assert_eq!((reserved.as_slice(), limits.map_or(0, |limits| limits.gaps.len())), (free_slots, gaps), "a reservation holds resources, and no machine: {offering:?}");
        assert_answer(offering.map(|offering| (offering.offer.estimate, offering.limits)), price, quotas)
    })
}

#[rstest]
fn an_offering_says_what_it_could_not_read(#[values(Provider::Aws, Provider::Azure, Provider::Digitalocean, Provider::Google)] provider: Provider) -> Outcome {
    let order = match provider {
        Provider::Aws => ec2("ami-linux", Some("subnet-1")),
        Provider::Azure => virtual_machine("Standard_D2s_v6", ubuntu("24.04.1-sold"), 64, Some("Premium_LRS")),
        Provider::Google => google::server("e2-standard-2"),
        _ => droplet("s-1vcpu-1gb"),
    };
    online(list(provider), async |internet| {
        let read = async || Outcome::Ok(account(provider, internet).await?.offering(&order, TODAY).await?);
        let whole = read().await?;
        let reading = internet.sweep(async |line| {
            if let Ok(Offering { offer, limits }) = line.during(read()).await {
                let is_said = !(offer.estimate.is_read() && offer.gaps.is_empty() && limits.is_read());
                assert!(is_said || (&offer, &limits) == (&whole.offer, &whole.limits), "{line} goes unsaid: {offer}, {limits}");
            }
            Ok(())
        });
        reading.await
    })
}

#[rstest]
#[case::a_new_one_with_an_address(Interface::New { public_ip: true }, 1)]
#[case::a_new_one_without(Interface::New { public_ip: false }, 0)]
#[case::one_that_exists(Interface::Existing("front".to_owned()), 0)]
fn an_azure_server_pays_for_the_public_address_that_its_interface_brings(#[case] interface: Interface, #[case] want: usize) -> Outcome {
    online(list(Provider::Azure), async |_| {
        let launched = azure()?.launch_orders(&order("Standard_D2s_v6", machines::azure::Launch { image: captured(), interface, .. })).await;
        assert_eq!(launched.iter().filter(|ordered| matches!(ordered, Ok(Order::PublicAddress))).count(), want, "{launched:?}");
        Ok(())
    })
}

#[rstest]
#[case::by_the_size_of_the_machine(virtual_machine("Standard_D2s_v6", ubuntu("24.04.1"), 0, None), (30, "Premium_LRS"))]
#[case::by_the_image_it_was_captured_in(virtual_machine("Standard_D2s_v6", captured(), 0, None), (64, "StandardSSD_LRS"))]
#[case::by_the_order(virtual_machine("Standard_D2s_v6", captured(), 0, Some("Premium_ZRS")), (64, "Premium_ZRS"))]
#[case::of_a_size_for_which_azure_states_none(virtual_machine("Standard_D2_v3", ubuntu("24.04.1"), 0, None))]
fn an_azure_boot_disk_has_the_kind_and_size_azure_gives_it(#[case] order: MachineOrder, #[case(opt)] want: Option<(u64, &str)>) -> Outcome {
    online(list(Provider::Azure), async |_| {
        let launched = azure()?.launch_orders(&order).await;
        let disk = match launched.as_slice() {
            [Ok(Order::Disk(DiskOrder { bytes, kind: Some(kind), .. })), ..] => Some((bytes.get() >> 30, kind.name.as_str())),
            [Err(error), ..] if matches!(error.refusal(), Some(Refusal::Unsupported(_))) => None,
            _ => return Err(format!("the launch orders {launched:?}").into()),
        };
        assert_eq!(disk, want, "{order:?}");
        Ok(())
    })
}
