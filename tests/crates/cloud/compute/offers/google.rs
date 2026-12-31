use core::iter;
use std::collections::BTreeMap;

use reqwest::StatusCode;
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts::Refusal;
use zirbana_accounts_tests::{Cloud, Outcome, Shelf, online, reply};
use zirbana_compute::machines::Size;
use zirbana_compute::offers::{Availability, Catalog, MachineOrder, Offer};
use zirbana_costs::rates::{Currency, Period, Rate};

use super::TODAY;
use crate::accounts::{ZONE, google};

// --- [FIXTURES] ------------------------------------------------------------------------

const CUSTOM: &str = "custom-2-16384-ext";

const METERS: [(&str, &str, u64); 28] = [
    ("E2 Instance Core", "h", 21_811_590),
    ("E2 Instance Ram", "GiBy.h", 2_923_530),
    ("E2 Custom Instance Core", "h", 22_902_170),
    ("Memory-optimized Instance Core", "h", 34_800_000),
    ("Memory-optimized Instance Ram", "GiBy.h", 5_100_000),
    ("Memory Optimized Upgrade Premium for Memory-optimized Instance Core", "h", 4_524_000),
    ("Memory Optimized Upgrade Premium for Memory-optimized Instance Ram", "GiBy.h", 663_000),
    ("A2 Instance Core", "h", 31_611_000),
    ("A2 Instance Ram", "GiBy.h", 4_237_000),
    ("Nvidia Tesla A100 GPU", "h", 2_933_908_000),
    ("Nvidia Tesla A100 80GB GPU", "h", 3_500_000_000),
    ("Custom Instance Core", "h", 33_191_550),
    ("Custom Instance Ram", "GiBy.h", 4_448_850),
    ("Custom Extended Instance Ram", "GiBy.h", 9_550_000),
    ("Micro Instance with burstable CPU", "h", 7_600_000),
    ("C4D Instance Core", "h", 32_703_500),
    ("C4D Instance Ram", "GBy.h", 3_495_578),
    ("M4 Instance Core", "h", 18_278_400),
    ("M4 Instance Ram", "GiBy.h", 4_570_000),
    ("M4 Sole Tenancy Instance Core", "h", 20_106_240),
    ("M4Ultramem224 Instance Ram", "GiBy.h", 6_000_000),
    ("M4Ultramem224 Instance Core", "h", 24_000_000),
    ("SSD backed PD Capacity", "GiBy.mo", 170_000_000),
    ("Hyperdisk Balanced Capacity", "GiBy.mo", 80_000_000),
    ("Hyperdisk Balanced IOPS", "mo", 6_000_000),
    ("Hyperdisk Balanced Throughput", "mo", 40_000_000),
    ("1/8 vGPU no lssd", "h", 646_880_000),
    ("vGPU G4 Instance Local SSD", "GiBy.h", 120_000),
];

fn machines() -> [(Value, &'static [&'static str], Option<&'static str>); 14] {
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
        (
            json!({ "name": "g4-standard-12", "guestCpus": 12, "memoryMb": 46_080, "accelerators": cards("nvidia-rtx-pro-6000", 1), "bundledLocalSsds": { "partitionCount": 1 } }),
            &["1/8 vGPU", "vGPU G4"],
            Some("1.33876"),
        ),
        (json!({ "name": CUSTOM }), &["Custom"], Some("0.15286815")),
    ]
}

fn name(machine: &Value) -> &str { machine.get("name").and_then(Value::as_str).unwrap_or_default() }

pub(super) fn list(sold: impl Fn(&str, u64) -> Vec<Option<u64>> + Send + Sync + 'static) -> Shelf {
    let money = |nanos: u64| json!({ "currencyCode": "USD", "units": (nanos / 1_000_000_000).to_string(), "nanos": nanos % 1_000_000_000 });
    Shelf::google(move |objects| {
        objects.publish("pageSize", &json!(METERS.len()));
        objects.stock("zones", ZONE, &json!({ "status": "UP" }));
        for (machine, ..) in machines().iter().filter(|(machine, ..)| name(machine) != CUSTOM) {
            objects.stock("machineTypes", &format!("{ZONE}/machineTypes/{}", name(machine)), machine);
        }
        for (meter, (subject, unit, rate)) in METERS.into_iter().enumerate() {
            let here = sold(subject, rate).into_iter().map(|nanos| ("OnDemand", "us-central1", nanos));
            let others = [("Preemptible", "us-central1", Some(rate / 2)), ("OnDemand", "us-east1", Some(rate * 2))];
            for (number, (usage, region, nanos)) in iter::chain(others, here).enumerate() {
                let price = json!({ "usageUnit": unit, "tieredRates": [{ "startUsageAmount": 0, "unitPrice": nanos.map(money) }] });
                let sku = json!({
                    "description": format!("{subject} running in Americas"), "category": { "resourceFamily": "Compute", "usageType": usage },
                    "serviceRegions": [region], "pricingInfo": [{ "pricingExpression": price }]
                });
                objects.stock("skus", &format!("v1/services/6F81-5844-456A/skus/{meter:02}-{number}"), &sku);
            }
        }
    })
}

fn assert_prices(cloud: impl Cloud + 'static, is_whole: bool, is_priced: impl Fn(&[&str]) -> bool) -> Outcome {
    let want = machines().into_iter().map(|(machine, meters, published)| {
        let amount = published.filter(|_| is_priced(meters)).map(str::parse::<Decimal>).transpose()?;
        let rate = amount.map(|amount| Rate::new(amount, Currency::USD, Period::Hour)).transpose()?;
        Ok((name(&machine).to_owned(), (rate.is_none() && is_whole, rate.is_none() && !is_whole, rate)))
    });
    let want = want.collect::<Outcome<BTreeMap<_, _>>>()?;
    online(cloud, async |_| {
        let project = google()?;
        let listed = project.offers(None, TODAY).await?;
        let custom = project.offer(&MachineOrder { size: &Size::Named(CUSTOM.to_owned()), .. }, TODAY).await?;
        let is_offered = |offer: &Offer| offer.locations.iter().all(|place| place.availability == Availability::Offered);
        assert!(listed.iter().all(is_offered) && !is_offered(&custom), "a size that the zone does not list is none it offers");
        let priced = iter::chain(listed, [custom]).map(|offer| {
            let is_gap = |is_unread| offer.estimate.gaps.iter().any(|gap| gap.is_unread() == is_unread);
            (offer.name.clone(), (is_gap(false), is_gap(true), offer.estimate.rate().ok()))
        });
        assert_eq!(priced.collect::<BTreeMap<_, _>>(), want, "each machine with whether its price is said to be unlisted or unread, and its price");
        Ok(())
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_machine_costs_the_published_sum_of_its_billed_parts() -> Outcome { assert_prices(list(|_, rate| vec![Some(rate)]), true, |_| true) }

#[rstest]
#[case::missing(|_| vec![])]
#[case::unreadable(|_| vec![None])]
#[case::competing(|rate: u64| vec![Some(rate), Some(rate + 1)])]
#[case::beside_an_unreadable_one(|rate| vec![Some(rate), None])]
fn a_machine_stays_listed_without_a_price_unless_each_part_has_one_readable_meter(
    #[case] sold: fn(u64) -> Vec<Option<u64>>,
    #[values("E2 Instance Ram", "Memory Optimized Upgrade Premium for Memory-optimized Instance Core", "Nvidia Tesla A100 GPU", "vGPU G4 Instance Local SSD")] broken: &'static str,
) -> Outcome {
    let shelf = list(move |subject, rate| if subject == broken { sold(rate) } else { vec![Some(rate)] });
    assert_prices(shelf, true, |meters| !meters.iter().any(|meter| broken.starts_with(meter)))
}

#[test]
fn a_catalog_read_in_part_prices_no_machine_and_hides_none() -> Outcome {
    let cut = list(|_, rate| vec![Some(rate)]).answering(usize::MAX, |request| {
        let is_second = request.uri().query().is_some_and(|query| query.contains(&format!("pageToken={}", METERS.len())));
        is_second.then(|| reply(StatusCode::NOT_FOUND, "{}"))
    });
    assert_prices(cut, false, |_| false)
}

#[rstest]
#[case::with_the_cards_of_the_listed_size("g2-custom-24-98304", Some(2))]
#[case::of_a_size_without_listed_cards("g2-custom-64-131072", None)]
fn a_custom_machine_has_the_cards_of_the_listed_size_with_as_many_vcpus(#[case] name: &str, #[case] want: Option<u32>) -> Outcome {
    let shelf = Shelf::google(|objects| {
        let cards = json!([{ "guestAcceleratorType": "nvidia-l4", "guestAcceleratorCount": 2 }]);
        objects.stock("machineTypes", &format!("{ZONE}/machineTypes/g2-standard-24"), &json!({ "name": "g2-standard-24", "guestCpus": 24, "memoryMb": 98_304, "accelerators": cards }));
    });
    online(shelf, async |_| {
        let gpus = match google()?.offer(&MachineOrder { size: &Size::Named(name.to_owned()), .. }, TODAY).await {
            Err(error) if matches!(error.refusal(), Some(Refusal::Unsupported(_))) => None,
            offer => offer?.hardware.gpus,
        };
        assert_eq!(gpus, want, "{name}");
        Ok(())
    })
}
