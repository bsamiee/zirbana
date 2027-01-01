use rstest::rstest;
use serde_json::json;
use zirbana_accounts::Provider;
use zirbana_accounts_tests::{Objects, Outcome, Shelf, accounts, online};
use zirbana_costs::prices::Measure::{self, Gibibyte, Gigabyte};
use zirbana_costs::prices::{PriceList, Query, Tier, UnitPrice, azure::RetailPrices};
use zirbana_costs::rates::Currency;
use zirbana_costs::rates::Period::{self, Hour, Month, Second};

use super::tiers;

// --- [VALUES] --------------------------------------------------------------------------

const TODAY: &str = "2026-12-24T00:00:00Z";

// --- [FIXTURES] ------------------------------------------------------------------------

fn unit(tiers: Outcome<Vec<Tier>>, measure: Option<Measure>, per: Period) -> Outcome<UnitPrice> { Ok(UnitPrice { currency: Currency::USD, measure, per: Some(per), tiers: tiers? }) }
fn usage(amount: &str, measure: Option<Measure>, per: Period) -> Outcome<UnitPrice> { unit(tiers(&[("0", amount)]), measure, per) }

fn capped(from: &str, amount: &str, measure: Option<Measure>, per: Period, cap: &str) -> Outcome<UnitPrice> {
    unit(tiers(&[(from, amount)]).and_then(|tiers| tiers.into_iter().map(|tier| Ok(Tier { monthly_cap: Some(cap.parse()?), ..tier })).collect()), measure, per)
}

fn list_aws(objects: &mut Objects) {
    let products = [
        (json!({ "instanceType": "p5.4xlarge", "marketoption": "CapacityBlock" }), "Hrs", [(0, "0.0000000000")].as_slice()),
        (json!({ "instanceType": "p5.4xlarge", "marketoption": "OnDemand" }), "Hrs", &[(0, "8.6000000000")]),
        (json!({ "volumeApiName": "gp2" }), "GB-Mo", &[(0, "0.1190000000")]),
        (json!({ "volumeType": "Standard" }), "GB-Mo", &[(0, "0.0245000000"), (51_200, "0.0235000000")]),
    ];
    products.into_iter().for_each(|(attributes, unit, tiers)| objects.publish_product("AmazonEC2", &attributes, unit, tiers));
    let unreadable = json!({ "description": "gp3", "unit": "GB-Mo", "beginRange": "", "pricePerUnit": { "USD": "0.0952000000" } });
    objects
        .stock("products/AmazonEC2/unreadable", &json!({ "product": { "attributes": { "volumeApiName": "gp3" } }, "terms": { "OnDemand": { "term": { "priceDimensions": { "1": unreadable } } } } }));
}

fn list_azure(objects: &mut Objects) {
    let meters = [
        ("Virtual Machines", "westeurope", "D2s v5", "2021-11-01T00:00:00Z", "1 Hour", [(0.0, 0.115)].as_slice()),
        ("Virtual Machines", "westeurope", "D2s v5", "2027-02-01T00:00:00Z", "1 Hour", &[(0.0, 0.125)]),
        ("Virtual Machines", "westeurope", "D2s v5 Spot", "2026-02-01T00:00:00Z", "1 Hour", &[(0.0, 0.021_252)]),
        ("Storage", "westeurope", "Backup LRS", "2021-06-01T00:00:00Z", "1 GB/Month", &[(0.0, 0.1369)]),
        ("Storage", "northeurope", "Backup LRS", "2021-06-01T00:00:00Z", "1 GB/Month", &[(0.0, 0.11)]),
        ("Automation", "westeurope", "Basic", "2017-09-01T00:00:00Z", "1 Hour", &[(0.0, 0.0), (744.0, 0.002)]),
    ];
    for (service, region, meter, since, unit, tiers) in meters {
        let named = json!({ "serviceName": service, "productName": service, "armRegionName": region, "meterName": meter, "armSkuName": "Standard_D2s_v5", "effectiveStartDate": since });
        objects.publish_meter(&named, unit, tiers);
    }
}

fn list_digitalocean(objects: &mut Objects) {
    objects.publish_rate("droplets", "1-DR-DROPL-00105", &[("size_slug", "s-1vcpu-1gb")], "ITEM_PER_SECOND", "0.0000024801587302", "6.00");
    objects.publish_rate("droplets", "1-DR-DROPL-00641", &[("size_slug", "c5-2vcpu")], "ITEM_PER_SECOND", "0.000021188023", "56.75");
    objects.publish_rate("droplet-snapshots", "1-DR-DROPL-0SNAP", &[], "GB_PER_HOUR", "0.00009", "0.06");
    objects.publish_rate("container-registry", "1-CN-0DOCR-PSTRT", &[], "ITEM_PER_HOUR", "0", "0.00");
    let tiers = [("min", "26", "0.000000165344"), ("max", "25", "0")].map(|(limit, count, rate)| {
        let condition = json!({ "name": limit, "value": count, "unit": "ITEM" });
        json!({ "currency": "USD", "unit": "ITEM_PER_SECOND", "rate": rate, "monthly_cap": "0.40", "price_attributes": [condition] })
    });
    objects.stock("catalog/secrets-manager/1-DO-SMANG-SG001", &json!({ "sku": "1-DO-SMANG-SG001", "prices": tiers }));
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::aws_rate_on_demand_beside_a_capacity_block(Provider::Aws, Query { service: "AmazonEC2", terms: &[("instanceType", "p5.4xlarge")], .. }, vec![Some(usage("8.6", None, Hour))])]
#[case::aws_pages_with_a_rate_by_amount_and_one_nobody_can_read(
    Provider::Aws,
    Query { service: "AmazonEC2", .. },
    vec![Some(usage("8.6", None, Hour)), Some(usage("0.119", Some(Gibibyte), Month)), Some(unit(tiers(&[("0", "0.0245"), ("51200", "0.0235")]), Some(Gibibyte), Month)), None]
)]
#[case::azure_meter_in_one_region(Provider::Azure, Query { service: "Storage", region: Some("West Europe"), .. }, vec![Some(usage("0.1369", Some(Gibibyte), Month))])]
#[case::azure_meter_in_two_regions(
    Provider::Azure,
    Query { service: "Storage", .. },
    vec![Some(usage("0.11", Some(Gibibyte), Month)), Some(usage("0.1369", Some(Gibibyte), Month))]
)]
#[case::azure_rate_after_free_hours(Provider::Azure, Query { service: "Automation", .. }, vec![Some(unit(tiers(&[("744", "0.002")]), None, Hour))])]
#[case::azure_size_and_its_spot_rate_on_the_last_day_of_a_price(
    Provider::Azure,
    Query { service: "Virtual Machines", terms: &[("armSkuName", "standard_D2S_v5")], .. },
    vec![Some(usage("0.115", None, Hour)), Some(usage("0.021252", None, Hour))],
    "2027-01-31T23:59:59Z"
)]
#[case::azure_size_and_its_spot_rate_on_the_first_day_of_a_price(
    Provider::Azure,
    Query { service: "Virtual Machines", terms: &[("armSkuName", "standard_D2S_v5")], .. },
    vec![Some(usage("0.125", None, Hour)), Some(usage("0.021252", None, Hour))],
    "2027-02-01T00:00:00Z"
)]
#[case::digitalocean_size(Provider::Digitalocean, Query { service: "droplets", terms: &[("size_slug", "c5-2vcpu")], .. }, vec![Some(capped("0", "0.000021188023", None, Second, "56.75"))])]
#[case::digitalocean_pages(
    Provider::Digitalocean,
    Query { service: "droplets", .. },
    vec![Some(capped("0", "0.0000024801587302", None, Second, "6")), Some(capped("0", "0.000021188023", None, Second, "56.75"))]
)]
#[case::digitalocean_gigabytes_of_ten_to_the_ninth(Provider::Digitalocean, Query { service: "droplet-snapshots", .. }, vec![Some(capped("0", "0.00009", Some(Gigabyte), Hour, "0.06"))])]
#[case::digitalocean_plan_without_a_cap(Provider::Digitalocean, Query { service: "container-registry", .. }, vec![Some(usage("0", None, Hour))])]
#[case::digitalocean_rate_after_free_pieces(Provider::Digitalocean, Query { service: "secrets-manager", .. }, vec![Some(capped("26", "0.000000165344", None, Second, "0.40"))])]
fn one_client_lists_the_rates_in_force_on_each_day(
    #[case] provider: Provider,
    #[case] query: Query<'static>,
    #[case] want: Vec<Option<Outcome<UnitPrice>>>,
    #[case(default(TODAY))] day: &str,
) -> Outcome {
    let shelf = match provider {
        Provider::Aws => Shelf::aws(list_aws),
        Provider::Azure => Shelf::azure(list_azure),
        _ => Shelf::digitalocean(|objects| {
            objects.publish("pageSize", &json!(1));
            list_digitalocean(objects);
        }),
    };
    online(shelf, async |internet| {
        let prices: Box<dyn PriceList> = match provider {
            Provider::Aws => Box::new(accounts::aws(internet, "eu-central-1").await),
            Provider::Azure => Box::new(RetailPrices::connect()?),
            _ => Box::new(accounts::digitalocean(None)?),
        };
        prices.products(query, TODAY.parse()?).await?;
        let listed = prices.products(query, day.parse()?).await?;
        let want = want.into_iter().map(Option::transpose).collect::<Outcome<Vec<_>>>()?;
        assert_eq!(listed.iter().map(|product| product.unit_price.clone()).collect::<Vec<_>>(), want, "{query:?} on {day}");
        Ok(())
    })
}
