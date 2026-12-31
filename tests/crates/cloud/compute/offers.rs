use core::assert_matches;
use core::num::NonZero;

use jiff::Timestamp;
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::json;
use zirbana_accounts::{Provider, Refusal};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, online};
use zirbana_compute::addresses::AddressFamily;
use zirbana_compute::hardware::DiskKind;
use zirbana_compute::machines::{self, BootDisk, Launch, Size};
use zirbana_compute::offers::{Catalog, DiskOrder, MachineOrder, Order};
use zirbana_costs::rates::Period::{self, Hour, Month};
use zirbana_costs::rates::{Currency, Rate};

use crate::accounts::{account, azure};

// --- [MODULES] -------------------------------------------------------------------------

mod google;

// --- [FIXTURES] ------------------------------------------------------------------------

const TODAY: Timestamp = Timestamp::constant(1_798_070_400, 0);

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
    objects.stock("InstanceTypes", "InstanceTypes/m7i.large", &json!({ "instanceType": "m7i.large" }));
    objects.stock("Images", "Images/ami-linux", &json!({ "imageId": "ami-linux" }));
    objects.stock("Images", "Images/ami-rhel", &json!({ "imageId": "ami-rhel", "usageOperation": "RunInstances:0010" }));
    objects.stock("Images", "Images/ami-sold", &json!({ "imageId": "ami-sold", "productCodes": { "item": [{ "productCode": "1x2y", "type": "marketplace" }] } }));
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
        ("Premium SSD Managed Disks", "LRS Snapshots", "1 GB/Month", &[(0.0, 0.145)]),
        ("Standard HDD Managed Disks", "LRS Snapshots", "1 GB/Month", &[(0.0, 0.05)]),
    ];
    let addresses = [("IP Addresses", "Standard", 0.005), ("IP Addresses", "Basic", 0.0036), ("Public IP Prefix", "Standard", 0.006)];
    for (product, meter, unit, tiers) in stored {
        objects.publish_meter(&json!({ "serviceName": "Storage", "armRegionName": "westeurope", "productName": product, "meterName": meter }), unit, tiers);
    }
    for (product, kind, price) in addresses {
        let meter = json!({ "serviceName": "Virtual Network", "armRegionName": "westeurope", "productName": product, "meterName": format!("{kind} IPv4 Static Public IP") });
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
    let skus = "subscriptions/prod/providers/microsoft.compute/skus";
    for (name, size, tier, least, most) in disks {
        let limits = [("MinSizeGiB", least), ("MaxSizeGiB", most)].map(|(limit, value)| json!({ "name": limit, "value": value.to_string() }));
        let sku =
            json!({ "resourceType": "disks", "name": name, "size": size, "tier": tier, "locationInfo": [{ "location": "westeurope", "zones": ["1"] }], "capabilities": limits, "restrictions": [] });
        objects.stock("skus", &format!("{skus}/{size}"), &sku);
    }
    for (size, has_premium) in [("Standard_D2s_v6", "True"), ("Standard_D2_v3", "False")] {
        objects.stock("skus", &format!("{skus}/{size}"), &json!({ "resourceType": "virtualMachines", "name": size, "capabilities": [{ "name": "PremiumIO", "value": has_premium }] }));
    }
    let ubuntu = "subscriptions/prod/providers/microsoft.compute/locations/westeurope/publishers/canonical/artifacttypes/vmimage/offers/ubuntu/skus/server/versions/24.04.1";
    objects.stock("versions", ubuntu, &json!({ "name": "24.04.1", "properties": { "osDiskImage": { "operatingSystem": "Linux", "sizeInBytes": 32_213_303_808_u64 } } }));
    let captured = json!({ "properties": { "storageProfile": { "osDisk": { "osType": "Linux", "diskSizeGB": 64, "storageAccountType": "StandardSSD_LRS" } } } });
    objects.stock("images", "subscriptions/prod/resourcegroups/shop/providers/microsoft.compute/images/web", &captured);
}

fn list_digitalocean(objects: &mut Objects) {
    objects.publish_rate("volume-volumes", "1-SP-BLOCK-VOLUM", &[], "GIB_PER_HOUR", "0.00015", "0.10");
    objects.publish_rate("reserved-ips", "1-NW-0FLIP-00RES", &[], "ITEM_PER_HOUR", "0.00744", "5.00");
    for (slug, hourly, monthly) in [("s-1vcpu-1gb", 0.008_93, 6.0), ("s5-8vcpu-16gb-30gb", 0.195_3, 142.57), ("gpu-h100x1-80gb", 4.41, 3_281.04)] {
        let size = json!({ "slug": slug, "available": true, "regions": ["fra1"], "vcpus": 1, "memory": 1_024, "disk": 25, "price_hourly": hourly, "price_monthly": monthly });
        objects.stock("sizes", &format!("sizes/{slug}"), &size);
    }
}

fn disk(kind: Option<&str>, gibibytes: u64, [iops, throughput]: [u32; 2]) -> Order<'static> {
    let kind = kind.map(|name| DiskKind { name: name.to_owned(), iops: NonZero::new(iops), throughput: NonZero::new(throughput) });
    Order::Disk(DiskOrder { bytes: NonZero::new(gibibytes << 30).unwrap_or(NonZero::<u64>::MIN), kind, .. })
}

fn ubuntu() -> machines::azure::Image { machines::azure::Image::Marketplace { publisher: "canonical".to_owned(), offer: "ubuntu".to_owned(), sku: "server".to_owned(), version: "24.04.1".to_owned() } }

fn captured() -> machines::azure::Image { machines::azure::Image::Id("/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Compute/images/web".to_owned()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::azure_disk_ordered_without_a_kind(Provider::Azure, disk(None, 1, [0, 0]), Some(("1.536", Month)))]
#[case::azure_disk_of_a_whole_tier(Provider::Azure, disk(Some("Premium_LRS"), 64, [0, 0]), Some(("11.2272", Month)))]
#[case::azure_disk_past_a_whole_tier(Provider::Azure, disk(Some("premium_LRS"), 65, [0, 0]), Some(("21.68", Month)))]
#[case::azure_disk_of_the_last_tier(Provider::Azure, disk(Some("StandardSSD_ZRS"), 32_767, [0, 0]), Some(("3686.4", Month)))]
#[case::azure_disk_by_the_gibibyte(Provider::Azure, disk(Some("PremiumV2_LRS"), 100, [0, 0]), Some(("0.013", Hour)))]
#[case::azure_disk_with_iops_beyond_the_free_ones(Provider::Azure, disk(Some("PremiumV2_LRS"), 100, [4_000, 0]), Some(("0.021", Hour)))]
#[case::azure_disk_whose_rates_the_order_leaves_out(Provider::Azure, disk(Some("UltraSSD_LRS"), 100, [0, 0]), None)]
#[case::azure_snapshot_of_ten_gibibytes(Provider::Azure, Order::Snapshot, Some(("0.5", Month)))]
#[case::azure_address_of_a_server(Provider::Azure, Order::PublicAddress, Some(("0.005", Hour)))]
#[case::azure_reserved_address(Provider::Azure, Order::Address(AddressFamily::Ipv4), Some(("0.005", Hour)))]
#[case::ebs_volume_by_its_size(Provider::Aws, disk(Some("gp3"), 100, [0, 0]), Some(("9.52", Month)))]
#[case::ebs_volume_with_rates_beyond_the_free_ones(Provider::Aws, disk(Some("gp3"), 100, [4_000, 250]), Some(("21.47", Month)))]
#[case::ebs_volume_with_iops_of_two_tiers(Provider::Aws, disk(Some("io2"), 100, [40_000, 0]), Some(("2947.7", Month)))]
#[case::ebs_volume_whose_iops_the_order_leaves_out(Provider::Aws, disk(Some("io2"), 100, [0, 0]), None)]
#[case::ebs_volume_billed_for_the_data_it_stores(Provider::Aws, disk(Some("gp3a"), 100, [0, 0]), None)]
#[case::google_disk_by_its_size(Provider::Google, disk(Some("pd-ssd"), 10, [0, 0]), Some(("1.7", Month)))]
#[case::google_disk_with_the_rates_its_size_gives(Provider::Google, disk(Some("hyperdisk-balanced"), 10, [0, 0]), Some(("1.76", Month)))]
#[case::google_disk_whose_iops_the_order_leaves_out(Provider::Google, disk(Some("pd-extreme"), 10, [0, 0]), None)]
#[case::digitalocean_volume_below_its_monthly_cap(Provider::Digitalocean, disk(None, 50, [0, 0]), Some(("0.0075", Hour)))]
#[case::digitalocean_address_of_a_droplet(Provider::Digitalocean, Order::PublicAddress, Some(("0", Hour)))]
#[case::digitalocean_address_without_a_droplet(Provider::Digitalocean, Order::Address(AddressFamily::Ipv4), Some(("0.00744", Hour)))]
fn an_order_costs_what_the_list_of_its_supplier_says(#[case] provider: Provider, #[case] order: Order<'static>, #[case] want: Option<(&str, Period)>) -> Outcome {
    online(list(provider), async |internet| {
        let estimate = account(provider, internet).await?.estimate(&order, TODAY).await?.of_bytes(const { NonZero::new(10 << 30).unwrap() });
        let want = want.map(|(amount, period)| Outcome::Ok(Rate::new(amount.parse()?, Currency::USD, period)?)).transpose()?;
        let hourly = |rate: Rate| (rate.currency(), rate.hourly());
        assert_eq!(estimate.rate().ok().map(hourly), want.map(hourly), "{order}: {estimate}");
        Ok(())
    })
}

#[rstest]
#[case::past_the_last_tier("StandardSSD_ZRS", 32_768)]
#[case::kind_the_region_does_not_sell("Premium_ZRS", 64)]
fn an_azure_disk_the_region_does_not_sell_is_refused(#[case] kind: &str, #[case] gibibytes: u64) -> Outcome {
    online(list(Provider::Azure), async |_| {
        let refused = azure()?.estimate(&disk(Some(kind), gibibytes, [0, 0]), TODAY).await.map_err(|error| error.refusal());
        assert_matches!(refused, Err(Some(Refusal::Unsupported(_))), "{gibibytes} GiB of {kind}");
        Ok(())
    })
}

#[rstest]
#[case::ec2_without_a_license(Provider::Aws, "m7i.large", Some("ami-linux"), Hour, Some("0.12075"))]
#[case::ec2_with_the_license_of_its_system(Provider::Aws, "m7i.large", Some("ami-rhel"), Hour, Some("0.14955"))]
#[case::ec2_with_software_of_a_seller(Provider::Aws, "m7i.large", Some("ami-sold"), Hour, None)]
#[case::droplet_up_to_its_monthly_cap(Provider::Digitalocean, "s-1vcpu-1gb", None, Month, Some("6"))]
#[case::droplet_priced_for_730_hours(Provider::Digitalocean, "s5-8vcpu-16gb-30gb", None, Month, Some("142.569"))]
#[case::droplet_with_a_cap_for_31_days(Provider::Digitalocean, "gpu-h100x1-80gb", None, Month, Some("3219.3"))]
fn a_server_costs_what_its_size_and_its_image_are_billed_as(
    #[case] provider: Provider,
    #[case] size: &str,
    #[case] image: Option<&str>,
    #[case] period: Period,
    #[case] want: Option<&str>,
) -> Outcome {
    let launch = image.map(|image| machines::aws::Launch { image: image.to_owned(), subnet: None, security_groups: Vec::new(), ssh_key: None, public_ip: None });
    let (size, launch) = (Size::Named(size.to_owned()), launch.as_ref().map(|launch| launch as &dyn Launch));
    online(list(provider), async |internet| {
        let estimate = account(provider, internet).await?.offer(&MachineOrder { size: &size, launch, .. }, TODAY).await?.estimate;
        assert_eq!(estimate.rate().ok().map(|rate| rate.over(period)), want.map(str::parse::<Decimal>).transpose()?, "{size}: {estimate}");
        Ok(())
    })
}

#[rstest]
#[case::by_the_size_of_the_machine("Standard_D2s_v6", ubuntu(), None, Some((30, "Premium_LRS")))]
#[case::by_the_image_it_was_captured_in("Standard_D2s_v6", captured(), None, Some((64, "StandardSSD_LRS")))]
#[case::by_the_order("Standard_D2s_v6", captured(), Some("Premium_ZRS"), Some((64, "Premium_ZRS")))]
#[case::of_a_size_for_which_azure_states_none("Standard_D2_v3", ubuntu(), None, None)]
fn an_azure_boot_disk_has_the_kind_and_size_azure_gives_it(#[case] size: &str, #[case] image: machines::azure::Image, #[case] kind: Option<&str>, #[case] want: Option<(u64, &str)>) -> Outcome {
    online(list(Provider::Azure), async |_| {
        let (size, launch) = (Size::Named(size.to_owned()), machines::azure::Launch { image, network_interface: None, private: true, security: None });
        let kind = kind.map(|name| DiskKind { name: name.to_owned(), .. });
        let order = MachineOrder { size: &size, boot: BootDisk { bytes: None, kind: kind.as_ref() }, launch: Some(&launch), .. };
        let launched = azure()?.launch_orders(&order).await;
        let disk = match launched.as_slice() {
            [Ok(Order::Disk(DiskOrder { bytes, kind: Some(kind), .. }))] => Some((bytes.get() >> 30, kind.name.as_str())),
            [Err(error)] if matches!(error.refusal(), Some(Refusal::Unsupported(_))) => None,
            _ => return Err(format!("a private {size} launched {launched:?}").into()),
        };
        assert_eq!(disk, want, "{size}");
        Ok(())
    })
}
