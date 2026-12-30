use core::num::NonZero;

use jiff::Timestamp;
use reqwest::{Url, header::AUTHORIZATION};
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts::{Location, ProviderError, Refusal, azure, digitalocean, google, neon};
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, google_key, online};
use zirbana_costs::prices::Measure::{self, Gibibyte, Gigabyte, Item};
use zirbana_costs::prices::{Charge, Usage};
use zirbana_costs::rates::Period::{self, Hour, Month};
use zirbana_managed_databases::offers::{Catalog, Restriction, Terms};
use zirbana_managed_databases::servers::Engine;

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

const NEON_PRICES: &str = "\
| Unit | Meaning |
| ---- | ------- |
| CU (Compute Unit) | ~4 GB RAM + CPU + SSD. |

## Plans at a glance

| Feature | Free | Launch | Scale |
| ------- | ---- | ------ | ----- |
| Price | $0/month | Pay for what you use | Pay for what you use |
| Compute | 100 CU-hours/project | $0.106/CU-hour | $0.222/CU-hour |
| Autoscaling | Up to 2 CU (8 GB RAM) | Up to 16 CU (64 GB RAM) | Up to 16 CU autoscaling |
| Storage | 1 GB/project, 20 GB account total | $0.35/GB-month | $0.35/GB-month |
| Instant restore | - | $0.20/GB-month | $0.20/GB-month |
| IP Allow rules | - | - | Yes |

| App | Compute | Launch | Scale |
| --- | ------- | ------ | ----- |
| Side project or MVP | 140 CU-hours | $16 | Not listed |
";

const NEON_EXTENSIONS: &str = "\
| Extension | PG17 | PG18 | PG19 | Notes |
| :- | -: | -: | -: | :- |
| [anon](https://neon.com/docs/extensions/postgresql-anonymizer) | 2.5.1 | 2.5.1 | - | Not available on Postgres 19 yet |
| [autoinc (spi)](https://www.postgresql.org/docs/current/contrib-spi.html) | 1.0 | 1.0 | 1.0 | |
| [btree\\_gin](https://neon.com/docs/extensions/btree_gin) | 1.3 | 1.3 | 1.4 | |
| [pgvector](https://neon.com/docs/extensions/pgvector) | 0.8.7 | 0.8.7 | - | Install with `CREATE EXTENSION vector;` |
| [wal2json](https://neon.com/docs/extensions/wal2json) | 2.7 | 2.7 | 2.7 | `CREATE EXTENSION` not required. |
";

const AZURE_METERS: [(&str, &str, &str, f64); 5] = [
    ("Memory Optimized Edsv5 Series Compute", "4 vCore", "Standard_E4ds_v5", 0.604),
    ("Memory Optimized Edsv5 Series Compute", "1 vCore", "1 vCore", 0.151),
    ("General Purpose Dsv6 Series Compute", "1 vCore", "Azure_Database_for_PostgreSQL_Flexible_Server_General_Purpose_Dsv6_Series_Compute_1_vCore", 0.106),
    ("General Purpose Ddsv6 Series Compute", "1 vCore", "AzureDB_PostgreSQL_Flexible_Server_General_Purpose_Ddsv6_Series_Compute", 0.1334),
    ("General Purpose Ddsv6 Series Compute", "vCore", "AzureDB_PostgreSQL_Flexible_Server_General_Purpose_Ddsv6_Series_Compute", 0.1334),
];

const EIGHTEEN: NonZero<u16> = NonZero::new(18).unwrap();
const NINETEEN: NonZero<u16> = NonZero::new(19).unwrap();
const TWENTY: NonZero<u16> = NonZero::new(20).unwrap();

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
            let storage = ["Primary", "Replica"]
                .map(|role| json!({ "sku": role, "display_name": format!("Pg, {role}, Scalable Storage"), "attributes": [], "prices": [price("GIB_PER_HOUR", "0.00032", "0.215")] }));
            Some(json!({ "skus": plans.chain(storage).collect::<Value>(), "next_page_token": "" }))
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
                    "armSkuName": arm, "armRegionName": "westeurope", "effectiveStartDate": "2024-09-01T00:00:00Z", "currencyCode": "USD", "unitOfMeasure": "1 Hour", "tierMinimumUnits": 0.0,
                    "retailPrice": price,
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

fn neon(request: &Request<Bytes>) -> Option<Value> {
    match request.uri().path() {
        "/pricing.md" => Some(json!(NEON_PRICES)),
        "/api_spec/release/v2.json" => Some(json!({ "components": { "schemas": { "PgVersion": { "type": "integer", "minimum": 14, "maximum": 19, "default": 18 } } } })),
        "/docs/extensions/pg-extensions.md" => Some(json!(NEON_EXTENSIONS)),
        _ => neon_alone(request),
    }
}

fn neon_alone(request: &Request<Bytes>) -> Option<Value> {
    let plan = request.headers().get(AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ")?;
    match request.uri().path() {
        "/api/v2/users/me/organizations" => Some(json!({ "organizations": [{ "id": "org-quiet-sun-1", "name": "Shop", "plan": plan }] })),
        "/api/v2/regions" => Some(json!({ "regions": [{ "region_id": "aws-eu-central-1", "name": "Frankfurt" }] })),
        _ => None,
    }
}

fn organization(plan: &str) -> Result<neon::Account, ProviderError> { Ok(neon::Account::new(neon::Client::connect(plan)?, None, Some("aws-eu-central-1".to_owned()))) }

fn terms(size: &str) -> Outcome<Terms<'_>> { Ok(Terms { engine: Engine::Postgres, size, tier: None, major: None, at: "2026-12-24T00:00:00Z".parse::<Timestamp>()?, .. }) }

async fn assert_priced(catalog: &dyn Catalog, size: &str, want: &[Rate<'_>]) -> Outcome {
    let offer = catalog.offer(&terms(size)?).await?;
    let want = want.iter().map(|&(amount, measure, period)| Ok(Some((amount.parse::<Decimal>()?, measure, period)))).collect::<Outcome<Vec<_>>>()?;
    let listed = offer.estimate.prices.iter().map(|price| match price.charge {
        Charge::Usage(Usage { amount, measure, period, .. }) => Some((amount, measure, period)),
        Charge::Prepaid { .. } | Charge::Metered(_) => None,
    });
    assert_eq!(listed.collect::<Vec<_>>(), want, "{size}: {:?}", offer.estimate);
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::plain("db-s-1vcpu-1gb", "0.01935")]
#[case::amd("db-amd-1vcpu-1gb", "0.02232")]
#[case::intel("db-intel-1vcpu-1gb", "0.02381")]
fn a_digitalocean_cluster_costs_the_plan_of_its_processor_and_its_storage(#[case] size: &str, #[case] hourly: &str) -> Outcome {
    online(Answers(digitalocean), async |_| {
        let team = digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned()));
        assert_priced(&team, size, &[(hourly, Item, Hour), ("0.00032", Gibibyte, Hour)]).await
    })
}

#[rstest]
#[case::newest_version_is_supported(None, Some(18), &[])]
#[case::newest_version_is_too_old(None, Some(19), &[Restriction::Outdated { major: EIGHTEEN, oldest: NINETEEN }])]
#[case::declared_version_is_too_old(Some(18), Some(19), &[Restriction::Outdated { major: EIGHTEEN, oldest: NINETEEN }])]
#[case::declared_version_is_not_listed(Some(19), Some(18), &[Restriction::Unlisted { major: NINETEEN }])]
fn an_offer_restricts_versions_a_program_cannot_use(#[case] major: Option<u16>, #[case] oldest: Option<u16>, #[case] want: &[Restriction]) -> Outcome {
    online(Answers(digitalocean), async |_| {
        let team = digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned()));
        let [major, oldest_major] = [major, oldest].map(|version| version.and_then(NonZero::new));
        let offer = (&team as &dyn Catalog).offer(&Terms { major, oldest_major, ..terms("db-s-1vcpu-1gb")? }).await?;
        assert_eq!(offer.restrictions, want);
        Ok(())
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

#[rstest]
#[case::free("free", "0.25-2", &[("0", Item, Month)])]
#[case::range("launch", "0.25-2", &[("0.212", Item, Hour), ("0.35", Gigabyte, Month), ("0.20", Gigabyte, Month)])]
#[case::one_size("scale", "4", &[("0.888", Item, Hour), ("0.35", Gigabyte, Month), ("0.20", Gigabyte, Month)])]
#[case::plan_of_no_price_list("agent", "4", &[])]
fn a_neon_server_costs_its_compute_units_at_the_rates_of_the_plan(#[case] plan: &str, #[case] size: &str, #[case] want: &[Rate<'_>]) -> Outcome {
    online(Answers(neon), async |_| assert_priced(&organization(plan)?, size, want).await)
}

#[test]
fn a_price_neon_words_in_another_way_leaves_the_cost_of_a_server_open() -> Outcome {
    let reworded = |request: &Request<Bytes>| match request.uri().path() {
        "/pricing.md" => Some(json!(NEON_PRICES.replace("$0.106/CU-hour", "from $0.106 for each CU-hour"))),
        _ => neon(request),
    };
    online(Answers(reworded), async |_| {
        let estimate = (&organization("launch")? as &dyn Catalog).offer(&terms("1")?).await?.estimate;
        assert_eq!((estimate.prices.len(), estimate.omissions.len(), estimate.failures.len()), (2, 1, 0), "storage and history have a price: {estimate:?}");
        Ok(())
    })
}

#[rstest]
#[case::no_number("NaN")]
#[case::infinite("0.25-inf")]
#[case::nothing("0")]
#[case::negative("1--1")]
#[case::descending("4-1")]
#[case::another_spelling("1-1")]
fn a_size_neon_would_never_report_is_refused(#[case] size: &str) -> Outcome {
    online(Answers(neon), async |internet| {
        let refused = (&organization("launch")? as &dyn Catalog).offer(&terms(size)?).await.err().and_then(|error| error.refusal());
        assert!(matches!(refused, Some(Refusal::Invalid(_))), "{size}: {refused:?}");
        assert_eq!(internet.connections(), 0, "requests sent for the size {size}");
        Ok(())
    })
}

#[rstest]
#[case::plan_without_allowed_addresses("launch", true, 1)]
#[case::plan_with_allowed_addresses("scale", true, 0)]
#[case::open_server("launch", false, 0)]
fn a_neon_plan_without_allowed_addresses_restricts_who_wants_them(#[case] plan: &str, #[case] admits: bool, #[case] want: usize) -> Outcome {
    online(Answers(neon), async |_| {
        let offer = (&organization(plan)? as &dyn Catalog).offer(&Terms { admits, ..terms("1")? }).await?;
        assert_eq!(offer.restrictions.len(), want, "{:?}", offer.restrictions);
        Ok(())
    })
}

#[rstest]
#[case::default_version(None, &["anon", "autoinc", "btree_gin", "pgvector", "vector", "wal2json"], &[])]
#[case::newest_version(Some(NINETEEN), &["autoinc", "btree_gin", "wal2json"], &[])]
#[case::version_neon_does_not_run(Some(TWENTY), &[], &[Restriction::Unlisted { major: TWENTY }])]
fn neon_offers_the_extensions_of_the_version(#[case] major: Option<NonZero<u16>>, #[case] extensions: &[&str], #[case] restrictions: &[Restriction]) -> Outcome {
    online(Answers(neon), async |_| {
        let offer = (&organization("launch")? as &dyn Catalog).offer(&Terms { major, ..terms("1")? }).await?;
        let listed = offer.extensions.iter().flatten().map(String::as_str).collect::<Vec<_>>();
        assert_eq!((offer.default_major(), listed.as_slice(), offer.restrictions.as_slice()), (Some(EIGHTEEN), extensions, restrictions));
        Ok(())
    })
}

#[test]
fn neon_stays_on_offer_while_its_documents_cannot_be_read() -> Outcome {
    online(Answers(neon_alone), async |_| {
        let offer = (&organization("launch")? as &dyn Catalog).offer(&Terms { admits: true, ..terms("1")? }).await?;
        assert_eq!((offer.default_major(), &offer.versions, &offer.extensions), (None, &None, &None));
        assert!(matches!(offer.restrictions.as_slice(), [Restriction::Restricted { .. }]), "the plan of the organization has no allowed addresses: {:?}", offer.restrictions);
        assert_eq!((offer.estimate.omissions.len(), offer.estimate.failures.len()), (0, 1), "a price nobody could read: {:?}", offer.estimate);
        Ok(())
    })
}
