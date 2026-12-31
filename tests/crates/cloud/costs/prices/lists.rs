use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::Timestamp;
use reqwest::Url;
use serde_json::{Value, json};
use zirbana_accounts::{Location, aws, aws_sdk::AccessKey, digitalocean};
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, online};
use zirbana_costs::prices::Measure::{self, Gibibyte, Gigabyte};
use zirbana_costs::prices::{Charge, PriceList, Query, azure::RetailPrices};
use zirbana_costs::rates::Period::{self, Hour, Month, Second};
use zirbana_costs::rates::{Currency, Rate};

use super::usage;

// --- [FIXTURES] ------------------------------------------------------------------------

const TODAY: &str = "2026-12-24T00:00:00Z";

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
        ("volumeApiName", "gp2", "", "GB-Mo", "USD", &[["0", "Inf", "0.1190000000"]]),
        ("volumeApiName", "gp3", "", "GB-Mo", "USD", &[["", "Inf", "0.0952000000"]]),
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
        ("Virtual Machines", "westeurope", "Standard_D2s_v5", "Standard_D2s_v5", "2021-11-01T00:00:00Z", "1 Hour", 0.0, 0.115),
        ("Virtual Machines", "westeurope", "Standard_D2s_v5", "Standard_D2s_v5", "2027-02-01T00:00:00Z", "1 Hour", 0.0, 0.125),
        ("Virtual Machines", "westeurope", "Standard_D2s_v5 Spot", "Standard_D2s_v5", "2026-02-01T00:00:00Z", "1 Hour", 0.0, 0.021_252),
        ("Storage", "westeurope", "Backup LRS", "", "2021-06-01T00:00:00Z", "1 GB/Month", 0.0, 0.1369),
        ("Storage", "northeurope", "Backup LRS", "", "2021-06-01T00:00:00Z", "1 GB/Month", 0.0, 0.11),
        ("Automation", "westeurope", "Basic", "", "2017-09-01T00:00:00Z", "1 Hour", 0.0, 0.0),
        ("Automation", "westeurope", "Basic", "", "2017-09-01T00:00:00Z", "1 Hour", 744.0, 0.002),
    ];
    let rows = listed.map(|(service, region, sku, size, since, unit, tier, price)| {
        json!({
            "serviceName": service, "productName": service, "skuName": sku, "meterName": sku, "armSkuName": size, "skuId": sku, "meterId": sku, "armRegionName": region,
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
        "droplet-snapshots" => page(json!([sku("1-DR-DROPL-0SNAP", "", json!([price("GB_PER_HOUR", "0.00009", "0.06")]))]), ""),
        "container-registry" => page(json!([sku("1-CN-0DOCR-PSTRT", "", json!([price("ITEM_PER_HOUR", "0", "0.00")]))]), ""),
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

async fn listed(prices: &impl PriceList, query: Query<'_>, at: &str) -> Outcome<Vec<Option<Charge>>> {
    let products = prices.products(query, at.parse::<Timestamp>()?).await?;
    Ok(products.iter().map(|product| product.price.as_ref().ok().map(|price| price.charge.clone())).collect())
}

fn capped(amount: &str, measure: Option<Measure>, period: Period, cap: &str) -> Outcome<Charge> {
    Ok(Charge::Usage { rate: Rate::new(amount.parse()?, Currency::USD, period)?.capped(cap.parse()?)?, measure })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn aws_lists_the_rates_on_demand_of_every_page() -> Outcome {
    online(Answers(aws), async |internet| {
        let config = aws::connect(aws::Credential::Key(AccessKey { id: "testing", secret: "testing", session_token: None }), Some("eu-central-1")).await;
        let account = aws::Account::new(&config.into_builder().endpoint_url(&internet.address).build(), Location::default());
        let found = async |term| listed(&account, Query { service: "AmazonEC2", terms: &[term], .. }, TODAY).await;
        assert_eq!(found(("instanceType", "p5.4xlarge")).await?, [Some(usage("8.6", None, Hour)?)], "a capacity block is no rate on demand");
        assert_eq!(found(("volumeApiName", "gp2")).await?, [Some(usage("0.119", Some(Gibibyte), Month)?)], "a GB of AWS has 2^30 bytes");
        assert_eq!(found(("volumeType", "Standard")).await?, [None], "the price of storage depends on its amount");
        let whole = listed(&account, Query { service: "AmazonEC2", .. }, TODAY).await?;
        assert_eq!(whole, [Some(usage("8.6", None, Hour)?), Some(usage("0.119", Some(Gibibyte), Month)?), None, None], "an entry nobody can read ends no list");
        Ok(())
    })
}

#[test]
fn azure_lists_the_rates_in_force_on_a_day() -> Outcome {
    online(Answers(azure), async |_| {
        let prices = RetailPrices::connect()?;
        let found = async |service, terms| listed(&prices, Query { service, region: Some("West Europe"), terms }, TODAY).await;
        let sizes = Query { service: "Virtual Machines", region: Some("West Europe"), terms: &[("armSkuName", "standard_D2S_v5")] };
        for (at, on_demand) in [(TODAY, "0.115"), ("2027-01-31T23:59:59Z", "0.115"), ("2027-02-01T00:00:00Z", "0.125")] {
            let servers = [Some(usage(on_demand, None, Hour)?), Some(usage("0.021252", None, Hour)?)];
            assert_eq!(listed(&prices, sizes, at).await?, servers, "on demand and Spot at {at}, from one client");
        }
        assert_eq!(found("Storage", &[]).await?, [Some(usage("0.1369", Some(Gibibyte), Month)?)], "a GB of Azure has 2^30 bytes");
        assert_eq!(found("Automation", &[]).await?, [Some(usage("0.002", None, Hour)?)], "the first 744 hours are free");
        let everywhere = prices.products(Query { service: "Storage", .. }, TODAY.parse()?).await?;
        let sold = everywhere.iter().map(|product| (product.regions.iter().flatten().join(","), product.price.as_ref().ok().map(|price| price.charge.clone())));
        let want = [("northeurope".to_owned(), Some(usage("0.11", Some(Gibibyte), Month)?)), ("westeurope".to_owned(), Some(usage("0.1369", Some(Gibibyte), Month)?))];
        assert_eq!(sold.collect::<Vec<_>>(), want, "one meter in two regions is two products");
        Ok(())
    })
}

#[test]
fn digitalocean_lists_rates_with_their_monthly_cap() -> Outcome {
    online(Answers(digitalocean), async |_| {
        let client = digitalocean::Client::connect("token")?;
        let found = async |service, terms| listed(&client, Query { service, terms, .. }, TODAY).await;
        let [small, large] = [capped("0.0000024801587302", None, Second, "6")?, capped("0.000021188023", None, Second, "56.75")?];
        assert_eq!(found("droplets", &[("size_slug", "c5-2vcpu")]).await?, [Some(large.clone())]);
        assert_eq!(found("droplets", &[]).await?, [Some(small), Some(large)], "both pages");
        assert_eq!(found("droplet-snapshots", &[]).await?, [Some(capped("0.00009", Some(Gigabyte), Hour, "0.06")?)], "a GB of DigitalOcean has 10^9 bytes");
        assert_eq!(found("container-registry", &[]).await?, [Some(usage("0", None, Hour)?)], "a cap of zero is none");
        assert_eq!(found("secrets-manager", &[]).await?, [Some(capped("0.000000165344", None, Second, "0.40")?)], "the first 25 are free");
        Ok(())
    })
}
