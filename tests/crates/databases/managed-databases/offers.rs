use jiff::Timestamp;
use reqwest::Url;
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts::{Location, azure, digitalocean, google};
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, google_key, online};
use zirbana_costs::prices::Measure::{self, Gibibyte, Item};
use zirbana_costs::prices::Period::{self, Hour, Month};
use zirbana_managed_databases::{offers::Catalog, offers::Terms, servers::Engine};

// --- [TYPES] ---------------------------------------------------------------------------

type Rate<'text> = (&'text str, Measure, Period);

// --- [FIXTURES] ------------------------------------------------------------------------

const DIGITALOCEAN_PLANS: [(&str, [(&str, &str); 6], &str, &str); 7] = [
    ("Mysql, Standby, Basic (Basic), 1-1-8-Dd", shared("30"), "0.01935", "13.00"),
    ("Pg, Primary, Basic (Basic), 1/1/08", shared(""), "0.02232", "15.00"),
    ("Pg, Primary, Basic (Basic), 1-1-8-Dd", shared("30"), "0.01935", "13.00"),
    ("Pg, Replica, Basic (Basic), 1-1-8-Dd", shared("30"), "0.01935", "13.00"),
    ("Pg, Primary, Basic Premium (Basic Premium), Amd-1-1-25-Dd", shared("75"), "0.02232", "15.00"),
    ("Pg, Primary, Basic Premium (Basic Premium), Intel-1-1-35-Dd", shared("100"), "0.02381", "16.00"),
    ("Pg, Primary, Shared (Shared Premium), amd5-1-1-15-dd", shared("75"), "0.05952", "40.00"),
];

const AZURE_METERS: [(&str, &str, &str, f64); 5] = [
    ("Memory Optimized Edsv5 Series Compute", "4 vCore", "Standard_E4ds_v5", 0.604),
    ("Memory Optimized Edsv5 Series Compute", "1 vCore", "1 vCore", 0.151),
    ("General Purpose Dsv6 Series Compute", "1 vCore", "Azure_Database_for_PostgreSQL_Flexible_Server_General_Purpose_Dsv6_Series_Compute_1_vCore", 0.106),
    ("General Purpose Ddsv6 Series Compute", "1 vCore", "AzureDB_PostgreSQL_Flexible_Server_General_Purpose_Ddsv6_Series_Compute", 0.1334),
    ("General Purpose Ddsv6 Series Compute", "vCore", "AzureDB_PostgreSQL_Flexible_Server_General_Purpose_Ddsv6_Series_Compute", 0.1334),
];

const fn shared(most_gibibytes: &str) -> [(&str, &str); 6] {
    [("cpu_type", "Shared"), ("memory_gb", "1"), ("plan_family", "General Purpose"), ("vcpu", "1"), ("storage_min_gib", "10"), ("storage_max_gib", most_gibibytes)]
}

fn digitalocean(request: &Request<Bytes>) -> Option<Value> {
    match request.uri().path() {
        "/v2/databases/options" => {
            let sizes = ["db-s-1vcpu-1gb", "db-amd-1vcpu-1gb", "db-intel-1vcpu-1gb"];
            Some(json!({ "options": { "pg": { "regions": ["fra1"], "versions": ["18"], "layouts": [{ "num_nodes": 1, "sizes": sizes }] } } }))
        }
        "/v2/catalog/product-groups/pg/skus" => {
            let price = |unit: &str, rate: &str, cap: &str| json!({ "currency": "USD", "unit": unit, "rate": rate, "monthly_cap": cap });
            let plans = DIGITALOCEAN_PLANS.iter().map(|(name, attributes, rate, cap)| {
                let attributes = attributes.iter().filter(|(_, value)| !value.is_empty()).map(|(attribute, value)| json!({ "name": attribute, "value": value }));
                json!({ "sku": name, "display_name": name, "attributes": attributes.collect::<Value>(), "prices": [price("ITEM_PER_HOUR", rate, cap)] })
            });
            let storage = json!({ "sku": "1-DB-PGQLP-STORG", "display_name": "Pg, Primary, Scalable Storage", "attributes": [], "prices": [price("GIB_PER_HOUR", "0.00032", "0.215")] });
            Some(json!({ "skus": plans.chain([storage]).collect::<Value>(), "next_page_token": "" }))
        }
        _ => None,
    }
}

fn azure(request: &Request<Bytes>) -> Option<Value> {
    match request.uri().path() {
        "/subscriptions/prod/providers/Microsoft.DBforPostgreSQL/locations/westeurope/capabilities" => {
            let skus = ["Standard_E4ds_v5", "Standard_D4ds_v6", "Standard_D4ps_v7"].map(|name| json!({ "name": name, "vCores": 4 }));
            Some(json!({ "value": [{ "name": "FlexibleServerCapabilities", "supportedServerEditions": [{ "name": "GeneralPurpose", "supportedServerSkus": skus }] }] }))
        }
        "/api/retail/prices" => {
            let address = Url::parse("https://prices.azure.com").ok()?.join(&request.uri().to_string()).ok()?;
            address.query_pairs().any(|(name, filter)| name == "$filter" && filter.contains("'Azure Database for PostgreSQL'")).then_some(())?;
            let rows = AZURE_METERS.map(|(series, sku, arm, price)| {
                json!({
                    "productName": format!("Azure Database for PostgreSQL Flexible Server {series}"), "skuName": sku, "skuId": format!("{series}/{sku}"), "meterName": "vCore", "meterId": arm,
                    "armSkuName": arm, "effectiveStartDate": "2024-09-01T00:00:00Z", "currencyCode": "USD", "unitOfMeasure": "1 Hour", "tierMinimumUnits": 0.0, "retailPrice": price,
                })
            });
            Some(json!({ "Items": rows, "NextPageLink": null }))
        }
        _ => None,
    }
}

fn cloud_sql(request: &Request<Bytes>) -> Option<Value> {
    match request.uri().path().rsplit('/').next()? {
        "tiers" => {
            let tiers = [("db-perf-optimized-N-2", "17179869184"), ("db-n1-standard-2", "8053063680")];
            Some(json!({ "items": tiers.map(|(name, bytes)| json!({ "tier": name, "RAM": bytes, "region": ["europe-west3"] })) }))
        }
        "flags" => Some(json!({ "items": [{ "name": "autovacuum", "appliesTo": ["POSTGRES_18"] }] })),
        "skus" => {
            let rates = [
                ("Zonal - vCPU", "h", 48_200_000),
                ("Zonal - RAM", "GiBy.h", 8_200_000),
                ("Regional - vCPU", "h", 96_400_000),
                ("Zonal - Enterprise Plus N vCPU", "h", 63_000_000),
                ("Zonal - Enterprise Plus N RAM", "GiBy.h", 10_600_000),
            ];
            let skus = rates.map(|(name, unit, nanos)| {
                let price = json!({ "currencyCode": "USD", "units": "0", "nanos": nanos });
                json!({
                    "description": format!("Cloud SQL for PostgreSQL: {name} in Frankfurt"), "skuId": name, "category": { "usageType": "OnDemand" }, "serviceRegions": ["europe-west3"],
                    "pricingInfo": [{ "pricingExpression": { "usageUnit": unit, "tieredRates": [{ "startUsageAmount": 0, "unitPrice": price }] } }],
                })
            });
            Some(json!({ "skus": skus }))
        }
        _ => None,
    }
}

async fn assert_priced(catalog: &dyn Catalog, size: &str, want: &[Rate<'_>]) -> Outcome {
    let offer = catalog.offer(&Terms { engine: Engine::Postgres, size, tier: None, major: None, at: "2026-12-24T00:00:00Z".parse::<Timestamp>()? }).await?;
    let want = want.iter().map(|&(amount, measure, period)| Ok((amount.parse::<Decimal>()?, measure, period))).collect::<Outcome<Vec<_>>>()?;
    assert_eq!(offer.estimate.prices.iter().map(|price| (price.amount, price.measure, price.period)).collect::<Vec<_>>(), want, "{size}: {:?}", offer.estimate.warnings);
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::plain("db-s-1vcpu-1gb", ("0.01935", "13.00"))]
#[case::amd("db-amd-1vcpu-1gb", ("0.02232", "15.00"))]
#[case::intel("db-intel-1vcpu-1gb", ("0.02381", "16.00"))]
fn a_digitalocean_cluster_costs_the_plan_of_its_processor_and_its_storage(#[case] size: &str, #[case] (hourly, monthly): (&str, &str)) -> Outcome {
    online(Answers(digitalocean), async |_| {
        let team = digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned()));
        assert_priced(&team, size, &[(hourly, Item, Hour), (monthly, Item, Month), ("0.00032", Gibibyte, Hour), ("0.215", Gibibyte, Month)]).await
    })
}

#[rstest]
#[case::sold_by_its_size("Standard_E4ds_v5", &[("0.604", Item, Hour)])]
#[case::sold_by_the_vcore("Standard_D4ds_v6", &[("0.5336", Item, Hour)])]
#[case::unlisted_series("Standard_D4ps_v7", &[])]
fn an_azure_server_costs_its_size_or_the_vcores_of_its_series(#[case] size: &str, #[case] want: &[Rate<'_>]) -> Outcome {
    online(Answers(azure), async |_| {
        let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        let subscription = azure::Subscription { client, id: "prod".to_owned(), group: None, location: Location { region: Some("westeurope".to_owned()), zone: None } };
        assert_priced(&subscription, size, want).await
    })
}

#[rstest]
#[case::declared_shape("db-custom-2-8192", &[("0.162", Item, Hour)])]
#[case::listed_tier("db-perf-optimized-N-2", &[("0.2956", Item, Hour)])]
#[case::older_tier_of_the_enterprise_edition("db-n1-standard-2", &[("0.1579", Item, Hour)])]
fn a_cloud_sql_server_costs_the_vcpus_and_memory_of_its_edition(#[case] size: &str, #[case] want: &[Rate<'_>]) -> Outcome {
    let key = google_key("shop")?;
    online(Answers(cloud_sql), async |_| {
        let client = google::Client::connect(google::Credential::ServiceAccount(&key))?;
        let project = google::Project { client, id: "shop".to_owned(), location: Location { region: Some("europe-west3".to_owned()), zone: None } };
        assert_priced(&project, size, want).await
    })
}
