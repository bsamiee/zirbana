use core::num::NonZero;

use rstest::rstest;
use serde_json::{Value, json};
use zirbana_accounts::{Condition, Observation, Provider};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, Suppliers, online};
use zirbana_costs::Partial;
use zirbana_costs::prices::{Charge, Price};
use zirbana_costs::rates::{Cost, Period};
use zirbana_volumes::Throughput;
use zirbana_volumes::filesystems::{Redundancy, Request, SharedFilesystem, Tls};
use zirbana_volumes::offers::Order;

use self::Asked::{Filesystem, MountTarget, Snapshot};
use super::{account, aws, azure, gibibytes, rate};

// --- [VALUES] --------------------------------------------------------------------------

const DAY: &str = "2026-12-24T00:00:00Z";

const REGIONAL: Request<'static> = Request { redundancy: Redundancy::Regional, .. };
const ZONAL: Request<'static> = Request { redundancy: Redundancy::Zonal, .. };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Asked {
    Filesystem(Request<'static>),
    MountTarget(Option<&'static str>),
    Snapshot,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn monthly(estimate: &Partial<Price>) -> Option<String> {
    let [fixed] = estimate.fixed().ok()?.try_into().ok()?;
    Some(Cost::over(fixed, Period::Month).round_dp(6).normalize().to_string())
}

fn by_use(estimate: &Partial<Price>) -> Vec<String> {
    let metered = estimate.items.iter().filter_map(|price| if let Charge::Metered { price } = &price.charge { price.tiers.first() } else { None });
    metered.map(|tier| tier.amount.normalize().to_string()).collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

const fn filesystem(redundancy: Redundancy) -> SharedFilesystem { SharedFilesystem { redundancy: Some(redundancy), tls: Tls::Required, export: None, created_at: None, .. } }
fn sized(capacity: u64, redundancy: Redundancy) -> SharedFilesystem { SharedFilesystem { capacity: gibibytes(capacity), ..filesystem(redundancy) } }
const fn zonal(capacity: u64) -> Request<'static> { Request { capacity: gibibytes(capacity), ..ZONAL } }

fn aws_lists(objects: &mut Objects) {
    aws::filesystems(objects);
    for (class, access, unit, price) in [
        ("General Purpose", "", "GB-Mo", "0.3600000000"),
        ("One Zone-General Purpose", "", "GB-Mo", "0.1920000000"),
        ("Infrequent Access", "", "GB-Mo", "0.0266000000"),
        ("Infrequent Access", "Read", "GB", "0.0120000000"),
        ("EFS Storage", "Read", "GB", "0.0400000000"),
        ("EFS Storage", "Write", "GB", "0.0700000000"),
    ] {
        objects.publish_product("AmazonEFS", &json!({ "regionCode": "eu-central-1", "storageClass": class, "accessType": access }), unit, &[(0, price)]);
    }
    for (class, price) in [("Included", "0.0000000000"), ("Provisioned", "7.2000000000")] {
        objects.publish_product("AmazonEFS", &json!({ "regionCode": "eu-central-1", "throughputClass": class }), "MiBps-Mo", &[(0, price)]);
    }
    for (storage, vault, price) in [("Warm", "BackupVault", "0.0600000000"), ("Warm", "LAGVault", "0.0690000000"), ("Cold", "BackupVault", "0.0120000000")] {
        let attributes = json!({ "regionCode": "eu-central-1", "backup_service": "EFS", "operation": "Storage", "storagetype": storage, "vaulttype": vault });
        objects.publish_product("AWSBackup", &attributes, "GB-month", &[(0, price)]);
    }
    for (kind, to, price) in [("IntraRegion", "eu-central-1", "0.0100000000"), ("IntraRegion-xAZ-Out", "eu-central-1", "0.0000000000"), ("InterRegion Outbound", "eu-west-1", "0.0200000000")] {
        objects.publish_product("AWSDataTransfer", &json!({ "transferType": kind, "fromRegionCode": "eu-central-1", "toRegionCode": to }), "GB", &[(0, price)]);
    }
    for (name, limit) in [("File systems per account", 1_000.0), ("Mount targets per Availability Zone", 1.0), ("Mount targets per VPC", 1_400.0), ("Provisioned throughput", 1_024.0)] {
        objects.publish_limit("elasticfilesystem", name, limit);
    }
}

fn google_lists(objects: &mut Objects) {
    let meters: [(&str, &str, &[(u32, u64)]); 9] = [
        ("Filestore Capacity Basic SSD (Premium) Iowa/South Carolina/Oregon", "GiBy.mo", &[(0, 300_000_000)]),
        ("Filestore Capacity Regional and Enterprise Oregon", "GiBy.mo", &[(0, 450_000_000)]),
        ("Filestore Capacity Zonal and High Scale Oregon", "GiBy.mo", &[(0, 250_000_000), (10_240, 225_000_000)]),
        ("Filestore Instance Capacity Regional Oregon", "GiBy.mo", &[(0, 210_000_000)]),
        ("Filestore Instance Capacity Zonal Oregon", "GiBy.mo", &[(0, 120_000_000)]),
        ("Filestore Instance Count Regional Oregon", "mo", &[(0, 40_000_000_000)]),
        ("Filestore Instance Count Zonal Oregon", "mo", &[(0, 20_000_000_000)]),
        ("Filestore Instance IOPS Zonal Oregon", "mo", &[(0, 14_500_000)]),
        ("Filestore Volume Active Capacity Regional Oregon", "GiBy.mo", &[(0, 300_000_000)]),
    ];
    meters.into_iter().for_each(|(name, unit, tiers)| objects.publish_sku("D97E-AB26-5D95", "us-west1", name, unit, tiers));
    objects.publish_sku("6F81-5844-456A", "us-west1", "Network Inter Zone Data Transfer Out", "GiBy", &[(0, 10_000_000)]);
    for (location, tier, capacity) in [("us-west1-a", "ZONAL", "1024"), ("us-west1", "REGIONAL", "2048"), ("us-west1-b", "BASIC_SSD", "2560"), ("us-central1", "ENTERPRISE", "4096")] {
        let name = format!("projects/shop/locations/{location}/instances/{}", tier.to_ascii_lowercase().replace('_', "-"));
        let shares = json!([{ "name": "share", "capacityGb": capacity }]);
        objects.stock(&format!("v1/{name}"), &json!({ "name": name, "state": "READY", "tier": tier, "protocol": "NFS_V4_1", "fileShares": shares }));
    }
    let limits: [(&str, &[(&str, &str)]); 3] = [
        ("EnterpriseStorageGibPerRegion", &[("us-central1", "8192"), ("us-west1", "4096")]),
        ("HighScaleSSDStorageGibPerRegion", &[("us-west1", "0")]),
        ("PremiumStorageGbPerRegion", &[("us-west1", "-1")]),
    ];
    limits.into_iter().for_each(|(quota, limits)| objects.publish_quota("shop", "file.googleapis.com", quota, limits));
}

fn azure_lists(objects: &mut Objects) {
    azure::shares(objects);
    let files = json!({ "serviceName": "Storage", "armRegionName": "westus", "productName": "Azure Files Provisioned v2" });
    let link = json!({ "serviceName": "Virtual Network", "armRegionName": "Global", "productName": "Virtual Network Private Link" });
    let traffic = &[(0.0, 0.01), (1_000_000.0, 0.006), (5_000_000.0, 0.004)];
    let meters: [(_, _, _, &[(f64, f64)]); 12] = [
        (&files, "SSD LRS Provisioned Storage", "1 GiB/Hour", &[(0.0, 0.000_178)]),
        (&files, "SSD LRS Provisioned IOPS", "1/Hour", &[(0.0, 0.000_048)]),
        (&files, "SSD LRS Provisioned IOPS Free", "1/Hour", &[(0.0, 0.0)]),
        (&files, "SSD LRS Provisioned Throughput MiBPS", "1/Hour", &[(0.0, 0.000_07)]),
        (&files, "SSD LRS Provisioned Throughput MiBPS Free", "1/Hour", &[(0.0, 0.0)]),
        (&files, "SSD LRS Overflow Snapshot Usage", "1 GiB/Hour", &[(0.0, 0.000_178)]),
        (&files, "SSD LRS Soft-Deleted Usage", "1 GiB/Hour", &[(0.0, 0.000_178)]),
        (&files, "HDD LRS Provisioned Storage", "1 GiB/Hour", &[(0.0, 0.000_013)]),
        (&link, "Standard Private Endpoint", "1 Hour", &[(0.0, 0.01)]),
        (&link, "Standard Service Endpoint Virtual Network", "1 Hour", &[(0.0, 0.1)]),
        (&link, "Standard Data Processed - Ingress", "1 GB", traffic),
        (&link, "Standard Data Processed - Egress", "1 GB", traffic),
    ];
    for (product, meter, unit, tiers) in meters {
        let fields = product.as_object().into_iter().flatten().map(|(name, value)| (name.clone(), value.clone()));
        let named = fields.chain([("meterName".to_owned(), json!(meter))]).collect::<Value>();
        objects.publish_meter(&named, unit, tiers);
    }
    let limits = json!({
        "maxFileShares": 1_000, "maxFileShareSnapshots": 200, "maxFileSharePrivateEndpointConnections": 3, "maxProvisionedStorageGiB": 262_144,
        "minProvisionedIOPerSec": 3_000, "maxProvisionedIOPerSec": 102_400, "minProvisionedThroughputMiBPerSec": 100, "maxProvisionedThroughputMiBPerSec": 10_340,
    });
    objects.publish("getLimits", &json!({ "properties": { "limits": limits } }));
    objects.publish("getUsageData", &json!({ "properties": { "liveShares": { "fileShareCount": 25 } } }));
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::efs_beyond_the_throughput_of_a_filesystem(
    Provider::Aws,
    Filesystem(Request { throughput: rate(5_000), ..REGIONAL }),
    "36000",
    &["0.36"],
    &[("File systems per account", 1, 1_000, 1), ("Provisioned throughput", 0, 1_024, 5_000)]
)]
#[case::efs_in_one_zone_with_the_backups_aws_turns_on(
    Provider::Aws,
    Filesystem(Request { throughput: Some(Throughput::Bursting), ..ZONAL }),
    _,
    &["0.192", "0.06"],
    &[("File systems per account", 1, 1_000, 1)]
)]
#[case::efs_in_one_zone_without_them(
    Provider::Aws,
    Filesystem(Request { throughput: Some(Throughput::Bursting), automatic_backups: Some(false), ..ZONAL }),
    _,
    &["0.192"],
    &[("File systems per account", 1, 1_000, 1)]
)]
#[case::efs_that_keeps_its_backups(
    Provider::Aws,
    Filesystem(Request { throughput: Some(Throughput::Elastic), ..REGIONAL }),
    _,
    &["0.36", "0.04", "0.07", "0.06"],
    &[],
    SharedFilesystem { automatic_backups: Some(true), ..filesystem(Redundancy::Regional) }
)]
#[case::zonal_filestore_with_iops(Provider::Google, Filesystem(Request { iops: NonZero::new(4_000), ..zonal(1_024) }), "200.88", &["0.01"], &[("EnterpriseStorageGibPerRegion", 3_072, 4_096, 1_024)])]
#[case::zonal_filestore_that_grows(Provider::Google, Filesystem(zonal(3_072)), _, &["0.25", "0.01"], &[("EnterpriseStorageGibPerRegion", 3_072, 4_096, 2_048)], sized(1_024, Redundancy::Zonal))]
#[case::zonal_filestore_of_the_larger_range(Provider::Google, Filesystem(zonal(10_240)), _, &["0.25", "0.01"], &[("HighScaleSSDStorageGibPerRegion", 0, 0, 10_240)])]
#[case::regional_filestore_that_shrinks(Provider::Google, Filesystem(Request { redundancy: Redundancy::Regional, ..zonal(1_024) }), "460.8", &["0.01"], &[], sized(2_048, Redundancy::Regional))]
#[case::filestore_of_a_named_tier_without_a_limit(Provider::Google, Filesystem(Request { tier: Some("BASIC_SSD"), ..zonal(2_560) }), "768", &["0.01"], &[])]
#[case::filestore_rate_that_falls_with_the_amount(
    Provider::Google,
    Filesystem(Request { tier: Some("HIGH_SCALE_SSD"), ..zonal(1_024) }),
    _,
    &["0.25", "0.01"],
    &[("HighScaleSSDStorageGibPerRegion", 0, 0, 1_024)]
)]
#[case::azure_share_as_azure_recommends(Provider::Azure, Filesystem(zonal(1_024)), "174.20282", &[], &[("maxFileShares", 25, 1_000, 1)])]
#[case::azure_share_with_the_performance_that_is_free(
    Provider::Azure,
    Filesystem(Request { iops: NonZero::new(3_000), throughput: rate(100), ..zonal(1_024) }),
    "133.05856",
    &[],
    &[("maxFileShares", 25, 1_000, 1)]
)]
#[case::azure_share_with_more(Provider::Azure, Filesystem(Request { iops: NonZero::new(5_000), throughput: rate(300), ..zonal(1_024) }), "213.35856", &[], &[("maxFileShares", 25, 1_000, 1)])]
#[case::azure_share_beyond_the_largest_that_keeps_its_performance(
    Provider::Azure,
    Filesystem(zonal(307_200)),
    "39957.718",
    &[],
    &[("maxProvisionedStorageGiB of fs-1", 0, 262_144, 307_200)],
    SharedFilesystem { iops: NonZero::new(4_000), throughput: rate(200), ..filesystem(Redundancy::Zonal) }
)]
#[case::mount_target_of_efs_in_a_subnet_to_be_ordered(Provider::Aws, MountTarget(None), "0", &["0.01"], &[])]
#[case::mount_target_of_efs_in_a_zone_that_has_one(
    Provider::Aws,
    MountTarget(Some("subnet-b")),
    "0",
    &["0.01"],
    &[("Mount targets per VPC vpc-1", 1, 1_400, 1), ("Mount targets per Availability Zone euc1-az3 of fs-1", 1, 1, 1)],
    filesystem(Redundancy::Regional)
)]
#[case::mount_target_of_efs_in_another_zone(
    Provider::Aws,
    MountTarget(Some("subnet-a")),
    "0",
    &["0.01"],
    &[("Mount targets per VPC vpc-1", 1, 1_400, 1), ("Mount targets per Availability Zone euc1-az2 of fs-1", 0, 1, 1)],
    filesystem(Redundancy::Regional)
)]
#[case::private_endpoint_of_azure(
    Provider::Azure,
    MountTarget(None),
    "7.3",
    &["0.01", "0.01"],
    &[("maxFileSharePrivateEndpointConnections of fs-1", 3, 3, 1)],
    SharedFilesystem { mount_targets: 3, ..filesystem(Redundancy::Zonal) }
)]
#[case::azure_snapshot_that_outgrows_its_share(Provider::Azure, Snapshot, _, &["0.000178"], &[("maxFileShareSnapshots of fs-1", 0, 200, 1)], filesystem(Redundancy::Zonal))]
fn an_order_costs_what_it_provisions_and_what_is_used(
    #[case] provider: Provider,
    #[case] asked: Asked,
    #[case(opt)] fixed: Option<&str>,
    #[case] rates: &[&str],
    #[case] quotas: &[(&str, u64, u64, u64)],
    #[case(opt)] observed: Option<SharedFilesystem>,
) -> Outcome {
    let suppliers = Suppliers([("azure.com", Box::new(Shelf::azure(azure_lists))), ("googleapis.com", Box::new(Shelf::google(google_lists))), ("", Box::new(Shelf::aws(aws_lists)))]);
    online(suppliers, async |internet| {
        let (files, current) = (account(provider, internet).await?, observed.map(|observed| Observation::new("fs-1", "fs-1", None, Condition::Ready, observed)));
        let order = match asked {
            Filesystem(request) => Order::Filesystem { request, current: current.as_ref() },
            MountTarget(subnet) => Order::MountTarget { subnet, filesystem: current.as_ref() },
            Snapshot => Order::Snapshot(current.as_ref().ok_or("no filesystem stands")?),
        };
        let (estimate, limits) = files.quote(order, DAY.parse()?).await?.read().await;
        assert_eq!((monthly(&estimate).as_deref(), by_use(&estimate), estimate.gaps.len()), (fixed, rates.iter().map(ToString::to_string).collect(), 0), "{estimate}");
        assert_eq!(estimate.cost().is_ok(), rates.is_empty(), "a total stays open while something is charged by its use: {estimate}");
        let taken = limits.items.iter().map(|quota| (quota.name.as_str(), quota.used, quota.limit, quota.required)).collect::<Vec<_>>();
        assert_eq!((taken.as_slice(), limits.gaps.len()), (quotas, 0), "what is used, allowed and ordered under the name by which the orders of a plan add up: {limits}");
        Ok(())
    })
}
