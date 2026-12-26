#![cfg(target_os = "linux")]

use core::assert_matches;
use std::collections::BTreeMap;

use jiff::Timestamp;
use reqwest::Url;
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts::{ProviderError, aws, aws_sdk::AccessKey, digitalocean};
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, online};
use zirbana_costs::prices::Charge::{Cap, Usage};
use zirbana_costs::prices::Measure::{Gibibyte, Gigabyte, Item};
use zirbana_costs::prices::Period::{Hour, Month, Second};
use zirbana_costs::prices::{Charge, Listing, Measure, Period, Product, azure};
use zirbana_costs::{prices::aws::on_demand, prices::digitalocean::skus};

// --- [TYPES] ---------------------------------------------------------------------------

type ExpectedRate<'text> = (&'text str, &'text str, Charge, Measure, Period);

// --- [FIXTURES] ------------------------------------------------------------------------

fn aws(request: &Request<Bytes>) -> Option<Value> {
    let product = |(field, sold, market, unit, currency, tiers): (&str, &str, &str, &str, &str, &[[&str; 3]])| {
        let dimensions = tiers.iter().map(|[first, last, price]| {
            let rate = json!({ "rateCode": first, "description": sold, "beginRange": first, "endRange": last, "unit": unit, "pricePerUnit": { currency: price }, "appliesTo": [] });
            ((*first).to_owned(), rate)
        });
        let attributes = [(field, sold), ("marketoption", market)].into_iter().filter(|(_, value)| !value.is_empty()).collect::<BTreeMap<_, _>>();
        json!({ "product": { "attributes": attributes }, "terms": { "OnDemand": { "term": { "priceDimensions": dimensions.collect::<Value>(), "termAttributes": {} } } } })
    };
    let listed = [
        ("instanceType", "p5.4xlarge", "CapacityBlock", "Hrs", "USD", [["0", "Inf", "0.0000000000"]].as_slice()),
        ("instanceType", "p5.4xlarge", "OnDemand", "Hrs", "USD", &[["0", "Inf", "8.6000000000"]]),
        ("instanceType", "db.m7g.large", "", "Hrs", "EUR", &[["0", "Inf", "0.1973715100"]]),
        ("volumeApiName", "gp2", "", "GB-Mo", "USD", &[["0", "Inf", "0.1190000000"]]),
        ("cacheEngine", "Redis", "", "GB-Hours", "USD", &[["0", "Inf", "0.1510000000"]]),
        ("databaseEngine", "Aurora PostgreSQL", "", "ACU-Hr", "USD", &[["0", "Inf", "0.0700000000"]]),
        ("volumeType", "Standard", "", "GB-Mo", "USD", &[["0", "51200", "0.0245000000"], ["51200", "Inf", "0.0235000000"]]),
    ];
    let query = str::from_utf8(request.body()).ok()?.parse::<Value>().ok()?;
    let filters = query.get("Filters")?.as_array()?;
    let matches_filter = |row: &Value| filters.iter().all(|filter| filter.get("Field").and_then(Value::as_str).and_then(|field| row.pointer("/product/attributes")?.get(field)) == filter.get("Value"));
    let first = query.get("NextToken").and_then(Value::as_str).map_or(Some(0), |token| token.parse::<usize>().ok())?;
    let mut rows = listed.into_iter().map(product).filter(matches_filter).skip(first);
    let page = rows.next().map(|row| row.to_string());
    Some(json!({ "FormatVersion": "aws_v1", "PriceList": page.into_iter().collect::<Vec<_>>(), "NextToken": rows.next().map(|_| (first + 1).to_string()) }))
}

fn azure(request: &Request<Bytes>) -> Option<Value> {
    let listed = [
        ("Virtual Machines", "Standard_D2s_v5", "Standard_D2s_v5", "2021-11-01T00:00:00Z", "1 Hour", 0.0, 0.115),
        ("Virtual Machines", "Standard_D2s_v5", "Standard_D2s_v5", "2027-02-01T00:00:00Z", "1 Hour", 0.0, 0.125),
        ("Virtual Machines", "Standard_D2s_v5 Spot", "Standard_D2s_v5", "2026-02-01T00:00:00Z", "1 Hour", 0.0, 0.021_252),
        ("Storage", "Premium LRS", "", "2022-11-01T00:00:00Z", "1 GiB/Hour", 0.0, 0.000_13),
        ("Storage", "P10 LRS Disk", "", "2019-09-01T00:00:00Z", "1/Month", 0.0, 21.68),
        ("Storage", "Backup LRS", "", "2021-06-01T00:00:00Z", "1 GB/Month", 0.0, 0.1369),
        ("Automation", "Basic", "", "2017-09-01T00:00:00Z", "1 Hour", 0.0, 0.0),
        ("Automation", "Basic", "", "2017-09-01T00:00:00Z", "1 Hour", 744.0, 0.002),
    ];
    let rows = listed.map(|(service, sku, size, since, unit, tier, price)| {
        json!({
            "serviceName": service, "productName": service, "skuName": sku, "meterName": sku, "armSkuName": size, "skuId": sku, "meterId": sku, "armRegionName": "westeurope",
                "priceType": "Consumption",
            "effectiveStartDate": since, "currencyCode": "USD", "unitOfMeasure": unit, "tierMinimumUnits": tier, "retailPrice": price,
        })
    });
    let address = Url::parse("https://prices.azure.com").ok()?.join(&request.uri().to_string()).ok()?;
    let (_, filter) = address.query_pairs().find(|(name, _)| name == "$filter")?;
    let terms = filter.split(" and ").map(|term| term.split_once(" eq ")).collect::<Option<Vec<_>>>()?;
    let matches_filter = |row: &&Value| {
        terms.iter().all(|(field, value)| {
            let lowered = field.strip_prefix("tolower(").and_then(|field| field.strip_suffix(')'));
            let held = row.get(lowered.unwrap_or(field)).and_then(Value::as_str).unwrap_or_default();
            value.trim_matches('\'') == if lowered.is_some() { held.to_ascii_lowercase() } else { held.to_owned() }
        })
    };
    Some(json!({ "Items": rows.iter().filter(matches_filter).collect::<Vec<_>>(), "NextPageLink": null }))
}

fn digitalocean(request: &Request<Bytes>) -> Option<Value> {
    let price = |unit: &str, rate: &str, cap: &str| json!({ "currency": "USD", "unit": unit, "rate": rate, "monthly_cap": cap });
    let sku = |id: &str, size: &str, prices: Value| json!({ "sku": id, "attributes": [{ "name": "size_slug", "value": size }], "prices": prices });
    let page = |skus: Value, next: &str| Some(json!({ "skus": skus, "next_page_token": next }));
    let large = || json!([sku("1-DR-DROPL-00641", "c5-2vcpu", json!([price("ITEM_PER_SECOND", "0.000021188023", "56.75")]))]);
    let is_second = request.uri().query().is_some_and(|query| query.contains("page_token=second"));
    match request.uri().path().strip_prefix("/v2/catalog/product-groups/")?.strip_suffix("/skus")? {
        "droplets" if is_second => page(large(), ""),
        "droplets" => page(json!([sku("1-DR-DROPL-00105", "s-1vcpu-1gb", json!([price("ITEM_PER_SECOND", "0.0000024801587302", "6.00")]))]), "second"),
        "droplet-v5" => page(large(), ""),
        "volume-volumes" => page(json!([sku("1-SP-BLOCK-VOLUM", "", json!([price("GIB_PER_HOUR", "0.00015", "0.10")]))]), ""),
        "droplet-snapshots" => page(json!([sku("1-DR-DROPL-0SNAP", "", json!([price("GB_PER_HOUR", "0.00009", "0.06")]))]), ""),
        "container-registry" => page(json!([sku("1-CN-0DOCR-PSTRT", "", json!([price("ITEM_PER_HOUR", "0", "0.00")]))]), ""),
        "droplet-backups" => page(json!([sku("1-DR-DROPL-0BKUP", "", json!([price("PERCENTAGE_PER_ITEM", "5", "0.00")]))]), ""),
        "secrets-manager" => {
            let tier = |limit: &str, count: &str, rate: &str| {
                json!({ "currency": "USD", "unit": "ITEM_PER_SECOND", "rate": rate, "monthly_cap": "0.40",
                "price_attributes": [{ "name": limit, "value": count, "unit": "ITEM" }] })
            };
            page(json!([sku("1-DO-SMANG-SG001", "", json!([tier("min", "26", "0.000000165344"), tier("max", "25", "0")]))]), "")
        }
        _ => None,
    }
}

async fn frankfurt(address: &str, term: (&str, &str)) -> Listing {
    let config = aws::connect(aws::Credential::Key(AccessKey { id: "testing", secret: "testing", session_token: None }), Some("eu-central-1")).await;
    on_demand(&config.into_builder().endpoint_url(address).build(), "AmazonEC2", [term]).await
}

#[track_caller]
fn assert_quoted(listing: &Listing, subject: &str, sells: impl Fn(&Product) -> bool, prices: &[ExpectedRate<'_>]) -> Outcome {
    let (quoted, warnings) = listing.quote(subject, sells);
    let quoted = quoted.iter().map(|price| (price.amount, price.currency.as_str(), price.charge, price.measure, price.period)).collect::<Vec<_>>();
    let stated = prices.iter().map(|&(amount, currency, charge, measure, period)| Ok((amount.parse::<Decimal>()?, currency, charge, measure, period)));
    assert_eq!((quoted, warnings.is_empty()), (stated.collect::<Outcome<Vec<_>>>()?, !prices.is_empty()), "{subject} with its price, or with a reason: {warnings:?}");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::capacity_block_excluded(("instanceType", "p5.4xlarge"), &[("8.60", "USD", Usage, Item, Hour)])]
#[case::sovereign_partition_charges_euros(("instanceType", "db.m7g.large"), &[("0.19737151", "EUR", Usage, Item, Hour)])]
#[case::disk_by_the_month(("volumeApiName", "gp2"), &[("0.119", "USD", Usage, Gibibyte, Month)])]
#[case::stored_data_by_the_hour(("cacheEngine", "Redis"), &[("0.151", "USD", Usage, Gibibyte, Hour)])]
#[case::unknown_unit(("databaseEngine", "Aurora PostgreSQL"), &[])]
#[case::tiers(("volumeType", "Standard"), &[])]
#[case::unlisted(("instanceType", "mac2.metal"), &[])]
fn aws_quotes_rates_from_its_price_list(#[case] term: (&str, &str), #[case] prices: &[ExpectedRate<'_>]) -> Outcome {
    online(Answers(aws), async |internet| assert_quoted(&frankfurt(&internet.address, term).await, term.1, |_| true, prices))
}

#[test]
fn the_full_catalog_distinguishes_missing_products_from_unsupported_rates() -> Outcome {
    online(Answers(aws), async |internet| {
        assert_matches!(frankfurt(&internet.address, ("volumeApiName", "gp9")).await.prices().as_deref(), Ok([]), "no volume of this kind is sold");
        assert_matches!(frankfurt(&internet.address, ("volumeType", "Standard")).await.prices(), Err(ProviderError::Sdk { .. }), "storage is sold in tiers");
        Ok(())
    })
}

#[rstest]
#[case::today_in_any_letter_case("Virtual Machines", Some(("armSkuName", "standard_D2S_v5")), "Standard_D2s_v5", &[("0.115", "USD", Usage, Item, Hour)])]
#[case::spot_is_a_product_of_its_own("Virtual Machines", Some(("armSkuName", "Standard_D2s_v5")), "Standard_D2s_v5 Spot", &[("0.021252", "USD", Usage, Item, Hour)])]
#[case::disk_capacity("Storage", None, "Premium LRS", &[("0.00013", "USD", Usage, Gibibyte, Hour)])]
#[case::disk_of_one_tier("Storage", Some(("meterName", "P10 LRS Disk")), "P10 LRS Disk", &[("21.68", "USD", Usage, Item, Month)])]
#[case::another_measure("Storage", None, "Backup LRS", &[])]
#[case::tiers("Automation", None, "Basic", &[])]
#[case::unlisted("Virtual Machines", Some(("armSkuName", "Standard_D2s_v9")), "Standard_D2s_v9", &[])]
fn azure_quotes_rates_from_its_retail_catalog(#[case] service: &str, #[case] attribute: Option<(&str, &str)>, #[case] sku: &str, #[case] prices: &[ExpectedRate<'_>]) -> Outcome {
    online(Answers(azure), async |_| {
        let listing = azure::on_demand(service, "WestEurope", attribute, "2026-12-24T00:00:00Z".parse::<Timestamp>()?).await;
        assert_quoted(&listing, sku, |product| product.has("skuName", sku), prices)
    })
}

#[rstest]
#[case::droplet(&["droplets"], "s-1vcpu-1gb", &[("0.0000024801587302", "USD", Usage, Item, Second), ("6", "USD", Cap, Item, Month)])]
#[case::sku_of_two_groups_once(&["droplets", "droplet-v5"], "c5-2vcpu", &[("0.000021188023", "USD", Usage, Item, Second), ("56.75", "USD", Cap, Item, Month)])]
#[case::volume_in_gibibytes(&["volume-volumes"], "", &[("0.00015", "USD", Usage, Gibibyte, Hour), ("0.1", "USD", Cap, Gibibyte, Month)])]
#[case::snapshot_in_gigabytes(&["droplet-snapshots"], "", &[("0.00009", "USD", Usage, Gigabyte, Hour), ("0.06", "USD", Cap, Gigabyte, Month)])]
#[case::free_plan_without_a_cap(&["container-registry"], "", &[("0", "USD", Usage, Item, Hour)])]
#[case::percentage(&["droplet-backups"], "", &[])]
#[case::tiers(&["secrets-manager"], "", &[])]
#[case::unlisted(&["droplets"], "s-64vcpu-1gb", &[])]
fn digitalocean_quotes_rates_from_its_sku_catalog(#[case] groups: &[&str], #[case] size: &str, #[case] prices: &[ExpectedRate<'_>]) -> Outcome {
    online(Answers(digitalocean), async |_| {
        let listing = skus(&digitalocean::Client::connect("token")?, groups).await;
        assert_quoted(&listing, size, |product| product.has("size_slug", size), prices)
    })
}

#[test]
fn digitalocean_keeps_prices_from_successful_groups() -> Outcome {
    online(Answers(digitalocean), async |_| {
        let listing = skus(&digitalocean::Client::connect("token")?, &["unknown", "volume-volumes"]).await;
        assert_eq!((listing.failure.is_some(), listing.products.len()), (true, 1), "the unknown group is named, and the volume keeps its price");
        Ok(())
    })
}
