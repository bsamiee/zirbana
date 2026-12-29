use core::num::NonZero;

use jiff::Timestamp;
use reqwest::Url;
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts::{Location, ProviderError, azure, digitalocean};
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, online};
use zirbana_compute::addresses::AddressFamily;
use zirbana_compute::disks::{self, DiskKind};
use zirbana_compute::{offers::Catalog, quotas::Order};
use zirbana_costs::prices::{Estimate, Measure, Period};

// --- [FIXTURES] ------------------------------------------------------------------------

const DISK_SKUS: [(&str, &str, &str, u32, u32); 6] = [
    ("Standard_LRS", "S4", "Standard", 0, 32),
    ("Premium_LRS", "P6", "Premium", 32, 64),
    ("Premium_LRS", "P10", "Premium", 64, 128),
    ("StandardSSD_ZRS", "E80", "Standard", 16_384, 32_767),
    ("PremiumV2_LRS", "P", "Premium", 1, 65_536),
    ("UltraSSD_LRS", "U", "Ultra", 4, 65_536),
];

const METERS: [(&str, &str, &str, f64); 17] = [
    ("Premium SSD Managed Disks", "P6 LRS Disk", "1/Month", 11.2272),
    ("Premium SSD Managed Disks", "P6 ZRS Disk", "1/Month", 16.8408),
    ("Premium SSD Managed Disks", "P10 LRS Disk", "1/Month", 21.68),
    ("Premium SSD Managed Disks", "P10 LRS Disk Mount", "1/Month", 1.183),
    ("Premium Page Blob", "P10 LRS Disk", "1/Month", 21.68),
    ("Standard HDD Managed Disks", "S4 LRS Disk", "1/Month", 1.536),
    ("Standard HDD Managed Disks", "S4 LRS Disk Operations", "10K", 0.0005),
    ("Standard SSD Managed Disks", "E80 ZRS Disk", "1/Month", 3686.4),
    ("Azure Premium SSD v2", "Premium LRS Provisioned Capacity", "1 GiB/Hour", 0.000_13),
    ("Azure Premium SSD v2", "Premium LRS Provisioned IOPS", "1/Hour", 0.000_008),
    ("Ultra Disks", "Ultra LRS Provisioned Capacity", "1 GiB/Hour", 0.000_213),
    ("Ultra Disks", "Ultra LRS Provisioned IOPS", "1/Hour", 0.000_088),
    ("Premium SSD Managed Disks", "LRS Snapshots", "1 GB/Month", 0.145),
    ("Standard HDD Managed Disks", "LRS Snapshots", "1 GB/Month", 0.05),
    ("IP Addresses", "Standard IPv4 Static Public IP", "1 Hour", 0.005),
    ("IP Addresses", "Basic IPv4 Static Public IP", "1 Hour", 0.0036),
    ("Public IP Prefix", "Standard IPv4 Static Public IP", "1 Hour", 0.006),
];

fn azure(request: &Request<Bytes>) -> Option<Value> {
    match request.uri().path() {
        "/subscriptions/prod/providers/Microsoft.Compute/skus" => {
            let skus = DISK_SKUS.map(|(name, size, tier, least, most)| {
                let limits = [("MinSizeGiB", least), ("MaxSizeGiB", most)].map(|(limit, value)| json!({ "name": limit, "value": value.to_string() }));
                json!({ "resourceType": "disks", "name": name, "size": size, "tier": tier, "locationInfo": [{ "location": "westeurope", "zones": ["1"] }], "capabilities": limits, "restrictions": [] })
            });
            Some(json!({ "value": skus }))
        }
        "/api/retail/prices" => retail(request),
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
    let rows = METERS.into_iter().filter(|(product, meter, ..)| asked("productName", product) && asked("meterName", meter)).map(|(product, meter, unit, price)| {
        json!({
            "productName": product, "skuName": meter, "skuId": product, "meterName": meter, "meterId": meter, "armSkuName": "", "effectiveStartDate": "2019-09-01T00:00:00Z",
            "currencyCode": "USD", "unitOfMeasure": unit, "tierMinimumUnits": 0.0, "retailPrice": price,
        })
    });
    Some(json!({ "Items": rows.collect::<Value>(), "NextPageLink": null }))
}

fn subscription() -> Result<azure::Subscription, ProviderError> {
    let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
    Ok(azure::Subscription { client, id: "prod".to_owned(), group: None, location: Location { region: Some("westeurope".to_owned()), zone: None } })
}

async fn assert_priced(catalog: &dyn Catalog, order: Order<'_>, want: Option<(&str, Measure, Period)>) -> Outcome {
    let estimate = catalog.estimate(order, "2026-12-24T00:00:00Z".parse::<Timestamp>()?).await.ok();
    let priced = estimate.as_ref().and_then(Estimate::total).map(|price| (price.amount, price.measure, price.period));
    let expected = want.map(|(amount, measure, period)| amount.parse::<Decimal>().map(|amount| (amount, measure, period))).transpose()?;
    assert_eq!(priced, expected, "{order}: {estimate:?}");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::smallest_of_the_kind_ordered_without_one(None, None, 1, Some(("1.536", Period::Month)))]
#[case::whole_tier(Some("Premium_LRS"), None, 64, Some(("11.2272", Period::Month)))]
#[case::next_tier_past_a_whole_one(Some("premium_LRS"), None, 65, Some(("21.68", Period::Month)))]
#[case::last_tier(Some("StandardSSD_ZRS"), None, 32_767, Some(("3686.4", Period::Month)))]
#[case::past_the_last_tier(Some("StandardSSD_ZRS"), None, 32_768, None)]
#[case::kind_the_region_does_not_sell(Some("Premium_ZRS"), None, 64, None)]
#[case::by_the_gibibyte(Some("PremiumV2_LRS"), None, 100, Some(("0.013", Period::Hour)))]
#[case::with_iops_of_its_own(Some("PremiumV2_LRS"), NonZero::new(4_000), 100, None)]
#[case::billed_by_its_rates_too(Some("UltraSSD_LRS"), None, 100, None)]
fn an_azure_disk_costs_its_tier(#[case] name: Option<&str>, #[case] iops: Option<NonZero<u32>>, #[case] gibibytes: u64, #[case] want: Option<(&str, Period)>) -> Outcome {
    online(Answers(azure), async |_| {
        let kind = name.map(|name| DiskKind { name: name.to_owned(), iops, throughput: None });
        let bytes = NonZero::new(gibibytes << 30).ok_or("a size")?;
        assert_priced(&subscription()?, Order::Disk(disks::Request { bytes, kind: kind.as_ref(), snapshot: None }), want.map(|(amount, period)| (amount, Measure::Item, period))).await
    })
}

#[rstest]
#[case::snapshot_by_the_bytes_it_stores(Order::Snapshot, ("0.05", Measure::Gibibyte, Period::Month))]
#[case::address(Order::Address(AddressFamily::Ipv4), ("0.005", Measure::Item, Period::Hour))]
fn azure_orders_cost_the_meter_of_their_own_product(#[case] order: Order<'static>, #[case] (amount, measure, period): (&str, Measure, Period)) -> Outcome {
    online(Answers(azure), async |_| {
        let estimate = subscription()?.estimate(order, "2026-12-24T00:00:00Z".parse()?).await?;
        let prices = estimate.prices.iter().map(|price| (price.amount, price.measure, price.period)).collect::<Vec<_>>();
        assert_eq!((prices, estimate.is_complete()), (vec![(amount.parse::<Decimal>()?, measure, period)], true), "{order}");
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
        let order = Order::Disk(disks::Request { bytes: const { NonZero::new(50 << 30).unwrap() }, kind: None, snapshot: None });
        assert_priced(&team, order, Some(("0.0075", Measure::Item, Period::Hour))).await
    })
}
