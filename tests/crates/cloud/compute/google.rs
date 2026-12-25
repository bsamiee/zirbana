#![cfg(target_os = "linux")]

use std::collections::BTreeMap;

use async_trait::async_trait;
use google_cloud_billing_v1::model::geo_taxonomy::Type;
use google_cloud_billing_v1::model::{GeoTaxonomy, Sku};
use jiff::Timestamp;
use reqwest::StatusCode;
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts::Location;
use zirbana_accounts::google::{Client, Credential, Project};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, google_key, online, reply};
use zirbana_compute::machines::Size;
use zirbana_compute::offers::Catalog;
use zirbana_costs::prices::google::{covers, price};
use zirbana_costs::prices::{Measure, Period, Price};

// --- [VALUES] --------------------------------------------------------------------------

const CUSTOM: &str = "custom-2-16384-ext";

const METERS: [(&str, &str, &str, u64); 22] = [
    ("CPU", "E2 Instance Core", "h", 21_811_590),
    ("RAM", "E2 Instance Ram", "GiBy.h", 2_923_530),
    ("CPU", "E2 Custom Instance Core", "h", 22_902_170),
    ("CPU", "Memory-optimized Instance Core", "h", 34_800_000),
    ("RAM", "Memory-optimized Instance Ram", "GiBy.h", 5_100_000),
    ("CPU", "Memory Optimized Upgrade Premium for Memory-optimized Instance Core", "h", 4_524_000),
    ("RAM", "Memory Optimized Upgrade Premium for Memory-optimized Instance Ram", "GiBy.h", 663_000),
    ("CPU", "A2 Instance Core", "h", 31_611_000),
    ("RAM", "A2 Instance Ram", "GiBy.h", 4_237_000),
    ("GPU", "Nvidia Tesla A100 GPU", "h", 2_933_908_000),
    ("GPU", "Nvidia Tesla A100 80GB GPU", "h", 3_500_000_000),
    ("CPU", "Custom Instance Core", "h", 33_191_550),
    ("RAM", "Custom Instance Ram", "GiBy.h", 4_448_850),
    ("RAM", "Custom Extended Instance Ram", "GiBy.h", 9_550_000),
    ("F1Micro", "Micro Instance with burstable CPU", "h", 7_600_000),
    ("CPU", "C4D Instance Core", "h", 32_703_500),
    ("RAM", "C4D Instance Ram", "GBy.h", 3_495_578),
    ("CPU", "M4 Instance Core", "h", 18_278_400),
    ("RAM", "M4 Instance Ram", "GiBy.h", 4_570_000),
    ("CPU", "M4 Sole Tenancy Instance Core", "h", 20_106_240),
    ("RAM", "M4Ultramem224 Instance Ram", "GiBy.h", 6_000_000),
    ("CPU", "M4Ultramem224 Instance Core", "h", 24_000_000),
];

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug)]
struct Google {
    skus: Vec<Value>,
    is_whole: bool,
}

#[async_trait]
impl Cloud for Google {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let (first, second) = self.skus.split_at(self.skus.len() / 2);
        let is_second = request.uri().query().is_some_and(|query| query.contains("pageToken=2"));
        let body = match (request.uri().path(), is_second) {
            ("/compute/v1/projects/shop/zones/us-central1-a", _) => json!({ "status": "UP" }),
            ("/compute/v1/projects/shop/zones/us-central1-a/machineTypes", _) => {
                let listed = machines().into_iter().map(|(machine, ..)| machine).filter(|machine| machine["name"] != CUSTOM);
                json!({ "items": listed.collect::<Value>() })
            }
            ("/v1/services/6F81-5844-456A/skus", false) => json!({ "skus": first, "nextPageToken": "2" }),
            ("/v1/services/6F81-5844-456A/skus", true) if self.is_whole => json!({ "skus": second }),
            _ => return reply(StatusCode::NOT_FOUND, "{}"),
        };
        reply(StatusCode::OK, body.to_string())
    }

    async fn reset(&self) -> Outcome { Ok(()) }
}

fn machines() -> [(Value, &'static [&'static str], Option<&'static str>); 13] {
    let cards = |kind: &str, count: u32| json!([{ "guestAcceleratorType": kind, "guestAcceleratorCount": count }]);
    [
        (json!({ "name": "e2-micro", "guestCpus": 2, "memoryMb": 1_024, "isSharedCpu": true }), &["E2 Instance"], Some("0.008376428")),
        (json!({ "name": "e2-small", "guestCpus": 2, "memoryMb": 2_048, "isSharedCpu": true }), &["E2 Instance"], Some("0.016752855")),
        (json!({ "name": "e2-medium", "guestCpus": 2, "memoryMb": 4_096, "isSharedCpu": true }), &["E2 Instance"], Some("0.03350571")),
        (json!({ "name": "e2-standard-2", "guestCpus": 2, "memoryMb": 8_192 }), &["E2 Instance"], Some("0.06701142")),
        (json!({ "name": "e2-unheard-of", "guestCpus": 2, "memoryMb": 512, "isSharedCpu": true }), &[], None),
        (json!({ "name": "f1-micro", "guestCpus": 1, "memoryMb": 614, "isSharedCpu": true }), &["Micro Instance"], Some("0.0076")),
        (json!({ "name": "c4d-standard-2", "guestCpus": 2, "memoryMb": 7_168 }), &["C4D Instance"], Some("0.091680438")),
        (json!({ "name": "m1-ultramem-160", "guestCpus": 160, "memoryMb": 3_936_256 }), &["Memory-optimized"], Some("25.1724")),
        (json!({ "name": "m2-ultramem-208", "guestCpus": 208, "memoryMb": 6_029_312 }), &["Memory-optimized", "Memory Optimized Upgrade"], Some("42.111936")),
        (json!({ "name": "m4-ultramem-224", "guestCpus": 224, "memoryMb": 6_094_848 }), &["M4Ultramem224"], Some("41.088")),
        (json!({ "name": "a2-highgpu-2g", "guestCpus": 24, "memoryMb": 174_080, "accelerators": cards("nvidia-tesla-a100", 2) }), &["A2 Instance", "Nvidia Tesla A100 GPU"], Some("7.34677")),
        (json!({ "name": "a2-ultragpu-1g", "guestCpus": 12, "memoryMb": 174_080, "accelerators": cards("nvidia-a100-80gb", 1), "bundledLocalSsds": { "partitionCount": 1 } }), &[], None),
        (json!({ "name": CUSTOM }), &["Custom"], Some("0.15286815")),
    ]
}

fn pricing(unit: &str, tiers: &[(u32, Option<u64>)]) -> Value {
    let money = |nanos: u64| json!({ "currencyCode": "USD", "units": (nanos / 1_000_000_000).to_string(), "nanos": nanos % 1_000_000_000 });
    let since = |time: &str, stated: &[(u32, Option<u64>)]| {
        let rates = stated.iter().map(|(start, nanos)| json!({ "startUsageAmount": start, "unitPrice": nanos.map(money) }));
        json!({ "effectiveTime": time, "pricingExpression": { "usageUnit": unit, "tieredRates": rates.collect::<Value>() } })
    };
    json!([since("2026-11-01T00:00:00Z", &[(0, Some(9_000_000_000))]), since("2026-12-01T00:00:00Z", tiers)])
}

fn catalog(sold: impl Fn(&str, u64) -> Vec<Option<u64>>) -> Vec<Value> {
    let meters = METERS.into_iter().flat_map(|(group, subject, unit, rate)| {
        let sku = |usage: &str, region: &str, nanos: Option<u64>| {
            json!({
                "description": format!("{subject} running in Americas"),
                "category": { "resourceFamily": "Compute", "resourceGroup": group, "usageType": usage },
                "serviceRegions": [region],
                "pricingInfo": pricing(unit, &[(0, nanos)])
            })
        };
        let here = sold(subject, rate).into_iter().map(|nanos| sku("OnDemand", "us-central1", nanos)).collect();
        [vec![sku("Preemptible", "us-central1", Some(rate / 2))], here, vec![sku("OnDemand", "us-east1", Some(rate * 2))]].concat()
    });
    meters.collect()
}

fn rate(price: Price) -> (Decimal, String, Measure, Period) { (price.amount.round_dp(9), price.currency, price.measure, price.period) }

fn assert_offers(key: &str, google: Google, case: &str, is_priced: impl Fn(&[&str]) -> bool) -> Outcome {
    let want = machines().into_iter().map(|(machine, meters, published)| {
        let price = published.filter(|_| is_priced(meters)).map(str::parse::<Decimal>).transpose()?.map(|amount| (amount, "USD".to_owned(), Measure::Item, Period::Hour));
        Ok((machine.get("name").and_then(Value::as_str).unwrap_or_default().to_owned(), (price.is_none(), price.into_iter().collect::<Vec<_>>())))
    });
    let want = want.collect::<Outcome<BTreeMap<_, _>>>()?;
    online(google, async |_| {
        let client = Client::connect(Credential::ServiceAccount(key))?;
        let project = Project { client, id: "shop".to_owned(), location: Location { region: None, zone: Some("us-central1-a".to_owned()) } };
        let listed = project.offers(None, Timestamp::UNIX_EPOCH).await?;
        let custom = project.offer(&Size::Named(CUSTOM.to_owned()), Timestamp::UNIX_EPOCH).await?;
        let found = listed.into_iter().chain([custom]).map(|offer| (offer.name, (!offer.price_warnings.is_empty(), offer.prices.into_iter().map(rate).collect::<Vec<_>>())));
        assert_eq!(found.collect::<BTreeMap<_, _>>(), want, "each machine with whether its price is said to be missing, and its price: {case}");
        Ok(())
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::flat("h", &[(0, Some(21_811_590))], Some(("0.02181159", Measure::Item, Period::Hour)))]
#[case::dollars_and_cents("GiBy.mo", &[(0, Some(1_750_000_000))], Some(("1.75", Measure::Gibibyte, Period::Month)))]
#[case::free("GBy.d", &[(0, Some(0))], Some(("0", Measure::Gigabyte, Period::Day)))]
#[case::allowance_as_a_free_tier("s", &[(0, Some(0)), (30, Some(20_000_000))], Some(("0.02", Measure::Item, Period::Second)))]
#[case::allowance_before_the_first_tier("h", &[(20, Some(40_000_000)), (100, Some(40_000_000))], Some(("0.04", Measure::Item, Period::Hour)))]
#[case::graduated("GBy.mo", &[(20, Some(10_000_000_000)), (100, Some(5_000_000_000))], None)]
#[case::discount_between_equal_rates("h", &[(0, Some(40_000_000)), (100, Some(20_000_000)), (200, Some(40_000_000))], None)]
#[case::free_past_a_paid_amount("h", &[(0, Some(40_000_000)), (100, Some(0))], None)]
#[case::two_rates_from_one_amount("h", &[(0, Some(0)), (0, Some(20_000_000))], None)]
#[case::unreadable_first_tier("h", &[(0, None), (30, Some(20_000_000))], None)]
#[case::no_tiers("h", &[], None)]
#[case::unknown_measure("MiBy.h", &[(0, Some(20_000_000))], None)]
#[case::unknown_period("count", &[(0, Some(20_000_000))], None)]
fn a_meter_has_a_price_only_if_everybody_pays_one_rate_past_the_free_allowance(#[case] unit: &str, #[case] tiers: &[(u32, Option<u64>)], #[case] want: Option<(&str, Measure, Period)>) -> Outcome {
    let sku = serde_path_to_error::deserialize::<_, Sku>(json!({ "pricingInfo": pricing(unit, tiers) }))?;
    let want = want.map(|(amount, measure, period)| Ok::<_, rust_decimal::Error>((amount.parse::<Decimal>()?, "USD".to_owned(), measure, period))).transpose()?;
    assert_eq!(price(&sku).ok().map(rate), want, "{tiers:?} per {unit}");
    Ok(())
}

#[rstest]
#[case::one_region(&["europe-west1"], Type::Regional, &["europe-west1"], &["europe-west1"])]
#[case::region_whose_name_starts_with_another(&["europe-west12"], Type::Regional, &["europe-west12"], &["europe-west12"])]
#[case::several_regions(&["europe-west1"], Type::MultiRegional, &["europe-west12"], &["europe-west1", "europe-west12"])]
#[case::every_region(&[], Type::Global, &[], &["europe-west1", "europe-west12"])]
#[case::global_service(&["global"], Type::Unspecified, &[], &["europe-west1", "europe-west12"])]
#[case::no_region_stated(&[], Type::Unspecified, &[], &[])]
fn a_meter_prices_only_the_regions_it_is_sold_in(#[case] regions: &[&str], #[case] kind: Type, #[case] places: &[&str], #[case] want: &[&str]) {
    let geography = GeoTaxonomy::new().set_type(kind).set_regions(places.iter().copied());
    let sku = Sku::new().set_service_regions(regions.iter().copied()).set_geo_taxonomy(geography);
    assert_eq!(["europe-west1", "europe-west12"].into_iter().filter(|region| covers(&sku, region)).collect::<Vec<_>>(), want, "{sku:?}");
}

#[test]
fn a_machine_costs_the_published_sum_of_its_billed_parts() -> Outcome {
    let google = Google { skus: catalog(|_, rate| vec![Some(rate)]), is_whole: true };
    assert_offers(&google_key("shop")?, google, "every part has its meter", |_| true)
}

#[rstest]
#[case::missing(|_| vec![])]
#[case::unreadable(|_| vec![None])]
#[case::competing(|rate: u64| vec![Some(rate), Some(rate + 1)])]
#[case::beside_an_unreadable_one(|rate| vec![Some(rate), None])]
fn a_machine_stays_listed_without_a_price_unless_each_part_has_one_readable_meter(#[case] sold: fn(u64) -> Vec<Option<u64>>) -> Outcome {
    let key = google_key("shop")?;
    METERS.into_iter().try_for_each(|(_, broken, ..)| {
        let skus = catalog(|subject, rate| if subject == broken { sold(rate) } else { vec![Some(rate)] });
        assert_offers(&key, Google { skus, is_whole: true }, broken, |meters| !meters.iter().any(|meter| broken.starts_with(meter)))
    })
}

#[test]
fn a_catalog_read_in_part_prices_no_machine_and_hides_none() -> Outcome {
    let google = Google { skus: catalog(|_, rate| vec![Some(rate)]), is_whole: false };
    assert_offers(&google_key("shop")?, google, "the second page of the catalog is refused", |_| false)
}
