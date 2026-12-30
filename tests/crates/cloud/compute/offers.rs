use core::assert_matches;
use core::num::NonZero;
use std::collections::BTreeMap;

use jiff::Timestamp;
use reqwest::Url;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_accounts::{Location, Provider, ProviderError, Refusal, azure, digitalocean, quotas::Quota};
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, online};
use zirbana_compute::addresses::AddressFamily;
use zirbana_compute::hardware::{DiskKind, Hardware};
use zirbana_compute::machines::{self, BootDisk, Size};
use zirbana_compute::offers::{self, Availability, BootVolume, Catalog, Headroom, LocationKind, Offer, Offering};
use zirbana_compute::quotas::{DiskOrder, MachineOrder, Order};
use zirbana_costs::prices::{Charge, Measure, Price, Usage};
use zirbana_costs::rates::{Currency, Period, Rate};

use crate::quotas::{frankfurt, slots, vcpus};

// --- [FIXTURES] ------------------------------------------------------------------------

const DISK_SKUS: [(&str, &str, &str, u32, u32); 6] = [
    ("Standard_LRS", "S4", "Standard", 0, 32),
    ("Premium_LRS", "P6", "Premium", 32, 64),
    ("Premium_LRS", "P10", "Premium", 64, 128),
    ("StandardSSD_ZRS", "E80", "Standard", 16_384, 32_767),
    ("PremiumV2_LRS", "P", "Premium", 1, 65_536),
    ("UltraSSD_LRS", "U", "Ultra", 4, 65_536),
];

const UBUNTU: fn() -> machines::azure::Image =
    || machines::azure::Image::Marketplace { publisher: "canonical".to_owned(), offer: "ubuntu".to_owned(), sku: "server".to_owned(), version: "24.04.1".to_owned() };

const CAPTURED: fn() -> machines::azure::Image = || machines::azure::Image::Id("/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Compute/images/web".to_owned());

const METERS: [(&str, &str, &str, &[(f64, f64)]); 18] = [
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
    ("IP Addresses", "Standard IPv4 Static Public IP", "1 Hour", &[(0.0, 0.005)]),
    ("IP Addresses", "Basic IPv4 Static Public IP", "1 Hour", &[(0.0, 0.0036)]),
    ("Public IP Prefix", "Standard IPv4 Static Public IP", "1 Hour", &[(0.0, 0.006)]),
];

fn azure(request: &Request<Bytes>) -> Option<Value> {
    match request.uri().path() {
        "/subscriptions/prod/providers/Microsoft.Compute/skus" => {
            let skus = DISK_SKUS.map(|(name, size, tier, least, most)| {
                let limits = [("MinSizeGiB", least), ("MaxSizeGiB", most)].map(|(limit, value)| json!({ "name": limit, "value": value.to_string() }));
                json!({ "resourceType": "disks", "name": name, "size": size, "tier": tier, "locationInfo": [{ "location": "westeurope", "zones": ["1"] }], "capabilities": limits, "restrictions": [] })
            });
            let sizes = [("Standard_D2s_v6", "True"), ("Standard_D2_v3", "False")]
                .map(|(name, has_premium)| json!({ "resourceType": "virtualMachines", "name": name, "capabilities": [{ "name": "PremiumIO", "value": has_premium }] }));
            let skus = [skus.as_slice(), &sizes].concat();
            Some(json!({ "value": skus }))
        }
        "/api/retail/prices" => retail(request),
        "/subscriptions/prod/providers/Microsoft.Compute/locations/westeurope/publishers/canonical/artifacttypes/vmimage/offers/ubuntu/skus/server/versions/24.04.1" =>
            Some(json!({ "name": "24.04.1", "properties": { "osDiskImage": { "operatingSystem": "Linux", "sizeInBytes": 32_213_303_808_u64 } } })),
        "/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Compute/images/web" =>
            Some(json!({ "properties": { "storageProfile": { "osDisk": { "osType": "Linux", "diskSizeGB": 64, "storageAccountType": "StandardSSD_LRS" } } } })),
        _ => None,
    }
}

fn retail(request: &Request<Bytes>) -> Option<Value> {
    let address = Url::parse("https://prices.azure.com").ok()?.join(&request.uri().to_string()).ok()?;
    let (_, filter) = address.query_pairs().find(|(name, _)| name == "$filter")?;
    let terms = filter.split(" and ").filter_map(|term| term.split_once(" eq ")).collect::<Vec<_>>();
    let asked = |field: &str, text: &str| {
        let lowered = format!("tolower({field})");
        terms.iter().filter(|(name, _)| *name == lowered).all(|(_, value)| value.trim_matches('\'') == text.to_ascii_lowercase())
    };
    let meters = METERS.into_iter().filter(|(product, meter, ..)| asked("productName", product) && asked("meterName", meter));
    let rows = meters.flat_map(|(product, meter, unit, tiers)| {
        tiers.iter().map(move |(from, price)| {
            json!({
                "productName": product, "skuName": meter, "skuId": product, "meterName": meter, "meterId": meter, "armSkuName": "", "armRegionName": "westeurope",
                    "effectiveStartDate": "2019-09-01T00:00:00Z",
                "currencyCode": "USD", "unitOfMeasure": unit, "tierMinimumUnits": from, "retailPrice": price,
            })
        })
    });
    Some(json!({ "Items": rows.collect::<Value>(), "NextPageLink": null }))
}

fn amazon(request: &Request<Bytes>) -> Option<Value> {
    let body = str::from_utf8(request.body()).ok()?;
    let answers = [
        ("Action=DescribeInstanceTypeOfferings", "<DescribeInstanceTypeOfferingsResponse></DescribeInstanceTypeOfferingsResponse>"),
        ("Action=DescribeInstanceTypes", "<DescribeInstanceTypesResponse><instanceTypeSet><item><instanceType>m7i.large</instanceType></item></instanceTypeSet></DescribeInstanceTypesResponse>"),
        ("Action=DescribeAvailabilityZones", "<DescribeAvailabilityZonesResponse></DescribeAvailabilityZonesResponse>"),
        ("ImageId.1=ami-linux", "<DescribeImagesResponse><imagesSet><item><usageOperation>RunInstances</usageOperation></item></imagesSet></DescribeImagesResponse>"),
        ("ImageId.1=ami-rhel", "<DescribeImagesResponse><imagesSet><item><usageOperation>RunInstances:0010</usageOperation></item></imagesSet></DescribeImagesResponse>"),
        (
            "ImageId.1=ami-sold",
            "<DescribeImagesResponse><imagesSet><item><usageOperation>RunInstances</usageOperation>\
             <productCodes><item><productCode>1x2y</productCode><type>marketplace</type></item></productCodes></item></imagesSet></DescribeImagesResponse>",
        ),
    ];
    match body.parse::<Value>() {
        Ok(query) => price_list(&query),
        Err(_) => answers.into_iter().find_map(|(asked, answer)| body.contains(asked).then(|| json!(answer))),
    }
}

fn price_list(query: &Value) -> Option<Value> {
    let filters = query.get("Filters")?.as_array()?;
    let volume = |family: &str, kind: &str, group: &str, usage: &str| json!({ "productFamily": family, "ebsAzConfiguration": "single-az", "volumeApiName": kind, "group": group, "usagetype": usage });
    let server = |operation: &str| json!({ "instanceType": "m7i.large", "marketoption": "OnDemand", "tenancy": "Shared", "capacitystatus": "Used", "operation": operation });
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
    let rows = products.into_iter().filter_map(|(mut attributes, unit, price)| {
        attributes.as_object_mut()?.insert("regionCode".to_owned(), json!("eu-central-1"));
        let is_asked = filters.iter().all(|filter| filter.get("Field").and_then(Value::as_str).and_then(|field| attributes.get(field)) == filter.get("Value"));
        let rate = json!({ "rateCode": unit, "description": unit, "beginRange": "0", "endRange": "Inf", "unit": unit, "pricePerUnit": { "USD": price }, "appliesTo": [] });
        let terms = json!({ "OnDemand": { "term": { "priceDimensions": { "rate": rate }, "termAttributes": {} } } });
        is_asked.then(|| json!({ "product": { "attributes": attributes }, "terms": terms }).to_string())
    });
    Some(json!({ "FormatVersion": "aws_v1", "PriceList": rows.collect::<Vec<_>>() }))
}

fn subscription() -> Result<azure::Subscription, ProviderError> {
    let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
    Ok(azure::Subscription { client, id: "prod".to_owned(), group: None, location: Location { region: Some("westeurope".to_owned()), zone: None } })
}

async fn assert_priced(catalog: &dyn Catalog, order: Order<'_>, want: Option<(&str, Period)>) -> Outcome {
    let estimate = catalog.estimate(order, "2026-12-24T00:00:00Z".parse::<Timestamp>()?).await?;
    let expected = want.map(|(amount, period)| Outcome::Ok(Rate::new(amount.parse()?, Currency::USD, period)?)).transpose()?;
    let rounded = |rate: Rate| (rate.currency(), rate.hourly().round_dp(12));
    assert_eq!(estimate.rate().ok().map(rounded), expected.map(rounded), "{order}: {estimate:?}");
    Ok(())
}

fn droplets(request: &Request<Bytes>) -> Option<Value> {
    let size = |(slug, hourly, monthly): (&str, f64, f64)| json!({ "slug": slug, "available": true, "regions": ["fra1"], "vcpus": 1, "memory": 1_024, "disk": 25, "price_hourly": hourly, "price_monthly": monthly });
    let sizes = [("s-1vcpu-1gb", 0.008_93, 6.0), ("s5-8vcpu-16gb-30gb", 0.195_3, 142.57), ("gpu-h100x1-80gb", 4.41, 3_281.04)];
    (request.uri().path() == "/v2/sizes").then(|| json!({ "sizes": sizes.map(size) }))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::smallest_of_the_kind_ordered_without_one(None, None, 1, Some(("1.536", Period::Month)))]
#[case::whole_tier(Some("Premium_LRS"), None, 64, Some(("11.2272", Period::Month)))]
#[case::next_tier_past_a_whole_one(Some("premium_LRS"), None, 65, Some(("21.68", Period::Month)))]
#[case::last_tier(Some("StandardSSD_ZRS"), None, 32_767, Some(("3686.4", Period::Month)))]
#[case::by_the_gibibyte(Some("PremiumV2_LRS"), None, 100, Some(("0.013", Period::Hour)))]
#[case::with_iops_beyond_the_free_ones(Some("PremiumV2_LRS"), NonZero::new(4_000), 100, Some(("0.021", Period::Hour)))]
#[case::by_rates_the_order_leaves_out(Some("UltraSSD_LRS"), None, 100, None)]
fn an_azure_disk_costs_its_tier(#[case] name: Option<&str>, #[case] iops: Option<NonZero<u32>>, #[case] gibibytes: u64, #[case] want: Option<(&str, Period)>) -> Outcome {
    online(Answers(azure), async |_| {
        let kind = name.map(|name| DiskKind { name: name.to_owned(), iops, throughput: None });
        let bytes = NonZero::new(gibibytes << 30).ok_or("a size")?;
        assert_priced(&subscription()?, Order::Disk(DiskOrder { bytes, kind: kind.as_ref(), .. }), want).await
    })
}

#[rstest]
#[case::past_the_last_tier("StandardSSD_ZRS", 32_768)]
#[case::kind_the_region_does_not_sell("Premium_ZRS", 64)]
fn an_azure_disk_the_region_does_not_sell_is_refused(#[case] name: &str, #[case] gibibytes: u64) -> Outcome {
    online(Answers(azure), async |_| {
        let kind = DiskKind { name: name.to_owned(), iops: None, throughput: None };
        let order = Order::Disk(DiskOrder { bytes: NonZero::new(gibibytes << 30).ok_or("a size")?, kind: Some(&kind), .. });
        let refused = subscription()?.estimate(order, Timestamp::UNIX_EPOCH).await.map_err(|error| error.refusal());
        assert_matches!(refused, Err(Some(Refusal::Unsupported(_))), "{gibibytes} GiB of {name}");
        Ok(())
    })
}

#[rstest]
#[case::snapshot_by_the_bytes_it_stores(Order::Snapshot, ("0.05", Measure::Gibibyte, Period::Month))]
#[case::address_of_a_server(Order::PublicAddress, ("0.005", Measure::Item, Period::Hour))]
#[case::reserved_address(Order::Address(AddressFamily::Ipv4), ("0.005", Measure::Item, Period::Hour))]
fn azure_orders_cost_the_meter_of_their_own_product(#[case] order: Order<'static>, #[case] (amount, measure, period): (&str, Measure, Period)) -> Outcome {
    online(Answers(azure), async |_| {
        let estimate = subscription()?.estimate(order, "2026-12-24T00:00:00Z".parse()?).await?;
        let charges = estimate.prices.iter().map(|price| price.charge.clone()).collect::<Vec<_>>();
        assert_eq!((charges, estimate.is_complete()), (vec![Charge::Usage(Usage { amount: amount.parse()?, measure, period, .. })], true), "{order}");
        Ok(())
    })
}

#[rstest]
#[case::by_its_size("gp3", None, None, Some("9.52"))]
#[case::by_its_rates_beyond_the_free_ones("gp3", NonZero::new(4_000), NonZero::new(250), Some("21.47"))]
#[case::by_each_tier_of_its_iops("io2", NonZero::new(40_000), None, Some("2947.7"))]
#[case::by_the_iops_the_order_leaves_out("io2", None, None, None)]
#[case::by_the_data_it_stores("gp3a", None, None, None)]
fn an_ebs_volume_costs_its_capacity_and_the_performance_beyond_what_is_free(
    #[case] name: &str,
    #[case] iops: Option<NonZero<u32>>,
    #[case] throughput: Option<NonZero<u32>>,
    #[case] want: Option<&str>,
) -> Outcome {
    online(Answers(amazon), async |internet| {
        let kind = DiskKind { name: name.to_owned(), iops, throughput };
        let order = Order::Disk(DiskOrder { bytes: const { NonZero::new(100 << 30).unwrap() }, kind: Some(&kind), .. });
        assert_priced(&frankfurt(&internet.address).await, order, want.map(|amount| (amount, Period::Month))).await
    })
}

#[rstest]
#[case::without_a_license("ami-linux", Some("0.12075"))]
#[case::with_the_license_of_its_system("ami-rhel", Some("0.14955"))]
#[case::with_software_of_a_seller("ami-sold", None)]
fn an_ec2_machine_costs_what_its_image_is_billed_as(#[case] image: &str, #[case] want: Option<&str>) -> Outcome {
    online(Answers(amazon), async |internet| {
        let size = Size::Named("m7i.large".to_owned());
        let launch = machines::aws::Launch { image: image.to_owned(), subnet: None, security_groups: Vec::new(), ssh_key: None, public_ip: None, user: "admin".to_owned() };
        let order = MachineOrder { size: &size, launch: Some(&launch), .. };
        assert_priced(&frankfurt(&internet.address).await, Order::Server(&order), want.map(|amount| (amount, Period::Hour))).await
    })
}

#[rstest]
#[case::by_the_size_of_the_machine("Standard_D2s_v6", UBUNTU, None, Some((30, "Premium_LRS")))]
#[case::by_the_image_it_was_captured_in("Standard_D2s_v6", CAPTURED, None, Some((64, "StandardSSD_LRS")))]
#[case::by_the_order("Standard_D2s_v6", CAPTURED, Some("Premium_ZRS"), Some((64, "Premium_ZRS")))]
#[case::of_a_size_for_which_azure_states_none("Standard_D2_v3", UBUNTU, None, None)]
fn an_azure_boot_disk_has_the_kind_and_size_azure_gives_it(
    #[case] size: &str,
    #[case] image: fn() -> machines::azure::Image,
    #[case] kind: Option<&str>,
    #[case] want: Option<(u64, &str)>,
) -> Outcome {
    online(Answers(azure), async |_| {
        let (size, launch) = (Size::Named(size.to_owned()), machines::azure::Launch { image: image(), network_interface: None, private: true, user: "azureuser".to_owned(), .. });
        let kind = kind.map(|name| DiskKind { name: name.to_owned(), .. });
        let order = MachineOrder { size: &size, boot: BootDisk { bytes: None, kind: kind.as_ref() }, launch: Some(&launch), .. };
        let volume = match subscription()?.boot_disk(&order).await {
            Err(error) if matches!(error.refusal(), Some(Refusal::Unsupported(_))) => None,
            volume => volume?.map(|BootVolume { bytes, kind }| (bytes.get() >> 30, kind.map(|kind| kind.name))),
        };
        assert_eq!(volume, want.map(|(gibibytes, name)| (gibibytes, Some(name.to_owned()))), "{size}");
        Ok(())
    })
}

#[rstest]
#[case::plan("s-1vcpu-1gb", Some("6"))]
#[case::configuration_priced_for_730_hours("s5-8vcpu-16gb-30gb", None)]
#[case::gpus_priced_for_31_days("gpu-h100x1-80gb", None)]
fn a_droplet_has_a_monthly_cap_only_if_28_days_reach_it(#[case] size: &str, #[case] want: Option<&str>) -> Outcome {
    online(Answers(droplets), async |_| {
        let team = digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned()));
        let offer = team.offer(&MachineOrder { size: &Size::Named(size.to_owned()), .. }, Timestamp::UNIX_EPOCH).await?;
        let [Price { charge: Charge::Usage(Usage { monthly_cap, .. }), .. }] = offer.estimate.prices.as_slice() else { return Err(format!("{size} has one hourly price: {}", offer.estimate).into()) };
        assert_eq!(*monthly_cap, want.map(str::parse).transpose()?, "{size}");
        Ok(())
    })
}

#[test]
fn a_digitalocean_volume_costs_its_rate_and_not_its_monthly_cap() -> Outcome {
    let volumes = |_: &Request<Bytes>| {
        let price = json!({ "currency": "USD", "unit": "GIB_PER_HOUR", "rate": "0.00015", "monthly_cap": "0.10" });
        Some(json!({ "skus": [{ "sku": "1-SP-BLOCK-VOLUM", "attributes": [], "prices": [price] }], "next_page_token": "" }))
    };
    online(Answers(volumes), async |_| {
        let team = digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned()));
        assert_priced(&team, Order::Disk(DiskOrder { bytes: const { NonZero::new(50 << 30).unwrap() }, .. }), Some(("0.0075", Period::Hour))).await
    })
}

#[rstest]
#[case::while_a_droplet_has_it(Order::PublicAddress, "0")]
#[case::while_none_has_it(Order::Address(AddressFamily::Ipv4), "0.00744")]
fn an_address_at_digitalocean_costs_its_rate_only_without_a_droplet(#[case] order: Order<'static>, #[case] want: &str) -> Outcome {
    let addresses = |_: &Request<Bytes>| {
        let price = json!({ "currency": "USD", "unit": "ITEM_PER_HOUR", "rate": "0.00744", "monthly_cap": "5.00" });
        Some(json!({ "skus": [{ "sku": "1-NW-0FLIP-00RES", "attributes": [], "prices": [price] }], "next_page_token": "" }))
    };
    online(Answers(addresses), async |_| {
        let team = digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned()));
        assert_priced(&team, order, Some((want, Period::Hour))).await
    })
}

// --- [HEADROOM]

#[rstest]
#[case::nowhere_sold(Availability::Unavailable, &[(16, 4)], &[], &[], |headroom: Headroom<'_>| matches!(headroom, Headroom::Unavailable))]
#[case::quota_that_ends_first(Availability::Offered, &[(16, 4), (3, 1)], &[], &[], |headroom: Headroom<'_>| matches!(headroom, Headroom::Limited { machines: 3, is_complete: true, .. }))]
#[case::quota_beside_one_nobody_read(Availability::Offered, &[(16, 4)], &[], &["addresses"], |headroom: Headroom<'_>| matches!(headroom, Headroom::Limited { machines: 6, is_complete: false, .. }))]
#[case::quota_beside_one_nobody_publishes(Availability::Offered, &[(16, 4)], &["addresses"], &[],
    |headroom: Headroom<'_>| matches!(headroom, Headroom::Limited { machines: 6, is_complete: false, .. }))]
#[case::quota_the_machine_takes_nothing_of(Availability::Offered, &[(16, 0)], &[], &[], |headroom: Headroom<'_>| matches!(headroom, Headroom::Unlimited))]
#[case::nothing_read(Availability::Offered, &[], &[], &["quotas"], |headroom: Headroom<'_>| matches!(headroom, Headroom::Unknown))]
fn headroom_tells_an_unknown_limit_from_none(
    #[case] availability: Availability,
    #[case] quotas: &[(u64, u64)],
    #[case] unpublished: &[&str],
    #[case] unread: &[&str],
    #[case] is_expected: fn(Headroom<'_>) -> bool,
) {
    let place = offers::Location { kind: LocationKind::Region, id: "fra1".to_owned(), availability };
    let offer = Offer { provider: Provider::Aws, name: "small".to_owned(), hardware: Hardware::default(), storage: None, locations: [place].into(), .. };
    let quotas = quotas.iter().map(|&(remaining, required)| Quota { limit: 20, used: 20 - remaining, counts_reservations: required > 1, ..vcpus(0, required) });
    let [unpublished, unread] = [unpublished, unread].map(|limits| limits.iter().map(ToString::to_string).collect());
    let offering = Offering { offer, components: BTreeMap::new(), quotas: quotas.collect(), reservations: vec![slots(2)], unpublished, unread };
    assert!(is_expected(offering.headroom()), "{:?} of {offering}", offering.headroom());
}
