use core::{assert_matches, num::NonZero};

use reqwest::StatusCode;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_accounts::{Condition, Location, Observation, Provider, Refusal};
use zirbana_accounts_tests::{Cloud, Objects, Outcome, Shelf, Suppliers, online, reply};
use zirbana_costs::prices::{Charge, Price};
use zirbana_costs::quotes::Quote;
use zirbana_costs::rates::{Cost, Period};
use zirbana_costs::{Gap, Partial};
use zirbana_volumes::Throughput;
use zirbana_volumes::filesystems::{Redundancy, Request, SharedFilesystem, Tls};
use zirbana_volumes::offers::Order;

use super::{account, aws, azure, gibibytes, rate};

// --- [VALUES] --------------------------------------------------------------------------

const DAY: &str = "2026-12-24T00:00:00Z";

const REGIONAL: Request<'static> = Request { redundancy: Redundancy::Regional, .. };
const ZONAL: Request<'static> = Request { redundancy: Redundancy::Zonal, .. };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
enum Asked {
    Filesystem(Request<'static>),
    Change(Request<'static>, Box<SharedFilesystem>),
    MountTarget { subnet: Option<&'static str>, of: Option<&'static str> },
    Snapshot,
}

impl Asked {
    fn current(&self) -> Option<Observation<SharedFilesystem>> {
        let (id, observed) = match self {
            Self::Filesystem(_) => return None,
            Self::Change(_, observed) => ("media", observed.as_ref().clone()),
            Self::MountTarget { of, .. } => ((*of)?, SharedFilesystem { mount_targets: 3, ..filesystem(Redundancy::Regional) }),
            Self::Snapshot => ("media", filesystem(Redundancy::Zonal)),
        };
        let location = Location { region: Some("eu-central-1".to_owned()), zone: None };
        Some(Observation { location, ..Observation::new(id, id, None, Condition::Ready, observed) })
    }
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

// --- [QUOTES]

const fn filesystem(redundancy: Redundancy) -> SharedFilesystem { SharedFilesystem { redundancy: Some(redundancy), tls: Tls::Required, export: None, created_at: None, .. } }
fn backed_up(redundancy: Redundancy, has_backups: bool) -> SharedFilesystem { SharedFilesystem { automatic_backups: Some(has_backups), ..filesystem(redundancy) } }
fn filestore(redundancy: Redundancy, tier: &str, capacity: u64) -> SharedFilesystem { SharedFilesystem { tier: Some(tier.to_owned()), capacity: gibibytes(capacity), ..filesystem(redundancy) } }

fn quoted(provider: Provider, asked: &Asked, judge: impl AsyncFnOnce(Quote<'_>) -> Outcome) -> Outcome {
    let suppliers = Suppliers([("azure.com", Box::new(Shelf::azure(azure_lists))), ("googleapis.com", Box::new(Shelf::google(google_lists))), ("", Box::new(Shelf::aws(aws_lists)))]);
    online(suppliers, async |internet| {
        let (files, current) = (account(provider, internet).await?, asked.current());
        let order = match *asked {
            Asked::Filesystem(request) | Asked::Change(request, _) => Order::Filesystem { request, current: current.as_ref() },
            Asked::MountTarget { subnet, .. } => Order::MountTarget { subnet, filesystem: current.as_ref() },
            Asked::Snapshot => Order::Snapshot(current.as_ref().ok_or("no filesystem stands")?),
        };
        judge(files.quote(order, DAY.parse()?).await?).await
    })
}

// --- [LISTS]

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
    let meters: [(&str, &str, &[(u32, u64)]); 12] = [
        ("Filestore Capacity Basic SSD (Premium) Iowa/South Carolina/Oregon", "GiBy.mo", &[(0, 300_000_000)]),
        ("Filestore Capacity Regional and Enterprise Oregon", "GiBy.mo", &[(0, 450_000_000)]),
        ("Filestore Capacity Zonal and High Scale Oregon", "GiBy.mo", &[(0, 250_000_000), (10_240, 225_000_000)]),
        ("Filestore Instance Capacity Regional Oregon", "GiBy.mo", &[(0, 210_000_000)]),
        ("Filestore Instance Capacity Zonal Oregon", "GiBy.mo", &[(0, 120_000_000)]),
        ("Filestore Instance Count Regional Oregon", "mo", &[(0, 40_000_000_000)]),
        ("Filestore Instance Count Zonal Oregon", "mo", &[(0, 20_000_000_000)]),
        ("Filestore Instance IOPS Regional Oregon", "mo", &[(0, 27_000_000)]),
        ("Filestore Instance IOPS Zonal Oregon", "mo", &[(0, 14_500_000)]),
        ("Filestore Volume Active Capacity Regional Oregon", "GiBy.mo", &[(0, 300_000_000)]),
        ("Filestore Volume Cold Capacity Regional Oregon", "GiBy.mo", &[(0, 20_000_000)]),
        ("Filestore Backup Usage Iowa/South Carolina/Oregon", "GiBy.mo", &[(0, 80_000_000)]),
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
        "maxFileShares": 1_000, "maxFileShareSnapshots": 200, "maxFileShareSubnets": 400, "maxFileSharePrivateEndpointConnections": 3, "minProvisionedStorageGiB": 32,
        "maxProvisionedStorageGiB": 262_144, "minProvisionedIOPerSec": 3_000, "maxProvisionedIOPerSec": 102_400, "minProvisionedThroughputMiBPerSec": 100, "maxProvisionedThroughputMiBPerSec": 10_340,
    });
    let constants = json!({
        "baseIOPerSec": 3_000, "scalarIOPerSec": 1.0, "baseThroughputMiBPerSec": 100, "scalarThroughputMiBPerSec": 0.1, "guardrailIOPerSecScalar": 5.0, "guardrailThroughputScalar": 5.0,
    });
    objects.publish("getLimits", &json!({ "properties": { "limits": limits, "provisioningConstants": constants } }));
    objects.publish("getUsageData", &json!({ "properties": { "liveShares": { "fileShareCount": 25 } } }));
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::efs_with_elastic_throughput(Provider::Aws, Asked::Filesystem(Request { throughput: Some(Throughput::Elastic), ..REGIONAL }), None, &["0.36", "0.04", "0.07"])]
#[case::efs_that_bursts(Provider::Aws, Asked::Filesystem(Request { throughput: Some(Throughput::Bursting), ..REGIONAL }), None, &["0.36"])]
#[case::efs_with_ordered_throughput(Provider::Aws, Asked::Filesystem(Request { throughput: rate(100), ..REGIONAL }), Some("720"), &["0.36"])]
#[case::efs_with_backups(Provider::Aws, Asked::Filesystem(Request { throughput: Some(Throughput::Bursting), automatic_backups: Some(true), ..REGIONAL }), None, &["0.36", "0.06"])]
#[case::efs_in_one_zone_with_the_backups_aws_turns_on(Provider::Aws, Asked::Filesystem(Request { throughput: Some(Throughput::Bursting), ..ZONAL }), None, &["0.192", "0.06"])]
#[case::efs_in_one_zone_without_them(Provider::Aws, Asked::Filesystem(Request { throughput: Some(Throughput::Bursting), automatic_backups: Some(false), ..ZONAL }), None, &["0.192"])]
#[case::efs_that_keeps_its_backups(
    Provider::Aws,
    Asked::Change(Request { throughput: Some(Throughput::Elastic), ..REGIONAL }, Box::new(backed_up(Redundancy::Regional, true))),
    None,
    &["0.36", "0.04", "0.07", "0.06"]
)]
#[case::efs_that_stays_without_them(
    Provider::Aws,
    Asked::Change(Request { throughput: Some(Throughput::Elastic), ..ZONAL }, Box::new(backed_up(Redundancy::Zonal, false))),
    None,
    &["0.192", "0.04", "0.07"]
)]
#[case::zonal_filestore_with_iops(Provider::Google, Asked::Filesystem(Request { capacity: gibibytes(1_024), iops: NonZero::new(4_000), ..ZONAL }), Some("200.88"), &["0.01"])]
#[case::regional_filestore_with_iops(Provider::Google, Asked::Filesystem(Request { capacity: gibibytes(1_024), iops: NonZero::new(4_000), ..REGIONAL }), Some("363.04"), &["0.01"])]
#[case::regional_filestore_by_its_capacity(Provider::Google, Asked::Filesystem(Request { capacity: gibibytes(1_024), ..REGIONAL }), Some("460.8"), &["0.01"])]
#[case::filestore_of_a_named_tier(Provider::Google, Asked::Filesystem(Request { capacity: gibibytes(2_560), tier: Some("BASIC_SSD"), ..ZONAL }), Some("768"), &["0.01"])]
#[case::filestore_rate_that_falls_with_the_amount(Provider::Google, Asked::Filesystem(Request { capacity: gibibytes(1_024), ..ZONAL }), None, &["0.25", "0.01"])]
#[case::same_rate_of_the_high_scale_tier(Provider::Google, Asked::Filesystem(Request { capacity: gibibytes(1_024), tier: Some("HIGH_SCALE_SSD"), ..ZONAL }), None, &["0.25", "0.01"])]
#[case::azure_share_as_azure_recommends(Provider::Azure, Asked::Filesystem(Request { capacity: gibibytes(1_024), ..ZONAL }), Some("174.20282"), &[])]
#[case::azure_share_with_the_performance_that_is_free(
    Provider::Azure,
    Asked::Filesystem(Request { capacity: gibibytes(1_024), iops: NonZero::new(3_000), throughput: rate(100), ..ZONAL }),
    Some("133.05856"),
    &[]
)]
#[case::azure_share_with_more(Provider::Azure, Asked::Filesystem(Request { capacity: gibibytes(1_024), iops: NonZero::new(5_000), throughput: rate(300), ..ZONAL }), Some("213.35856"), &[])]
#[case::azure_share_that_keeps_its_performance(
    Provider::Azure,
    Asked::Change(
        Request { capacity: gibibytes(307_200), ..ZONAL },
        Box::new(SharedFilesystem { capacity: gibibytes(1_024), iops: NonZero::new(4_000), throughput: rate(200), ..filesystem(Redundancy::Zonal) }),
    ),
    Some("39957.718"),
    &[]
)]
#[case::mount_target_of_efs(Provider::Aws, Asked::MountTarget { subnet: None, of: None }, Some("0"), &["0.01"])]
#[case::private_endpoint_of_azure(Provider::Azure, Asked::MountTarget { subnet: None, of: None }, Some("7.3"), &["0.01", "0.01"])]
#[case::azure_snapshot_that_outgrows_its_share(Provider::Azure, Asked::Snapshot, None, &["0.000178"])]
#[case::filestore_snapshot_within_its_instance(Provider::Google, Asked::Snapshot, Some("0"), &[])]
fn an_order_costs_what_it_provisions_and_what_is_used(#[case] provider: Provider, #[case] asked: Asked, #[case] fixed: Option<&str>, #[case] rates: &[&str]) -> Outcome {
    quoted(provider, &asked, async |quote| {
        let estimate = quote.estimate.await;
        assert_eq!((monthly(&estimate).as_deref(), by_use(&estimate), estimate.gaps.len()), (fixed, rates.iter().map(ToString::to_string).collect(), 0), "{estimate}");
        assert_eq!(estimate.cost().is_ok(), rates.is_empty(), "a total stays open while something is charged by its use: {estimate}");
        Ok(())
    })
}

#[rstest]
#[case::efs(Provider::Aws, Asked::Filesystem(Request { throughput: rate(100), ..REGIONAL }), &[("File systems per account", 1, 1_000, 1)])]
#[case::efs_above_the_limit_of_a_filesystem(
    Provider::Aws,
    Asked::Filesystem(Request { throughput: rate(5_000), ..REGIONAL }),
    &[("File systems per account", 1, 1_000, 1), ("Provisioned throughput", 0, 1_024, 5_000)]
)]
#[case::change_of_efs(Provider::Aws, Asked::Change(Request { throughput: Some(Throughput::Elastic), ..REGIONAL }, Box::new(filesystem(Redundancy::Regional))), &[])]
#[case::filestore(Provider::Google, Asked::Filesystem(Request { capacity: gibibytes(1_024), ..ZONAL }), &[("EnterpriseStorageGibPerRegion", 3_072, 4_096, 1_024)])]
#[case::larger_range_of_zonal_filestore(Provider::Google, Asked::Filesystem(Request { capacity: gibibytes(10_240), ..ZONAL }), &[("HighScaleSSDStorageGibPerRegion", 0, 0, 10_240)])]
#[case::filestore_that_grows(
    Provider::Google,
    Asked::Change(Request { capacity: gibibytes(3_072), ..ZONAL }, Box::new(filestore(Redundancy::Zonal, "ZONAL", 1_024))),
    &[("EnterpriseStorageGibPerRegion", 3_072, 4_096, 2_048)]
)]
#[case::filestore_that_shrinks(Provider::Google, Asked::Change(Request { capacity: gibibytes(1_024), ..REGIONAL }, Box::new(filestore(Redundancy::Regional, "REGIONAL", 2_048))), &[])]
#[case::filestore_without_a_limit(Provider::Google, Asked::Filesystem(Request { capacity: gibibytes(2_560), tier: Some("BASIC_SSD"), ..ZONAL }), &[])]
#[case::azure_share(Provider::Azure, Asked::Filesystem(Request { capacity: gibibytes(1_024), ..ZONAL }), &[("maxFileShares", 25, 1_000, 1)])]
#[case::azure_share_beyond_the_largest(
    Provider::Azure,
    Asked::Change(Request { capacity: gibibytes(307_200), ..ZONAL }, Box::new(filesystem(Redundancy::Zonal))),
    &[("maxProvisionedStorageGiB of media", 0, 262_144, 307_200)]
)]
#[case::efs_in_a_zone_with_a_target(
    Provider::Aws,
    Asked::MountTarget { subnet: Some("subnet-b"), of: Some("fs-1") },
    &[("Mount targets per VPC vpc-1", 1, 1_400, 1), ("Mount targets per Availability Zone euc1-az3 of fs-1", 1, 1, 1)]
)]
#[case::efs_in_a_zone_without_one(
    Provider::Aws,
    Asked::MountTarget { subnet: Some("subnet-a"), of: Some("fs-1") },
    &[("Mount targets per VPC vpc-1", 1, 1_400, 1), ("Mount targets per Availability Zone euc1-az2 of fs-1", 0, 1, 1)]
)]
#[case::efs_in_a_subnet_that_is_not_ordered_yet(Provider::Aws, Asked::MountTarget { subnet: None, of: None }, &[])]
#[case::private_endpoint_of_azure(Provider::Azure, Asked::MountTarget { subnet: Some("files"), of: Some("media") }, &[("maxFileSharePrivateEndpointConnections of media", 3, 3, 1)])]
#[case::azure_snapshot(Provider::Azure, Asked::Snapshot, &[("maxFileShareSnapshots of media", 0, 200, 1)])]
fn an_order_counts_against_the_limits_of_its_account_region_and_filesystem(#[case] provider: Provider, #[case] asked: Asked, #[case] want: &[(&str, u64, u64, u64)]) -> Outcome {
    quoted(provider, &asked, async |quote| {
        let limits = quote.limits.await;
        let counted = limits.items.iter().map(|quota| (quota.name.as_str(), quota.used, quota.limit, quota.required)).collect::<Vec<_>>();
        assert_eq!((counted.as_slice(), limits.gaps.len()), (want, 0), "{limits}");
        let [exceeded, beyond] = [limits.items.iter().filter(|quota| quota.is_exceeded()).count(), want.iter().filter(|(_, used, limit, required)| used + required > *limit).count()];
        assert_eq!(exceeded, beyond, "{limits}");
        Ok(())
    })
}

#[test]
fn a_price_list_nobody_can_read_leaves_the_limits_readable_and_says_why() -> Outcome {
    let unlisted = Shelf::aws(aws_lists).answering(usize::MAX, |request| {
        let is_refused = request.headers().get("x-amz-target").is_some_and(|target| target.as_bytes().ends_with(b"GetProducts"));
        is_refused.then(|| reply(StatusCode::BAD_REQUEST, r#"{ "__type": "AccessDeniedException" }"#))
    });
    online(unlisted, async |internet| {
        let files = account(Provider::Aws, internet).await?;
        let order = Order::Filesystem { request: Request { throughput: Some(Throughput::Elastic), ..REGIONAL }, current: None };
        let (estimate, limits) = files.quote(order, DAY.parse()?).await?.read().await;
        assert_matches!((estimate.items.as_slice(), estimate.gaps.first(), limits.items.len(), limits.gaps.len()), ([], Some(Gap::Unread(_)), 1, 0), "{estimate}, {limits}");
        let filesystem = Asked::Snapshot.current().ok_or("no filesystem stands")?;
        let snapshot = files.quote(Order::Snapshot(&filesystem), DAY.parse()?).await.map(drop).map_err(|error| error.refusal());
        assert_matches!(snapshot, Err(Some(Refusal::Unsupported(_))), "EFS takes none");
        Ok(())
    })
}
