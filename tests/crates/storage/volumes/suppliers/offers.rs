use core::{iter, num::NonZero};

use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Location, Observation, http::parse};
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, online};
use zirbana_costs::prices::{Charge, Estimate, Metered, Usage};
use zirbana_costs::rates::{Period, Unrated};
use zirbana_volumes::filesystems::{Redundancy, SharedFilesystem, Throughput, Tls};
use zirbana_volumes::offers::{FilesystemOrder, Offer, Offers, Order};

use super::{aws::account, azure::subscription, google::project};

// --- [TYPES] ---------------------------------------------------------------------------

type Limit<'text> = (&'text str, u64, u64, u64);

// --- [FIXTURES] ------------------------------------------------------------------------

const DAY: &str = "2026-12-24T00:00:00Z";
const REGIONAL: FilesystemOrder<'static> = FilesystemOrder { redundancy: Redundancy::Regional, .. };
const ZONAL: FilesystemOrder<'static> = FilesystemOrder { redundancy: Redundancy::Zonal, .. };

const fn gibibytes(count: u64) -> Option<NonZero<u64>> { NonZero::new(count << 30) }

fn provisioned(rate: u32) -> Option<Throughput> { NonZero::new(rate).map(Throughput::Provisioned) }

fn standing(id: &str, observed: SharedFilesystem) -> Observation<SharedFilesystem> {
    Observation { location: Location { region: Some("eu-central-1".to_owned()), zone: None }, ..Observation::new(id, id, None, true, observed) }
}

const fn filesystem(redundancy: Redundancy) -> SharedFilesystem { SharedFilesystem { redundancy: Some(redundancy), tls: Tls::Required, export: None, state: None, created_at: None, .. } }

fn fixed(estimate: &Estimate, period: Period) -> Outcome<Option<Decimal>> { Ok(estimate.fixed()?.map(|rate| rate.over(period).round_dp(6).normalize())) }

fn by_use(estimate: &Estimate) -> Vec<String> {
    let amounts = estimate.metered().filter_map(|price| match &price.charge {
        Charge::Usage(Usage { amount, .. }) | Charge::Metered(Metered { amount, .. }) => Some(amount.normalize().to_string()),
        Charge::Prepaid { .. } => None,
    });
    amounts.collect()
}

fn limits(offer: &Offer) -> Outcome<Vec<Limit<'_>>> {
    offer.quotas.iter().map(|quota| quota.as_ref().map(|quota| (quota.name.as_str(), quota.used, quota.limit, quota.required)).map_err(|error| error.to_string().into())).collect()
}

// --- [AWS]

fn efs(request: &Request<Bytes>) -> Option<Value> {
    let body = parse::<Value>(request.body()).ok();
    match (request.uri().path().trim_start_matches("/2015-02-01/"), body) {
        ("file-systems", _) => {
            let filesystems = ["fs-1", "fs-2"].map(described);
            Some(json!({ "FileSystems": filesystems }))
        }
        ("mount-targets", _) => {
            let id = request.uri().query()?.split('&').find_map(|pair| pair.strip_prefix("FileSystemId="))?;
            let zones: &[&str] = if id == "fs-1" { &["euc1-az1", "euc1-az2"] } else { &["euc1-az3"] };
            let targets = zones.iter().map(
                |zone| json!({ "MountTargetId": format!("fsmt-{zone}"), "FileSystemId": id, "SubnetId": "subnet-9", "LifeCycleState": "available", "VpcId": "vpc-1", "AvailabilityZoneId": zone }),
            );
            Some(json!({ "MountTargets": targets.collect::<Value>() }))
        }
        (_, Some(query)) if query.get("Filters").is_some() => frankfurt(&query),
        (_, Some(query)) => {
            let limits = [("File systems per account", 1_000.0), ("Mount targets per Availability Zone", 1.0), ("Mount targets per VPC", 1_400.0), ("Provisioned throughput", 1_024.0)];
            (query.get("ServiceCode")? == "elasticfilesystem").then(|| json!({ "Quotas": limits.map(|(name, value)| json!({ "QuotaCode": name, "QuotaName": name, "Value": value })) }))
        }
        (_, None) => {
            let text = str::from_utf8(request.body()).ok()?;
            let answers = [
                ("Action=GetCallerIdentity", "<GetCallerIdentityResponse><GetCallerIdentityResult><Account>123456789012</Account></GetCallerIdentityResult></GetCallerIdentityResponse>"),
                (
                    "Action=DescribeSubnets",
                    "<DescribeSubnetsResponse><subnetSet><item><vpcId>vpc-1</vpcId><availabilityZoneId>euc1-az2</availabilityZoneId></item></subnetSet></DescribeSubnetsResponse>",
                ),
            ];
            answers.into_iter().find_map(|(action, answer)| text.contains(action).then(|| json!(answer)))
        }
    }
}

fn described(id: &str) -> Value {
    json!({
        "FileSystemId": id, "OwnerId": "123456789012", "CreationToken": id, "CreationTime": 1_798_000_000, "LifeCycleState": "available", "NumberOfMountTargets": 0,
        "SizeInBytes": { "Value": 6_144 }, "PerformanceMode": "generalPurpose", "Tags": []
    })
}

fn frankfurt(query: &Value) -> Option<Value> {
    let storage = |class: &str, access: &str| json!({ "regionCode": "eu-central-1", "storageClass": class, "accessType": access });
    let backup = |storage: &str, vault: &str| json!({ "regionCode": "eu-central-1", "backup_service": "EFS", "operation": "Storage", "storagetype": storage, "vaulttype": vault });
    let transfer = |kind: &str, to: &str| json!({ "transferType": kind, "fromRegionCode": "eu-central-1", "toRegionCode": to });
    let products = [
        ("AmazonEFS", storage("General Purpose", ""), "GB-Mo", "0.3600000000"),
        ("AmazonEFS", storage("One Zone-General Purpose", ""), "GB-Mo", "0.1920000000"),
        ("AmazonEFS", storage("Infrequent Access", ""), "GB-Mo", "0.0266000000"),
        ("AmazonEFS", storage("Infrequent Access", "Read"), "GB", "0.0120000000"),
        ("AmazonEFS", storage("EFS Storage", "Read"), "GB", "0.0400000000"),
        ("AmazonEFS", storage("EFS Storage", "Write"), "GB", "0.0700000000"),
        ("AmazonEFS", json!({ "regionCode": "eu-central-1", "throughputClass": "Included" }), "MiBps-Mo", "0.0000000000"),
        ("AmazonEFS", json!({ "regionCode": "eu-central-1", "throughputClass": "Provisioned" }), "MiBps-Mo", "7.2000000000"),
        ("AWSBackup", backup("Warm", "BackupVault"), "GB-month", "0.0600000000"),
        ("AWSBackup", backup("Warm", "LAGVault"), "GB-month", "0.0690000000"),
        ("AWSBackup", backup("Cold", "BackupVault"), "GB-month", "0.0120000000"),
        ("AWSDataTransfer", transfer("IntraRegion", "eu-central-1"), "GB", "0.0100000000"),
        ("AWSDataTransfer", transfer("IntraRegion-xAZ-Out", "eu-central-1"), "GB", "0.0000000000"),
        ("AWSDataTransfer", transfer("InterRegion Outbound", "eu-west-1"), "GB", "0.0200000000"),
    ];
    let (service, filters) = (query.get("ServiceCode")?, query.get("Filters")?.as_array()?);
    let rows = products.into_iter().filter(|(listed, attributes, ..)| {
        let is_asked = |filter: &Value| filter.get("Field").and_then(Value::as_str).and_then(|field| attributes.get(field)) == filter.get("Value");
        service == listed && filters.iter().all(is_asked)
    });
    let rows = rows.map(|(_, attributes, unit, amount)| {
        let rate = json!({ "rateCode": unit, "description": unit, "beginRange": "0", "endRange": "Inf", "unit": unit, "pricePerUnit": { "USD": amount }, "appliesTo": [] });
        json!({ "product": { "attributes": attributes }, "terms": { "OnDemand": { "term": { "priceDimensions": { "rate": rate }, "termAttributes": {} } } } }).to_string()
    });
    Some(json!({ "FormatVersion": "aws_v1", "PriceList": rows.collect::<Vec<_>>() }))
}

// --- [GOOGLE]

fn filestore(request: &Request<Bytes>) -> Option<Value> {
    match request.uri().path() {
        "/v1/services/D97E-AB26-5D95/skus" => {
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
            Some(json!({ "skus": meters.map(|(name, unit, tiers)| sku(name, unit, tiers)) }))
        }
        "/v1/services/6F81-5844-456A/skus" => Some(json!({ "skus": [sku("Network Inter Zone Data Transfer Out", "GiBy", &[(0, 10_000_000)])] })),
        "/v1/projects/shop/locations/-/instances" => {
            let instances = [("us-west1-a", "ZONAL", 1_024), ("us-west1", "REGIONAL", 2_048), ("us-west1-b", "BASIC_SSD", 2_560), ("us-central1", "ENTERPRISE", 4_096)];
            let instance = |(location, tier, capacity): (&str, &str, u32)| {
                let shares = json!([{ "name": "share", "capacityGb": capacity.to_string() }]);
                json!({ "name": format!("projects/shop/locations/{location}/instances/{tier}"), "tier": tier, "protocol": "NFS_V4_1", "fileShares": shares })
            };
            Some(json!({ "instances": instances.map(instance) }))
        }
        "/v1/projects/shop/locations/global/services/file.googleapis.com/quotaInfos" => {
            let limit = |id: &str, places: &[(&str, &str)]| {
                let places = places.iter().map(|(region, value)| json!({ "dimensions": { "region": region }, "details": { "value": value }, "applicableLocations": [region] }));
                let usual = json!({ "dimensions": {}, "details": { "value": "1" }, "applicableLocations": [] });
                json!({ "quotaId": id, "service": "file.googleapis.com", "dimensions": ["region"], "dimensionsInfos": iter::once(usual).chain(places).collect::<Value>() })
            };
            let limits = [
                limit("EnterpriseStorageGibPerRegion", &[("us-central1", "8192"), ("us-west1", "4096")]),
                limit("HighScaleSSDStorageGibPerRegion", &[("us-west1", "0")]),
                limit("PremiumStorageGbPerRegion", &[("us-west1", "-1")]),
            ];
            Some(json!({ "quotaInfos": limits }))
        }
        _ => None,
    }
}

fn sku(name: &str, unit: &str, tiers: &[(u32, u64)]) -> Value {
    let rates = tiers.iter().map(|(start, nanos)| {
        let price = json!({ "currencyCode": "USD", "units": (nanos / 1_000_000_000).to_string(), "nanos": nanos % 1_000_000_000 });
        json!({ "startUsageAmount": start, "unitPrice": price })
    });
    let pricing = json!([{ "pricingExpression": { "usageUnit": unit, "tieredRates": rates.collect::<Value>() } }]);
    json!({ "description": name, "skuId": name, "category": { "usageType": "OnDemand" }, "serviceRegions": ["us-west1"], "pricingInfo": pricing })
}

fn oregon() -> Outcome<Project> { Ok(Project { location: Location { region: Some("us-west1".to_owned()), zone: Some("us-west1-a".to_owned()) }, ..project()? }) }

// --- [AZURE]

fn azure_files(request: &Request<Bytes>) -> Option<Value> {
    let path = request.uri().path();
    let Some(action) = path.strip_prefix("/subscriptions/prod/providers/Microsoft.FileShares/locations/westus/") else { return retail(request) };
    match action {
        "getUsageData" => Some(json!({ "properties": { "liveShares": { "fileShareCount": 25 } } })),
        "getLimits" => {
            let shares = json!({ "maxFileShares": 1_000, "maxFileShareSnapshots": 200, "maxFileShareSubnets": 400, "maxFileSharePrivateEndpointConnections": 3 });
            let sizes = json!({
                "minProvisionedStorageGiB": 32, "maxProvisionedStorageGiB": 262_144, "minProvisionedIOPerSec": 3_000, "maxProvisionedIOPerSec": 102_400,
                "minProvisionedThroughputMiBPerSec": 100, "maxProvisionedThroughputMiBPerSec": 10_340
            });
            Some(json!({ "properties": { "limits": super::merged(shares, sizes) } }))
        }
        "getProvisioningRecommendation" => {
            let size = parse::<Value>(request.body()).ok()?.pointer("/properties/provisionedStorageGiB")?.as_u64()?;
            (size == 1_024).then(|| json!({ "properties": { "provisionedIOPerSec": 4_024, "provisionedThroughputMiBPerSec": 203, "availableRedundancyOptions": ["Local"] } }))
        }
        _ => None,
    }
}

fn retail(request: &Request<Bytes>) -> Option<Value> {
    const FILES: &str = "Azure Files Provisioned v2";
    const LINK: &str = "Virtual Network Private Link";
    let meters: [(&str, &str, &str, &[(f64, f64)]); 12] = [
        (FILES, "SSD LRS Provisioned Storage", "1 GiB/Hour", &[(0.0, 0.000_178)]),
        (FILES, "SSD LRS Provisioned IOPS", "1/Hour", &[(0.0, 0.000_048)]),
        (FILES, "SSD LRS Provisioned IOPS Free", "1/Hour", &[(0.0, 0.0)]),
        (FILES, "SSD LRS Provisioned Throughput MiBPS", "1/Hour", &[(0.0, 0.000_07)]),
        (FILES, "SSD LRS Provisioned Throughput MiBPS Free", "1/Hour", &[(0.0, 0.0)]),
        (FILES, "SSD LRS Overflow Snapshot Usage", "1 GiB/Hour", &[(0.0, 0.000_178)]),
        (FILES, "SSD LRS Soft-Deleted Usage", "1 GiB/Hour", &[(0.0, 0.000_178)]),
        (FILES, "HDD LRS Provisioned Storage", "1 GiB/Hour", &[(0.0, 0.000_013)]),
        (LINK, "Standard Private Endpoint", "1 Hour", &[(0.0, 0.01)]),
        (LINK, "Standard Service Endpoint Virtual Network", "1 Hour", &[(0.0, 0.1)]),
        (LINK, "Standard Data Processed - Ingress", "1 GB", &[(0.0, 0.01), (1_000_000.0, 0.006), (5_000_000.0, 0.004)]),
        (LINK, "Standard Data Processed - Egress", "1 GB", &[(0.0, 0.01), (1_000_000.0, 0.006), (5_000_000.0, 0.004)]),
    ];
    let address = reqwest::Url::parse("https://prices.azure.com").ok()?.join(&request.uri().to_string()).ok()?;
    let (_, filter) = address.query_pairs().find(|(name, _)| name == "$filter")?;
    let region = |product: &str| if product == LINK { "Global" } else { "westus" };
    let is_sold = |product: &str| [product, region(product)].into_iter().all(|term| filter.contains(&format!("'{}'", term.to_ascii_lowercase())));
    let rows = meters.into_iter().filter(|(product, ..)| is_sold(product)).flat_map(|(product, meter, unit, tiers)| {
        tiers.iter().map(move |(from, price)| {
            json!({
                "productName": product, "skuName": meter, "skuId": product, "meterName": meter, "meterId": meter, "armSkuName": "", "armRegionName": region(product),
                "effectiveStartDate": "2025-07-01T00:00:00Z", "currencyCode": "USD", "unitOfMeasure": unit, "tierMinimumUnits": from, "retailPrice": price,
            })
        })
    });
    Some(json!({ "Items": rows.collect::<Value>(), "NextPageLink": null }))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [EFS]

#[rstest]
#[case::elastic(FilesystemOrder { throughput: Some(Throughput::Elastic), ..REGIONAL }, None, &["0.36", "0.04", "0.07"])]
#[case::bursting(FilesystemOrder { throughput: Some(Throughput::Bursting), ..REGIONAL }, None, &["0.36"])]
#[case::provisioned(FilesystemOrder { throughput: provisioned(100), ..REGIONAL }, Some(720), &["0.36"])]
#[case::with_backups(FilesystemOrder { throughput: Some(Throughput::Bursting), automatic_backups: Some(true), ..REGIONAL }, None, &["0.36", "0.06"])]
#[case::one_zone_with_the_backups_aws_turns_on(FilesystemOrder { throughput: Some(Throughput::Bursting), ..ZONAL }, None, &["0.192", "0.06"])]
#[case::one_zone_without_them(FilesystemOrder { throughput: Some(Throughput::Bursting), automatic_backups: Some(false), ..ZONAL }, None, &["0.192"])]
fn efs_charges_by_use_and_for_throughput_that_was_ordered(#[case] order: FilesystemOrder<'static>, #[case] monthly: Option<i64>, #[case] rates: &[&str]) -> Outcome {
    online(Answers(efs), async |internet| {
        let estimate = account(internet).await.estimate(Order::Filesystem(order), DAY.parse()?).await?;
        assert_eq!((fixed(&estimate, Period::Month)?, by_use(&estimate)), (monthly.map(Decimal::from), rates.iter().map(ToString::to_string).collect()), "{estimate}");
        assert_eq!((estimate.is_complete(), estimate.rate()), (true, Err(Unrated::Unsized)), "the total stays open: {estimate}");
        Ok(())
    })
}

#[rstest]
#[case::left_to_aws(None, true)]
#[case::turned_on(Some(true), false)]
fn the_price_of_efs_says_which_backups_aws_makes_by_itself_and_how_to_state_them(#[case] automatic_backups: Option<bool>, #[case] names_the_setting: bool) -> Outcome {
    online(Answers(efs), async |internet| {
        let order = FilesystemOrder { throughput: Some(Throughput::Bursting), automatic_backups, ..ZONAL };
        let estimate = account(internet).await.estimate(Order::Filesystem(order), DAY.parse()?).await?;
        let backups = estimate.prices.iter().find(|price| price.product.starts_with("automatic backups")).ok_or("no price for the backups")?;
        assert_eq!(backups.product.contains("`automaticBackups`"), names_the_setting, "{backups:?}");
        Ok(())
    })
}

#[rstest]
#[case::kept(Redundancy::Regional, true, None, &["0.36", "0.04", "0.07", "0.06"])]
#[case::still_off(Redundancy::Zonal, false, None, &["0.192", "0.04", "0.07"])]
#[case::turned_on(Redundancy::Regional, false, Some(true), &["0.36", "0.04", "0.07", "0.06"])]
#[case::turned_off(Redundancy::Zonal, true, Some(false), &["0.192", "0.04", "0.07"])]
fn a_change_of_efs_costs_the_backups_the_filesystem_has_after_it(
    #[case] redundancy: Redundancy,
    #[case] has_backups: bool,
    #[case] automatic_backups: Option<bool>,
    #[case] rates: &[&str],
) -> Outcome {
    online(Answers(efs), async |internet| {
        let filesystem = standing("fs-1", SharedFilesystem { automatic_backups: Some(has_backups), ..filesystem(redundancy) });
        let order = FilesystemOrder { redundancy, throughput: Some(Throughput::Elastic), automatic_backups, current: Some(&filesystem), .. };
        let offer = account(internet).await.offer(Order::Filesystem(order), DAY.parse()?).await;
        assert_eq!((by_use(&offer.estimate), limits(&offer)?), (rates.iter().map(ToString::to_string).collect(), Vec::new()), "no further filesystem is ordered: {offer}");
        Ok(())
    })
}

#[rstest]
#[case::fits(100, &[("File systems per account", 2, 1_000, 1)], 0)]
#[case::above_the_limit_of_a_filesystem(5_000, &[("File systems per account", 2, 1_000, 1), ("Provisioned throughput", 0, 1_024, 5_000)], 1)]
fn an_efs_order_counts_against_the_account_and_names_what_one_filesystem_may_not_have(#[case] rate: u32, #[case] want: &[Limit<'_>], #[case] exceeded: usize) -> Outcome {
    online(Answers(efs), async |internet| {
        let offer = account(internet).await.offer(Order::Filesystem(FilesystemOrder { throughput: provisioned(rate), ..REGIONAL }), DAY.parse()?).await;
        assert_eq!((limits(&offer)?.as_slice(), offer.exceeded().count()), (want, exceeded), "{offer}");
        Ok(())
    })
}

#[rstest]
#[case::zone_with_a_target("fs-1", &[("Mount targets per VPC vpc-1", 3, 1_400, 1), ("Mount targets per Availability Zone euc1-az2 of fs-1", 1, 1, 1)])]
#[case::zone_without_one("fs-2", &[("Mount targets per VPC vpc-1", 3, 1_400, 1), ("Mount targets per Availability Zone euc1-az2 of fs-2", 0, 1, 1)])]
fn an_efs_mount_target_is_free_until_another_zone_uses_it_and_there_is_one_in_each_zone(#[case] id: &str, #[case] want: &[Limit<'_>]) -> Outcome {
    online(Answers(efs), async |internet| {
        let (account, filesystem) = (account(internet).await, standing(id, filesystem(Redundancy::Regional)));
        let offer = account.offer(Order::MountTarget { subnet: Some("subnet-1"), filesystem: Some(&filesystem) }, DAY.parse()?).await;
        assert_eq!((fixed(&offer.estimate, Period::Hour)?, by_use(&offer.estimate), limits(&offer)?.as_slice()), (Some(Decimal::ZERO), vec!["0.01".to_owned()], want), "{offer}");
        let planned = account.offer(Order::MountTarget { subnet: None, filesystem: None }, DAY.parse()?).await;
        assert_eq!((by_use(&planned.estimate), limits(&planned)?), (vec!["0.01".to_owned()], Vec::new()), "a subnet that is not ordered yet is empty: {planned}");
        Ok(())
    })
}

#[test]
fn a_price_list_nobody_can_read_leaves_the_limits_readable_and_says_why() -> Outcome {
    let unlisted = |request: &Request<Bytes>| parse::<Value>(request.body()).ok().is_none_or(|query| query.get("Filters").is_none()).then(|| efs(request)).flatten();
    online(Answers(unlisted), async |internet| {
        let account = account(internet).await;
        let offer = account.offer(Order::Filesystem(FilesystemOrder { throughput: Some(Throughput::Elastic), ..REGIONAL }), DAY.parse()?).await;
        assert_eq!((offer.estimate.prices.len(), offer.estimate.failures.len(), limits(&offer)?.len()), (0, 1, 1), "{offer}");
        let filesystem = standing("fs-1", filesystem(Redundancy::Regional));
        let snapshot = account.offer(Order::Snapshot(&filesystem), DAY.parse()?).await;
        assert_eq!((snapshot.estimate.omissions.len(), snapshot.estimate.failures.len(), snapshot.quotas.len()), (1, 0, 0), "EFS takes none, and asking again changes nothing: {snapshot}");
        Ok(())
    })
}

// --- [FILESTORE]

#[rstest]
#[case::zonal_with_iops(FilesystemOrder { capacity: gibibytes(1_024), iops: NonZero::new(4_000), ..ZONAL }, Some(Decimal::new(20_088, 2)))]
#[case::regional_with_iops(FilesystemOrder { capacity: gibibytes(1_024), iops: NonZero::new(4_000), ..REGIONAL }, Some(Decimal::new(36_304, 2)))]
#[case::regional_by_its_capacity(FilesystemOrder { capacity: gibibytes(1_024), ..REGIONAL }, Some(Decimal::new(46_080, 2)))]
#[case::named_tier(FilesystemOrder { capacity: gibibytes(2_560), tier: Some("BASIC_SSD"), ..ZONAL }, Some(Decimal::from(768)))]
fn a_filestore_instance_costs_what_it_provisions(#[case] order: FilesystemOrder<'static>, #[case] monthly: Option<Decimal>) -> Outcome {
    online(Answers(filestore), async |_| {
        let estimate = oregon()?.estimate(Order::Filesystem(order), DAY.parse()?).await?;
        assert_eq!((fixed(&estimate, Period::Month)?, by_use(&estimate)), (monthly.map(|amount| amount.normalize()), vec!["0.01".to_owned()]), "{estimate}");
        assert!(estimate.is_complete(), "{estimate}");
        Ok(())
    })
}

#[rstest]
#[case::usual(None)]
#[case::high_scale(Some("HIGH_SCALE_SSD"))]
fn a_filestore_rate_that_falls_with_the_amount_is_named_and_not_guessed(#[case] tier: Option<&'static str>) -> Outcome {
    online(Answers(filestore), async |_| {
        let estimate = oregon()?.estimate(Order::Filesystem(FilesystemOrder { capacity: gibibytes(1_024), tier, ..ZONAL }), DAY.parse()?).await?;
        assert_eq!((fixed(&estimate, Period::Month)?, estimate.is_complete()), (None, false), "{estimate}");
        assert!(estimate.omissions.iter().any(|reason| ["0.25", "0.225", "10240"].iter().all(|figure| reason.contains(figure))), "{estimate}");
        Ok(())
    })
}

#[rstest]
#[case::fits(ZONAL, 1_024, None, Some(("EnterpriseStorageGibPerRegion", 3_072, 4_096, 1_024)), 0)]
#[case::larger_range_of_zonal_instances(ZONAL, 10_240, None, Some(("HighScaleSSDStorageGibPerRegion", 0, 0, 10_240)), 1)]
#[case::growth(ZONAL, 3_072, Some(1_024), Some(("EnterpriseStorageGibPerRegion", 3_072, 4_096, 2_048)), 1)]
#[case::smaller(REGIONAL, 1_024, Some(2_048), None, 0)]
#[case::without_a_limit(FilesystemOrder { tier: Some("BASIC_SSD"), ..ZONAL }, 2_560, None, None, 0)]
fn a_filestore_instance_takes_its_capacity_from_the_quota_of_its_region_and_tier(
    #[case] order: FilesystemOrder<'static>,
    #[case] capacity: u64,
    #[case] current: Option<u64>,
    #[case] want: Option<Limit<'_>>,
    #[case] exceeded: usize,
) -> Outcome {
    online(Answers(filestore), async |_| {
        let tier = if order.redundancy == Redundancy::Zonal { "ZONAL" } else { "REGIONAL" };
        let filesystem = current.map(|current| standing("media", SharedFilesystem { tier: Some(tier.to_owned()), capacity: gibibytes(current), ..filesystem(order.redundancy) }));
        let offer = oregon()?.offer(Order::Filesystem(FilesystemOrder { capacity: gibibytes(capacity), current: filesystem.as_ref(), ..order }), DAY.parse()?).await;
        assert_eq!((limits(&offer)?, offer.exceeded().count()), (want.into_iter().collect(), exceeded), "{offer}");
        Ok(())
    })
}

#[test]
fn a_filestore_snapshot_costs_nothing_beside_its_instance() -> Outcome {
    online(Answers(filestore), async |_| {
        let (project, filesystem) = (oregon()?, standing("media", filesystem(Redundancy::Zonal)));
        let offer = project.offer(Order::Snapshot(&filesystem), DAY.parse()?).await;
        assert_eq!((fixed(&offer.estimate, Period::Month)?, offer.estimate.is_complete(), offer.quotas.len()), (Some(Decimal::ZERO), true, 0), "{offer}");
        Ok(())
    })
}

// --- [AZURE_FILES]

#[rstest]
#[case::as_azure_recommends(None, None, Decimal::new(238_634, 6))]
#[case::least_performance_is_free(NonZero::new(3_000), provisioned(100), Decimal::new(182_272, 6))]
#[case::declared(NonZero::new(5_000), provisioned(300), Decimal::new(292_272, 6))]
fn an_azure_share_costs_its_size_and_what_it_provisions_above_the_free_performance(#[case] iops: Option<NonZero<u32>>, #[case] throughput: Option<Throughput>, #[case] hourly: Decimal) -> Outcome {
    online(Answers(azure_files), async |_| {
        let estimate = subscription()?.estimate(Order::Filesystem(FilesystemOrder { capacity: gibibytes(1_024), iops, throughput, ..ZONAL }), DAY.parse()?).await?;
        assert_eq!((fixed(&estimate, Period::Hour)?, by_use(&estimate), estimate.is_complete()), (Some(hourly), Vec::new(), true), "{estimate}");
        Ok(())
    })
}

#[test]
fn a_change_of_an_azure_share_keeps_the_performance_nobody_declared() -> Outcome {
    online(Answers(azure_files), async |_| {
        let observed = SharedFilesystem { capacity: gibibytes(1_024), iops: NonZero::new(4_000), throughput: provisioned(200), ..filesystem(Redundancy::Zonal) };
        let share = standing("media", observed);
        let offer = subscription()?.offer(Order::Filesystem(FilesystemOrder { capacity: gibibytes(307_200), current: Some(&share), ..ZONAL }), DAY.parse()?).await;
        assert_eq!(fixed(&offer.estimate, Period::Hour)?, Some(Decimal::new(54_736_600, 6).normalize()), "{offer}");
        assert_eq!(limits(&offer)?, [("maxProvisionedStorageGiB of media", 0, 262_144, 307_200)], "{offer}");
        Ok(())
    })
}

#[test]
fn an_azure_endpoint_costs_its_hours_and_its_traffic_and_a_snapshot_what_overflows() -> Outcome {
    online(Answers(azure_files), async |_| {
        let (subscription, share) = (subscription()?, standing("media", SharedFilesystem { mount_targets: 3, ..filesystem(Redundancy::Zonal) }));
        let endpoint = subscription.offer(Order::MountTarget { subnet: Some("files"), filesystem: Some(&share) }, DAY.parse()?).await;
        assert_eq!((fixed(&endpoint.estimate, Period::Hour)?, by_use(&endpoint.estimate)), (Some(Decimal::new(1, 2)), vec!["0.01".to_owned(); 2]), "{endpoint}");
        assert_eq!(limits(&endpoint)?, [("maxFileSharePrivateEndpointConnections of media", 3, 3, 1)], "{endpoint}");
        let estimate = subscription.estimate(Order::Snapshot(&share), DAY.parse()?).await?;
        assert_eq!((fixed(&estimate, Period::Hour)?, by_use(&estimate)), (None, vec!["0.000178".to_owned()]), "{estimate}");
        Ok(())
    })
}

#[test]
fn a_new_azure_share_counts_beside_the_others_of_its_region() -> Outcome {
    online(Answers(azure_files), async |_| {
        let offer = subscription()?.offer(Order::Filesystem(FilesystemOrder { capacity: gibibytes(1_024), ..ZONAL }), DAY.parse()?).await;
        assert_eq!((limits(&offer)?, offer.exceeded().count()), (vec![("maxFileShares", 25, 1_000, 1)], 0), "{offer}");
        Ok(())
    })
}
