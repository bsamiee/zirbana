#![cfg(target_os = "linux")]

use core::num::NonZero;

use jiff::Timestamp;
use reqwest::Url;
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts::{Location, azure, digitalocean};
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, online};
use zirbana_compute::disks::DiskKind;
use zirbana_compute::offers::Catalog;
use zirbana_costs::prices::{Measure, Period};

// --- [FIXTURES] ------------------------------------------------------------------------

fn retail(request: &Request<Bytes>) -> Option<Value> {
    let listed = [
        ("Premium SSD Managed Disks", "P6 LRS Disk", "1/Month", 11.2272),
        ("Premium SSD Managed Disks", "P10 LRS Disk", "1/Month", 21.68),
        ("Premium SSD Managed Disks", "P10 LRS Disk Mount", "1/Month", 1.183),
        ("Premium Page Blob", "P10 LRS Disk", "1/Month", 21.68),
        ("Standard HDD Managed Disks", "S4 LRS Disk", "1/Month", 1.536),
        ("Standard HDD Managed Disks", "S4 LRS Disk Operations", "10K", 0.0005),
        ("Standard SSD Managed Disks", "E80 ZRS Disk", "1/Month", 3686.4),
        ("Azure Premium SSD v2", "Premium LRS Provisioned Capacity", "1 GiB/Hour", 0.000_13),
    ];
    let address = Url::parse("https://prices.azure.com").ok()?.join(&request.uri().to_string()).ok()?;
    let (_, filter) = address.query_pairs().find(|(name, _)| name == "$filter")?;
    let asked = listed.into_iter().filter(|(product, meter, ..)| [product, meter].into_iter().all(|name| filter.contains(&format!("'{}'", name.to_ascii_lowercase()))));
    let rows = asked.map(|(product, meter, unit, price)| {
        json!({
            "productName": product, "skuName": meter, "skuId": meter, "meterName": meter, "meterId": meter, "armSkuName": "", "effectiveStartDate": "2019-09-01T00:00:00Z",
            "currencyCode": "USD", "unitOfMeasure": unit, "tierMinimumUnits": 0.0, "retailPrice": price,
        })
    });
    Some(json!({ "Items": rows.collect::<Value>(), "NextPageLink": null }))
}

async fn assert_priced(catalog: &dyn Catalog, kind: Option<DiskKind>, gibibytes: u64, want: Option<(&str, Period)>) -> Outcome {
    let bytes = gibibytes.checked_mul(1 << 30).and_then(NonZero::new).ok_or("a size")?;
    let found = catalog.disk_price(kind.as_ref(), bytes, "2026-12-24T00:00:00Z".parse::<Timestamp>()?).await?;
    let want = want.map(|(amount, period)| Ok::<_, rust_decimal::Error>((amount.parse::<Decimal>()?, Measure::Item, period))).transpose()?;
    assert_eq!(found.map(|price| (price.amount, price.measure, price.period)), want, "{gibibytes} GiB of {kind:?}");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::smallest_of_the_kind_ordered_without_one(None, None, 1, Some(("1.536", Period::Month)))]
#[case::whole_tier(Some("Premium_LRS"), None, 64, Some(("11.2272", Period::Month)))]
#[case::next_tier_past_a_whole_one(Some("premium_LRS"), None, 65, Some(("21.68", Period::Month)))]
#[case::last_tier(Some("StandardSSD_ZRS"), None, 32_767, Some(("3686.4", Period::Month)))]
#[case::past_the_last_tier(Some("StandardSSD_ZRS"), None, 32_769, None)]
#[case::by_the_gibibyte(Some("PremiumV2_LRS"), None, 100, Some(("0.013", Period::Hour)))]
#[case::with_iops_of_its_own(Some("PremiumV2_LRS"), NonZero::new(4_000), 100, None)]
#[case::billed_by_its_rates_too(Some("UltraSSD_LRS"), None, 100, None)]
fn an_azure_disk_costs_its_tier(#[case] name: Option<&str>, #[case] iops: Option<NonZero<u32>>, #[case] gibibytes: u64, #[case] want: Option<(&str, Period)>) -> Outcome {
    online(Answers(retail), async |_| {
        let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        let subscription = azure::Subscription { client, id: "prod".to_owned(), group: None, location: Location { region: Some("westeurope".to_owned()), zone: None } };
        assert_priced(&subscription, name.map(|name| DiskKind { name: name.to_owned(), iops, throughput: None }), gibibytes, want).await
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
        assert_priced(&team, None, 50, Some(("0.0075", Period::Hour))).await
    })
}
