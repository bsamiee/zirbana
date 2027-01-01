use core::assert_matches;
use core::num::NonZero;

use jiff::Timestamp;
use reqwest::StatusCode;
use rstest::rstest;
use serde_json::json;
use zirbana_accounts::{Provider, Refusal, Supplier};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, Suppliers, accounts, online};
use zirbana_costs::Gap;
use zirbana_costs::prices::Charge;
use zirbana_costs::prices::Measure::{self, Gibibyte, Gigabyte};
use zirbana_costs::rates::Period::{self, Hour, Month};
use zirbana_managed_databases::offers::{Offer, Restriction, Terms};
use zirbana_managed_databases::servers::{Engine, Server};

use crate::scenarios::{EMPTY, capacity, order, service};

// --- [VALUES] --------------------------------------------------------------------------

const THIRTEEN: NonZero<u16> = NonZero::new(13).unwrap();
const EIGHTEEN: NonZero<u16> = NonZero::new(18).unwrap();
const NINETEEN: NonZero<u16> = NonZero::new(19).unwrap();

const PRICING: &str = "\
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

const EXTENSIONS: &str = "\
| Extension | PG17 | PG18 | PG19 | Notes |
| :- | -: | -: | -: | :- |
| [anon](https://neon.com/docs/extensions/postgresql-anonymizer) | 2.5.1 | 2.5.1 | - | Not available on Postgres 19 yet |
| [autoinc (spi)](https://www.postgresql.org/docs/current/contrib-spi.html) | 1.0 | 1.0 | 1.0 | |
| [btree\\_gin](https://neon.com/docs/extensions/btree_gin) | 1.3 | 1.3 | 1.4 | |
| [pgvector](https://neon.com/docs/extensions/pgvector) | 0.8.7 | 0.8.7 | - | Install with `CREATE EXTENSION vector;` |
| [wal2json](https://neon.com/docs/extensions/wal2json) | 2.7 | 2.7 | 2.7 | `CREATE EXTENSION` not required. |
";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[track_caller]
fn assert_priced(Offer { estimate, .. }: &Offer, want: &[(&str, Option<Measure>, Period)], is_complete: bool) {
    let listed = estimate.items.iter().map(|price| match &price.charge {
        Charge::Usage { cost } => (Some(cost.hourly.round_dp(9).normalize().to_string()), None, Some(Hour)),
        Charge::Metered { price } => (price.tiers.first().map(|tier| tier.amount.normalize().to_string()), price.measure, price.per),
        Charge::Prepaid { .. } => (None, None, None),
    });
    let want = want.iter().map(|&(amount, measure, period)| (Some(amount.to_owned()), measure, Some(period))).collect::<Vec<_>>();
    assert_eq!((listed.collect::<Vec<_>>(), estimate.gaps.is_empty(), estimate.is_read()), (want, is_complete, true), "{estimate}");
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn clusters(objects: &mut Objects) {
    let layout = json!({ "num_nodes": 1, "sizes": ["db-s-1vcpu-1gb", "db-amd-1vcpu-1gb", "db-intel-1vcpu-1gb"] });
    let ended = json!({ "version": "13", "end_of_life": "2025-11-13T00:00:00Z", "end_of_availability": "2025-05-13T00:00:00Z", "default": false });
    let options = json!({ "pg": { "regions": ["fra1"], "versions": ["13", "18"], "layouts": [layout] } });
    objects.publish("options", &json!({ "options": options, "version_availability": { "pg": [ended, { "version": "18", "end_of_life": null, "end_of_availability": null, "default": true }] } }));
    for (name, most, rate, cap) in [
        ("Mysql, Standby, Basic (Basic), 1-1-8-Dd", Some("30"), "0.01935", "13.00"),
        ("Pg, Primary, Basic (Basic), 1/1/08", None, "0.02232", "15.00"),
        ("Pg, Primary, Basic (Basic), 1-1-8-Dd", Some("30"), "0.01935", "13.00"),
        ("Pg, Replica, Basic (Basic), 1-1-8-Dd", Some("30"), "0.01935", "13.00"),
        ("Pg, Primary, Basic Premium (Basic Premium), Amd-1-1-25-Dd", Some("75"), "0.02232", "15.00"),
        ("Pg, Primary, Basic Premium (Basic Premium), Intel-1-1-35-Dd", Some("100"), "0.02381", "16.00"),
        ("Pg, Primary, Shared (Shared Premium), amd5-1-1-15-dd", Some("75"), "0.05952", "40.00"),
    ] {
        let plan = [("cpu_type", "Shared"), ("memory_gb", "1"), ("plan_family", "General Purpose"), ("vcpu", "1"), ("storage_min_gib", "10")];
        let attributes = plan.into_iter().chain(most.map(|most| ("storage_max_gib", most))).collect::<Vec<_>>();
        objects.publish_rate("pg", name, &attributes, "ITEM_PER_HOUR", rate, cap);
    }
    for role in ["Primary", "Replica"] {
        objects.publish_rate("pg", &format!("Pg, {role}, Scalable Storage"), &[], "GIB_PER_HOUR", "0.00032", "0.215");
    }
}

fn flexible_servers(objects: &mut Objects) {
    let sizes = ["Standard_E4ds_v5", "Standard_D4ds_v6", "Standard_D4ps_v7"].map(|name| json!({ "name": name, "vCores": 4 }));
    objects.publish("capabilities", &json!({ "supportedServerEditions": [{ "name": "GeneralPurpose", "supportedServerSkus": sizes }] }));
    for (series, size, native, price) in [
        ("Memory Optimized Edsv5 Series Compute", "4 vCore", "Standard_E4ds_v5", 0.604),
        ("Memory Optimized Edsv5 Series Compute", "1 vCore", "1 vCore", 0.151),
        ("General Purpose Dsv6 Series Compute", "1 vCore", "Azure_Database_for_PostgreSQL_Flexible_Server_General_Purpose_Dsv6_Series_Compute_1_vCore", 0.106),
        ("General Purpose Ddsv6 Series Compute", "1 vCore", "AzureDB_PostgreSQL_Flexible_Server_General_Purpose_Ddsv6_Series_Compute", 0.1334),
        ("General Purpose Ddsv6 Series Compute", "vCore", "AzureDB_PostgreSQL_Flexible_Server_General_Purpose_Ddsv6_Series_Compute", 0.1334),
    ] {
        let (service, product) = ("Azure Database for PostgreSQL", format!("Azure Database for PostgreSQL Flexible Server {series}"));
        let meter = json!({
            "serviceName": service, "armRegionName": "westus", "productName": product, "meterName": "vCore", "skuName": size, "skuId": format!("{series}/{size}"), "armSkuName": native,
        });
        objects.publish_meter(&meter, "1 Hour", &[(0.0, price)]);
    }
}

fn instances(objects: &mut Objects) {
    let tiers = [("db-perf-optimized-N-2", "17179869184"), ("db-n1-standard-2", "8053063680")];
    let tiers = tiers.map(|(name, bytes)| json!({ "tier": name, "RAM": bytes, "region": ["europe-west1"] }));
    objects.stock("v1/projects/shop/tiers", &json!({ "items": tiers }));
    objects.stock("v1/flags", &json!({ "items": [{ "name": "autovacuum", "appliesTo": ["POSTGRES_18"] }] }));
    for (part, unit, nanos) in [
        ("Zonal - vCPU", "h", 48_200_000),
        ("Zonal - RAM", "GiBy.h", 8_200_000),
        ("Regional - vCPU", "h", 96_400_000),
        ("Zonal - Enterprise Plus N vCPU", "h", 63_000_000),
        ("Zonal - Enterprise Plus N RAM", "GiBy.h", 10_600_000),
    ] {
        objects.publish_sku("9662-B51E-5089", "europe-west1", &format!("Cloud SQL for PostgreSQL: {part} in Belgium"), unit, &[(0, nanos)]);
    }
}

const fn terms(size: &str) -> Terms<'_> { Terms { engine: Engine::Postgres, size, tier: None, major: None, at: Timestamp::constant(1_798_070_400, 0), .. } }

fn neon(plan: &'static str, prices: String) -> Shelf {
    Shelf::neon(move |objects| {
        objects.publish("organizations", &json!({ "plan": plan }));
        objects.publish("pricing", &json!(prices));
        objects.publish("extensions", &json!(EXTENSIONS));
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::plain_cluster(Provider::Digitalocean, "db-s-1vcpu-1gb", &[("0.01935", None, Hour), ("0.00032", Some(Gibibyte), Hour)])]
#[case::cluster_on_amd(Provider::Digitalocean, "db-amd-1vcpu-1gb", &[("0.02232", None, Hour), ("0.00032", Some(Gibibyte), Hour)])]
#[case::cluster_on_intel(Provider::Digitalocean, "db-intel-1vcpu-1gb", &[("0.02381", None, Hour), ("0.00032", Some(Gibibyte), Hour)])]
#[case::azure_size_sold_whole(Provider::Azure, "Standard_E4ds_v5", &[("0.604", None, Hour)])]
#[case::azure_size_sold_by_the_vcore(Provider::Azure, "Standard_D4ds_v6", &[("0.5336", None, Hour)])]
#[case::azure_series_nobody_lists(Provider::Azure, "Standard_D4ps_v7", &[])]
#[case::cloud_sql_shape(Provider::Google, "db-custom-2-8192", &[("0.162", None, Hour)])]
#[case::cloud_sql_tier(Provider::Google, "db-perf-optimized-N-2", &[("0.2956", None, Hour)])]
#[case::older_tier_of_the_enterprise_edition(Provider::Google, "db-n1-standard-2", &[("0.1579", None, Hour)])]
fn a_server_costs_what_its_supplier_lists_for_its_size(#[case] provider: Provider, #[case] size: &str, #[case] want: &[(&str, Option<Measure>, Period)]) -> Outcome {
    let suppliers =
        Suppliers([("azure.com", Box::new(Shelf::azure(flexible_servers))), ("digitalocean.com", Box::new(Shelf::digitalocean(clusters))), ("googleapis.com", Box::new(Shelf::google(instances)))]);
    online(suppliers, async |internet| {
        assert_priced(&service(provider, internet).await?.offer(&terms(size)).await?, want, !want.is_empty());
        Ok(())
    })
}

#[rstest]
#[case::free("free", "0.25-2", &[("0", None, Hour)])]
#[case::range("launch", "0.25-2", &[("0.212", None, Hour), ("0.35", Some(Gigabyte), Month), ("0.2", Some(Gigabyte), Month)])]
#[case::one_size("scale", "4", &[("0.888", None, Hour), ("0.35", Some(Gigabyte), Month), ("0.2", Some(Gigabyte), Month)])]
#[case::plan_of_no_price_list("agent", "4", &[], false)]
#[case::rate_in_other_words("launch", "1", &[("0.35", Some(Gigabyte), Month), ("0.2", Some(Gigabyte), Month)], false, PRICING.replace("$0.106/CU-hour", "from $0.106 for each CU-hour"))]
fn a_neon_server_costs_its_compute_units_at_the_rates_of_the_plan(
    #[case] plan: &'static str,
    #[case] size: &str,
    #[case] want: &[(&str, Option<Measure>, Period)],
    #[case(default(true))] is_complete: bool,
    #[case(default(PRICING.to_owned()))] prices: String,
) -> Outcome {
    online(neon(plan, prices), async |internet| {
        assert_priced(&service(Provider::Neon, internet).await?.offer(&terms(size)).await?, want, is_complete);
        Ok(())
    })
}

#[rstest]
#[case::newest_version_is_supported(None, Some(EIGHTEEN), &[])]
#[case::newest_version_is_too_old(None, Some(NINETEEN), &[Restriction::Outdated { major: EIGHTEEN, oldest: NINETEEN }])]
#[case::declared_version_is_too_old(Some(EIGHTEEN), Some(NINETEEN), &[Restriction::Outdated { major: EIGHTEEN, oldest: NINETEEN }])]
#[case::declared_version_is_not_listed(Some(NINETEEN), Some(EIGHTEEN), &[Restriction::Unlisted { major: NINETEEN }])]
#[case::declared_version_is_sold_no_more(Some(THIRTEEN), None, &[Restriction::Unlisted { major: THIRTEEN }])]
fn an_offer_restricts_versions_a_program_cannot_use(#[case] major: Option<NonZero<u16>>, #[case] oldest_major: Option<NonZero<u16>>, #[case] want: &[Restriction]) -> Outcome {
    online(Shelf::digitalocean(clusters), async |internet| {
        let offer = service(Provider::Digitalocean, internet).await?.offer(&Terms { major, oldest_major, ..terms("db-s-1vcpu-1gb") }).await?;
        assert_eq!(offer.restrictions, want);
        Ok(())
    })
}

#[rstest]
#[case::plan_without_allowed_addresses("launch", true, true)]
#[case::plan_with_allowed_addresses("scale", true, false)]
#[case::open_server("launch", false, false)]
fn a_neon_plan_without_allowed_addresses_restricts_who_wants_them(#[case] plan: &'static str, #[case] admits: bool, #[case] is_restricted: bool) -> Outcome {
    online(neon(plan, PRICING.to_owned()), async |internet| {
        let offer = service(Provider::Neon, internet).await?.offer(&Terms { admits, ..terms("1") }).await?;
        assert_eq!(!offer.restrictions.is_empty(), is_restricted, "{:?}", offer.restrictions);
        Ok(())
    })
}

#[rstest]
#[case::default_version(None, &["anon", "autoinc", "btree_gin", "pgvector", "vector", "wal2json"])]
#[case::newest_version(Some(NINETEEN), &["autoinc", "btree_gin", "wal2json"])]
fn neon_offers_the_extensions_of_the_version(#[case] major: Option<NonZero<u16>>, #[case] extensions: &[&str]) -> Outcome {
    online(neon("launch", PRICING.to_owned()), async |internet| {
        let offer = service(Provider::Neon, internet).await?.offer(&Terms { major, ..terms("1") }).await?;
        assert_eq!((offer.default_major, offer.extensions.iter().flatten().map(String::as_str).collect::<Vec<_>>().as_slice()), (Some(EIGHTEEN), extensions));
        Ok(())
    })
}

#[test]
fn neon_stays_on_offer_while_its_documents_cannot_be_read() -> Outcome {
    let shelf = Shelf::neon(|objects| ["pricing.md", "v2.json", "pg-extensions.md"].into_iter().for_each(|document| objects.hide(document, StatusCode::NOT_FOUND)));
    online(shelf, async |internet| {
        let offer = service(Provider::Neon, internet).await?.offer(&Terms { admits: true, ..terms("1") }).await?;
        assert_eq!((offer.default_major, &offer.versions, &offer.extensions), (None, &None, &None));
        assert_matches!(offer.restrictions.as_slice(), [Restriction::Restricted { .. }], "the plan of the organization has no allowed addresses");
        assert_matches!((offer.estimate.gaps.len(), offer.estimate.gaps.first()), (1, Some(Gap::Unread(_))), "a price nobody could read");
        Ok(())
    })
}

#[rstest]
fn a_size_neon_would_never_report_is_refused(#[values("NaN", "0.25-inf", "0", "1--1", "4-1", "1-1")] size: &str) -> Outcome {
    let refusal = Supplier::<Server>::check(&accounts::neon(None)?, &order("orders", EMPTY, &capacity(size, None, None))).err().and_then(|error| error.refusal());
    assert_matches!(refusal, Some(Refusal::Invalid(_)));
    Ok(())
}
