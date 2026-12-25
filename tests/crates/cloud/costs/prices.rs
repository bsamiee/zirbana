#![cfg(target_os = "linux")]

use core::assert_matches;

use jiff::Timestamp;
use reqwest::Url;
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts::{ProviderError, aws, digitalocean};
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, online};
use zirbana_costs::prices::Charge::{Cap, Usage};
use zirbana_costs::prices::Measure::{Gibibyte, Gigabyte, Item};
use zirbana_costs::prices::Period::{Hour, Month, Second};
use zirbana_costs::prices::aws::on_demand;
use zirbana_costs::prices::azure::hourly;
use zirbana_costs::prices::digitalocean::skus;
use zirbana_costs::prices::{Charge, Listing, Measure, Period, Product};

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [AWS]

fn aws(request: &Request<Bytes>) -> Option<Value> {
    let product = |attributes: Value, rates: &[(&str, &str, &str, [&str; 2], Value)]| {
        let dimensions = rates.iter().map(|(code, description, unit, [first, last], price)| {
            let rate = json!({ "rateCode": code, "description": description, "beginRange": first, "endRange": last, "unit": unit, "pricePerUnit": price, "appliesTo": [] });
            ((*code).to_owned(), rate)
        });
        json!({ "product": { "attributes": attributes }, "terms": { "OnDemand": { "term": { "priceDimensions": dimensions.collect::<Value>(), "termAttributes": {} } } } })
    };
    let every = ["0", "Inf"];
    let listed = [
        product(json!({ "instanceType": "m7i.large", "marketoption": "OnDemand" }), &[(
            "7WQJU8VNG6NNBSMY",
            "$0.12075 per On Demand Linux m7i.large Instance Hour",
            "Hrs",
            every,
            json!({ "USD": "0.1207500000" }),
        )]),
        product(json!({ "instanceType": "p5.4xlarge", "marketoption": "CapacityBlock" }), &[(
            "CBQN79WYWXSTFZY9",
            "$0.00 per Capacity Block Linux p5.4xlarge Instance Hour",
            "Hrs",
            every,
            json!({ "USD": "0.0000000000" }),
        )]),
        product(json!({ "instanceType": "p5.4xlarge", "marketoption": "OnDemand" }), &[(
            "EQWPDZWJ3QG5C3ZN",
            "$8.60 per On Demand Linux p5.4xlarge Instance Hour",
            "Hrs",
            every,
            json!({ "USD": "8.6000000000" }),
        )]),
        product(json!({ "volumeApiName": "gp2" }), &[("WHD78M63XVBREKT5", "$0.119 per GB-month of General Purpose SSD (gp2) provisioned storage", "GB-Mo", every, json!({ "USD": "0.1190000000" }))]),
        product(json!({ "volumeApiName": "io2" }), &[(
            "MUNZK7A9YJRC4V3F",
            "$0.149 per GB-month of Provisioned IOPS SSD (io2) provisioned storage",
            "GB-month",
            every,
            json!({ "USD": "0.1490000000" }),
        )]),
        product(json!({ "instanceType": "db.m7g.large" }), &[("2ZTA9Y8J7C4YFWA7", "€0.19737151 per RDS db.m7g.large Single-AZ instance hour", "Hrs", every, json!({ "EUR": "0.1973715100" }))]),
        product(json!({ "cacheEngine": "Redis" }), &[("UTUV4H6EJG5SMP4R", "$0.151 per GB-hour for Redis data storage", "GB-Hours", every, json!({ "USD": "0.1510000000" }))]),
        product(json!({ "databaseEngine": "Aurora PostgreSQL" }), &[("9HGWRETHT4R5U2VU", "$0.07 per Aurora Capacity Unit hour", "ACU-Hr", every, json!({ "USD": "0.0700000000" }))]),
        product(json!({ "volumeType": "Standard" }), &[
            ("PGHJ3S3EYE", "first 50 TB", "GB-Mo", ["0", "51200"], json!({ "USD": "0.0245000000" })),
            ("D42MF2PVJS", "next 450 TB", "GB-Mo", ["51200", "512000"], json!({ "USD": "0.0235000000" })),
            ("PXJDJ3YRG3", "over 500 TB", "GB-Mo", ["512000", "Inf"], json!({ "USD": "0.0225000000" })),
        ]),
    ];
    let query = str::from_utf8(request.body()).ok()?.parse::<Value>().ok()?;
    let filters = query.get("Filters")?.as_array()?;
    let is_asked = |row: &&Value| filters.iter().all(|filter| filter.get("Field").and_then(Value::as_str).and_then(|field| row.pointer("/product/attributes")?.get(field)) == filter.get("Value"));
    let first = query.get("NextToken").and_then(Value::as_str).map_or(Some(0), |token| token.parse::<usize>().ok())?;
    let mut rows = listed.iter().filter(is_asked).skip(first);
    let page = rows.next().map(Value::to_string);
    Some(json!({ "FormatVersion": "aws_v1", "PriceList": page.into_iter().collect::<Vec<_>>(), "NextToken": rows.next().map(|_| (first + 1).to_string()) }))
}

// --- [AZURE]

fn azure(request: &Request<Bytes>) -> Option<Value> {
    let meter = |[service, product, sku, name, size]: [&str; 5], since: &str, unit: &str, tier: f64, price: f64| {
        json!({
            "serviceName": service, "productName": product, "skuName": sku, "meterName": name, "armSkuName": size, "skuId": sku, "meterId": name,
            "armRegionName": "westeurope", "priceType": "Consumption",
            "effectiveStartDate": since, "currencyCode": "USD", "unitOfMeasure": unit, "tierMinimumUnits": tier, "retailPrice": price,
        })
    };
    let (machine, spot) = (["Virtual Machines", "Virtual Machines Dsv5 Series", "Standard_D2s_v5", "D2s v5", "Standard_D2s_v5"], [
        "Virtual Machines",
        "Virtual Machines Dsv5 Series",
        "Standard_D2s_v5 Spot",
        "D2s v5 Spot",
        "Standard_D2s_v5",
    ]);
    let (server, storage) = ("Azure Database for PostgreSQL", "Azure Database for PostgreSQL Flex Server Storage");
    let watcher = ["Automation", "Process Automation", "Basic", "Watcher", ""];
    let listed = [
        meter(machine, "2021-11-01T00:00:00Z", "1 Hour", 0.0, 0.115),
        meter(machine, "2027-02-01T00:00:00Z", "1 Hour", 0.0, 0.125),
        meter(spot, "2026-02-01T00:00:00Z", "1 Hour", 0.0, 0.021_252),
        meter([server, "Azure Database for PostgreSQL Flexible Server General Purpose Ddsv5 Series Compute", "2 vCore", "vCore", "Standard_D2ds_v5"], "2023-03-01T00:00:00Z", "1 Hour", 0.0, 0.212),
        meter([server, storage, "Storage", "Storage Data Stored", "Storage"], "2021-06-01T00:00:00Z", "1 GB/Month", 0.0, 0.1369),
        meter(["Storage", "Azure Premium SSD v2", "Premium LRS", "Premium LRS Provisioned Capacity", ""], "2022-11-01T00:00:00Z", "1 GiB/Hour", 0.0, 0.000_13),
        meter(watcher, "2017-09-01T00:00:00Z", "1 Hour", 0.0, 0.0),
        meter(watcher, "2017-09-01T00:00:00Z", "1 Hour", 744.0, 0.002),
    ];
    let address = Url::parse("https://prices.azure.com").ok()?.join(&request.uri().to_string()).ok()?;
    let (_, filter) = address.query_pairs().find(|(name, _)| name == "$filter")?;
    let terms = filter.split(" and ").map(|term| term.split_once(" eq ")).collect::<Option<Vec<_>>>()?;
    let is_asked = |row: &&Value| {
        terms.iter().all(|(field, value)| {
            let lowered = field.strip_prefix("tolower(").and_then(|field| field.strip_suffix(')'));
            let held = row.get(lowered.unwrap_or(field)).and_then(Value::as_str).unwrap_or_default();
            let held = lowered.map_or_else(|| held.to_owned(), |_| held.to_ascii_lowercase());
            value.trim_matches('\'') == held
        })
    };
    Some(json!({ "Items": listed.iter().filter(is_asked).collect::<Vec<_>>(), "NextPageLink": null }))
}

// --- [DIGITALOCEAN]

fn digitalocean(request: &Request<Bytes>) -> Option<Value> {
    let sku = |id: &str, attributes: Value, prices: Value| json!({ "sku": id, "attributes": attributes, "prices": prices });
    let small = sku(
        "1-DR-DROPL-00105",
        json!([{ "name": "size_slug", "value": "s-1vcpu-1gb" }]),
        json!([{ "currency": "USD", "unit": "ITEM_PER_SECOND", "rate": "0.0000024801587302", "monthly_cap": "6.00" }]),
    );
    let fifth = sku("1-DR-DROPL-00641", json!([{ "name": "vcpu", "value": "2" }]), json!([{ "currency": "USD", "unit": "ITEM_PER_SECOND", "rate": "0.000021188023", "monthly_cap": "56.75" }]));
    let page = |skus: &[Value], next: &str| Some(json!({ "skus": skus, "next_page_token": next }));
    let is_second = request.uri().query().is_some_and(|query| query.contains("page_token=second"));
    match request.uri().path().strip_prefix("/v2/catalog/product-groups/")?.strip_suffix("/skus")? {
        "droplets" if is_second => page(&[fifth], ""),
        "droplets" => page(&[small], "second"),
        "droplet-v5" => page(&[fifth], ""),
        "volume-volumes" => page(&[sku("1-SP-BLOCK-VOLUM", json!([]), json!([{ "currency": "USD", "unit": "GIB_PER_HOUR", "rate": "0.00015", "monthly_cap": "0.10" }]))], ""),
        "droplet-snapshots" => page(&[sku("1-DR-DROPL-0SNAP", json!([]), json!([{ "currency": "USD", "unit": "GB_PER_HOUR", "rate": "0.00009", "monthly_cap": "0.06" }]))], ""),
        "container-registry" => page(&[sku("1-CN-0DOCR-PSTRT", json!([]), json!([{ "currency": "USD", "unit": "ITEM_PER_HOUR", "rate": "0", "monthly_cap": "0.00" }]))], ""),
        "droplet-backups" => page(&[sku("1-DR-DROPL-0BKUP", json!([]), json!([{ "currency": "USD", "unit": "PERCENTAGE_PER_ITEM", "rate": "5" }]))], ""),
        "secrets-manager" => {
            let limit = |name: &str, value: &str| json!({ "name": name, "value": value, "unit": "ITEM" });
            let paid = json!({ "currency": "USD", "unit": "ITEM_PER_SECOND", "rate": "0.000000165344", "monthly_cap": "0.40", "price_attributes": [limit("min", "26")] });
            let free = json!({ "currency": "USD", "unit": "ITEM_PER_SECOND", "rate": "0", "monthly_cap": "0.00", "price_attributes": [limit("max", "25"), limit("min", "1")] });
            page(&[sku("1-DO-SMANG-SG001", json!([]), json!([paid, free]))], "")
        }
        _ => None,
    }
}

// --- [ASSERTIONS]

#[track_caller]
fn assert_quoted(listing: &Listing, subject: &str, sells: impl Fn(&Product) -> bool, prices: &[(&str, &str, Charge, Measure, Period)], unread: &[&str]) -> Outcome {
    let (quoted, warnings) = listing.quote(subject, sells);
    let quoted = quoted.iter().map(|price| (price.amount, price.currency.as_str(), price.charge, price.measure, price.period)).collect::<Vec<_>>();
    let listed =
        prices.iter().map(|&(amount, currency, charge, measure, period)| Ok((amount.parse::<Decimal>()?, currency, charge, measure, period))).collect::<Result<Vec<_>, rust_decimal::Error>>()?;
    assert_eq!((quoted, warnings), (listed, unread.iter().map(|&line| line.to_owned()).collect::<Vec<_>>()), "{subject}");
    Ok(())
}

async fn frankfurt(address: &str, terms: &[(&str, &str)]) -> Listing {
    let config = aws::connect(aws::Credential::Key { id: "testing", secret: "testing", session_token: None }, Some("eu-central-1")).await;
    on_demand(&config.into_builder().endpoint_url(address).build(), "AmazonEC2", terms.iter().copied()).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::instance_by_the_hour(("instanceType", "m7i.large"), &[("0.12075", "USD", Usage, Item, Hour)], &[])]
#[case::capacity_block_is_no_plain_rate(("instanceType", "p5.4xlarge"), &[("8.60", "USD", Usage, Item, Hour)], &[])]
#[case::sovereign_partition_charges_euros(("instanceType", "db.m7g.large"), &[("0.19737151", "EUR", Usage, Item, Hour)], &[])]
#[case::disk_by_the_month(("volumeApiName", "gp2"), &[("0.119", "USD", Usage, Gibibyte, Month)], &[])]
#[case::disk_by_the_month_spelled_out(("volumeApiName", "io2"), &[("0.149", "USD", Usage, Gibibyte, Month)], &[])]
#[case::stored_data_by_the_hour(("cacheEngine", "Redis"), &[("0.151", "USD", Usage, Gibibyte, Hour)], &[])]
#[case::capacity_units_are_named(("databaseEngine", "Aurora PostgreSQL"), &[], &[
    "AWS failed to read a price: $0.07 per Aurora Capacity Unit hour (9HGWRETHT4R5U2VU): 0.0700000000 USD per ACU-Hr from 0 to Inf",
])]
#[case::tiers_are_named(("volumeType", "Standard"), &[], &[
    "AWS failed to read a price: next 450 TB (D42MF2PVJS): 0.0235000000 USD per GB-Mo from 51200 to 512000",
    "AWS failed to read a price: first 50 TB (PGHJ3S3EYE): 0.0245000000 USD per GB-Mo from 0 to 51200",
    "AWS failed to read a price: over 500 TB (PXJDJ3YRG3): 0.0225000000 USD per GB-Mo from 512000 to Inf",
])]
#[case::unlisted(("instanceType", "mac2.metal"), &[], &["The catalog names no price for mac2.metal"])]
fn aws_charges_what_its_price_list_states(#[case] term: (&str, &str), #[case] prices: &[(&str, &str, Charge, Measure, Period)], #[case] unread: &[&str]) -> Outcome {
    online(Answers(aws), async |internet| assert_quoted(&frankfurt(&internet.address, &[term]).await, term.1, |_| true, prices, unread))
}

#[test]
fn a_whole_listing_tells_nothing_sold_from_a_rate_it_cannot_read() -> Outcome {
    online(Answers(aws), async |internet| {
        let unsold = frankfurt(&internet.address, &[("volumeApiName", "gp9")]).await.prices();
        assert_matches!(unsold.as_deref(), Ok([]), "no volume of this kind is sold");
        let tiered = frankfurt(&internet.address, &[("volumeType", "Standard")]).await.prices();
        assert_matches!(tiered, Err(ProviderError::Sdk { operation: "read a price", .. }), "storage is sold in tiers");
        Ok(())
    })
}

#[rstest]
#[case::machine_in_any_letter_case("Virtual Machines", Some("standard_D2S_v5"), "Standard_D2s_v5", &[("0.115", "USD", Usage, Item, Hour)], &[])]
#[case::spot_is_a_product_of_its_own("Virtual Machines", Some("Standard_D2s_v5"), "Standard_D2s_v5 Spot", &[("0.021252", "USD", Usage, Item, Hour)], &[])]
#[case::database("Azure Database for PostgreSQL", Some("Standard_D2ds_v5"), "2 vCore", &[("0.212", "USD", Usage, Item, Hour)], &[])]
#[case::disk_capacity("Storage", None, "Premium LRS", &[("0.00013", "USD", Usage, Gibibyte, Hour)], &[])]
#[case::month_is_named("Azure Database for PostgreSQL", None, "Storage", &[], &[
    concat!(
        "Azure failed to read a price: Azure Database for PostgreSQL Flex Server Storage / Storage / Storage Data Stored ",
        "(Storage, meter Storage Data Stored, effective 2021-06-01T00:00:00Z): 0.1369 USD per 1 GB/Month from 0",
    ),
])]
#[case::tiers_are_named("Automation", None, "Basic", &[], &[
    "Azure failed to read a price: Process Automation / Basic / Watcher (Basic, meter Watcher, effective 2017-09-01T00:00:00Z): 0 USD per 1 Hour from 0",
    "Azure failed to read a price: Process Automation / Basic / Watcher (Basic, meter Watcher, effective 2017-09-01T00:00:00Z): 0.002 USD per 1 Hour from 744",
])]
#[case::unlisted("Virtual Machines", Some("Standard_D2s_v9"), "Standard_D2s_v9", &[], &["The catalog names no price for Standard_D2s_v9"])]
fn azure_charges_what_its_retail_prices_state(
    #[case] service: &str,
    #[case] size: Option<&str>,
    #[case] sku: &str,
    #[case] prices: &[(&str, &str, Charge, Measure, Period)],
    #[case] unread: &[&str],
) -> Outcome {
    online(Answers(azure), async |_| {
        let listing = hourly(service, "WestEurope", size, "2026-12-24T00:00:00Z".parse::<Timestamp>()?).await;
        assert_quoted(&listing, sku, |product| product.has("skuName", sku), prices, unread)
    })
}

#[rstest]
#[case::droplet(&["droplets"], &[("size_slug", "s-1vcpu-1gb")], &[("0.0000024801587302", "USD", Usage, Item, Second), ("6", "USD", Cap, Item, Month)], &[])]
#[case::sku_of_two_groups_once(&["droplets", "droplet-v5"], &[("vcpu", "2")], &[("0.000021188023", "USD", Usage, Item, Second), ("56.75", "USD", Cap, Item, Month)], &[])]
#[case::volume_in_gibibytes(&["volume-volumes"], &[], &[("0.00015", "USD", Usage, Gibibyte, Hour), ("0.1", "USD", Cap, Gibibyte, Month)], &[])]
#[case::snapshot_in_gigabytes(&["droplet-snapshots"], &[], &[("0.00009", "USD", Usage, Gigabyte, Hour), ("0.06", "USD", Cap, Gigabyte, Month)], &[])]
#[case::free_plan_has_no_cap(&["container-registry"], &[], &[("0", "USD", Usage, Item, Hour)], &[])]
#[case::percentage_is_named(&["droplet-backups"], &[], &[], &["DigitalOcean failed to read a price: 1-DR-DROPL-0BKUP: 5 USD per PERCENTAGE_PER_ITEM"])]
#[case::tiers_are_named(&["secrets-manager"], &[], &[], &[
    "DigitalOcean failed to read a price: 1-DO-SMANG-SG001: 0.000000165344 USD per ITEM_PER_SECOND, min 26",
    "DigitalOcean failed to read a price: 1-DO-SMANG-SG001: 0 USD per ITEM_PER_SECOND, max 25, min 1",
])]
#[case::unlisted(&["droplets"], &[("size_slug", "s-64vcpu-1gb")], &[], &["The catalog names no price for the selection"])]
fn digitalocean_charges_what_its_catalog_states(
    #[case] groups: &[&str],
    #[case] attributes: &[(&str, &str)],
    #[case] prices: &[(&str, &str, Charge, Measure, Period)],
    #[case] unread: &[&str],
) -> Outcome {
    online(Answers(digitalocean), async |_| {
        let listing = skus(&digitalocean::Client::connect("token")?, groups).await;
        assert_quoted(&listing, "the selection", |product| attributes.iter().all(|(name, value)| product.has(name, value)), prices, unread)
    })
}

#[test]
fn a_group_that_fails_leaves_the_prices_of_the_others() -> Outcome {
    online(Answers(digitalocean), async |_| {
        let listing = skus(&digitalocean::Client::connect("token")?, &["unknown", "volume-volumes"]).await;
        assert_matches!(&listing.failure, Some(ProviderError::Answered { status, .. }) if status.as_u16() == 404, "the unknown group is named");
        let amounts = listing.products.iter().flat_map(|product| &product.prices).map(|price| price.amount).collect::<Vec<_>>();
        assert_eq!(amounts, [Decimal::new(15, 5), Decimal::new(10, 2)], "the volume keeps its prices");
        Ok(())
    })
}
