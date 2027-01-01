use core::iter;
use std::collections::BTreeMap;

use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts_tests::{Outcome, Shelf, online};
use zirbana_compute::machines::{self, MachineOrder};
use zirbana_compute::offers::{Availability, Catalog};

use super::TODAY;
use crate::accounts::{ZONE, google, order};

// --- [VALUES] --------------------------------------------------------------------------

const METERS: [(&str, &str, u64); 31] = [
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
    ("Storage PD Capacity", "GiBy.mo", 40_000_000),
    ("SSD backed PD Capacity", "GiBy.mo", 170_000_000),
    ("Hyperdisk Balanced Capacity", "GiBy.mo", 80_000_000),
    ("Hyperdisk Balanced IOPS", "mo", 6_000_000),
    ("Hyperdisk Balanced Throughput", "mo", 40_000_000),
    ("1/8 vGPU no lssd", "h", 646_880_000),
    ("vGPU G4 Instance Local SSD", "GiBy.h", 120_000),
    ("External IP Charge on a Standard VM", "h", 5_000_000),
    ("Static Ip Charge", "h", 10_000_000),
];

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn list(sold: impl Fn(&str, u64) -> Vec<Option<u64>> + Send + Sync + 'static) -> Shelf {
    let money = |nanos: u64| json!({ "currencyCode": "USD", "units": (nanos / 1_000_000_000).to_string(), "nanos": nanos % 1_000_000_000 });
    let counted = |rows: &[(&str, u32, u32)]| json!({ "quotas": rows.iter().map(|(metric, used, limit)| json!({ "metric": metric, "usage": used, "limit": limit })).collect::<Value>() });
    let limit = |dimensions: Value, value: &str| json!({ "dimensions": dimensions, "details": { "value": value }, "applicableLocations": ["us-central1"] });
    Shelf::google(move |objects| {
        objects.publish("pageSize", &json!(METERS.len()));
        objects.stock(ZONE, &json!({ "status": "UP" }));
        machines().into_iter().for_each(|(name, shape, ..)| objects.stock(&format!("{ZONE}/machineTypes/{name}"), &shape));
        for (meter, (subject, unit, rate)) in METERS.into_iter().enumerate() {
            let here = sold(subject, rate).into_iter().map(|nanos| ("OnDemand", "us-central1", nanos));
            let others = [("Preemptible", "us-central1", Some(rate / 2)), ("OnDemand", "us-east1", Some(rate * 2))];
            for (number, (usage, region, nanos)) in iter::chain(others, here).enumerate() {
                let price = json!({ "usageUnit": unit, "tieredRates": [{ "startUsageAmount": 0, "unitPrice": nanos.map(money) }] });
                let sku = json!({
                    "description": format!("{subject} running in Americas"), "category": { "resourceFamily": "Compute", "usageType": usage },
                    "serviceRegions": [region], "pricingInfo": [{ "pricingExpression": price }]
                });
                objects.stock(&format!("v1/services/6F81-5844-456A/skus/{meter:02}-{number}"), &sku);
            }
        }
        objects.stock("compute/v1/projects/shop", &counted(&[("CPUS_ALL_REGIONS", 8, 32), ("GPUS_ALL_REGIONS", 1, 4)]));
        let regional = counted(&[
            ("CPUS", 2, 24),
            ("M2_CPUS", 4, 416),
            ("TPU_V5P_CHIPS", 4, 16),
            ("INSTANCES", 1, 24),
            ("IN_USE_ADDRESSES", 2, 8),
            ("STATIC_ADDRESSES", 3, 8),
            ("STATIC_EXTERNAL_IPV6_ADDRESS_RANGES", 4, 8),
            ("DISKS_TOTAL_GB", 50, 500),
            ("SSD_TOTAL_GB", 70, 500),
            ("HDB_TOTAL_GB", 100, 500),
            ("HDB_TOTAL_IOPS", 6_000, 160_000),
            ("HDB_TOTAL_THROUGHPUT", 150, 2_000),
        ]);
        objects.stock("compute/v1/projects/shop/regions/us-central1", &regional);
        let vcpus =
            [limit(json!({}), "12"), limit(json!({ "vm_family": "C4D" }), "24"), limit(json!({ "region": "us-east1" }), "96"), limit(json!({ "region": "us-central1", "vm_family": "C4D" }), "48")];
        for (metric, title, limits) in [
            ("cpus_per_vm_family", "", vcpus.as_slice()),
            ("gpus_per_gpu_family", "", &[limit(json!({}), "8")]),
            ("tpus_per_tpu_family", "", &[limit(json!({}), "0")]),
            ("tpu_v5p_chips", "TPU v5p chips", &[]),
        ] {
            let quota = json!({ "metric": format!("compute.googleapis.com/{metric}"), "metricDisplayName": title, "dimensionsInfos": limits });
            objects.stock(&format!("v1/projects/shop/locations/global/services/compute.googleapis.com/quotaInfos/{metric}"), &quota);
        }
        objects.stock("v3/projects/shop/timeSeries", &json!({ "timeSeries": [] }));
        let slots = json!({ "assuredCount": "3", "inUseCount": "1", "instanceProperties": { "machineType": "e2-standard-2" } });
        objects.publish("reservations", &json!({ "name": "", "status": "READY" }));
        objects.stock(&format!("{ZONE}/reservations/spare"), &json!({ "specificReservation": slots }));
        objects.stock(
            "compute/v1/projects/debian-cloud/global/images/family/debian-13",
            &json!({ "name": "debian-13", "diskSizeGb": "10", "licenses": ["projects/debian-cloud/global/licenses/debian-13"] }),
        );
    })
}

pub(super) fn server(size: &str) -> MachineOrder { order(size, machines::google::Launch { image: "projects/debian-cloud/global/images/family/debian-13".to_owned(), external_ip: true, .. }) }

fn machines() -> [(&'static str, Value, &'static [&'static str], Option<&'static str>); 17] {
    let sized = |vcpus: u32, mebibytes: u32| json!({ "guestCpus": vcpus, "memoryMb": mebibytes });
    let shared = |mebibytes: u32| json!({ "guestCpus": 2, "memoryMb": mebibytes, "isSharedCpu": true });
    let with_cards = |vcpus: u32, mebibytes: u32, kind: &str, count: u32, disks: u32| {
        let cards = json!([{ "guestAcceleratorType": kind, "guestAcceleratorCount": count }]);
        json!({ "guestCpus": vcpus, "memoryMb": mebibytes, "accelerators": cards, "bundledLocalSsds": { "partitionCount": disks } })
    };
    [
        ("e2-micro", shared(1_024), &["E2 Instance"], Some("0.008376428")),
        ("e2-small", shared(2_048), &["E2 Instance"], Some("0.016752855")),
        ("e2-medium", shared(4_096), &["E2 Instance"], Some("0.03350571")),
        ("e2-standard-2", sized(2, 8_192), &["E2 Instance"], Some("0.06701142")),
        ("e2-unheard-of", shared(512), &[], None),
        ("custom-2-16384-ext", sized(2, 16_384), &["Custom"], Some("0.15286815")),
        ("f1-micro", shared(614), &["Micro Instance"], Some("0.0076")),
        ("c4d-standard-2", sized(2, 7_168), &["C4D Instance"], Some("0.091680438")),
        ("m1-ultramem-160", sized(160, 3_936_256), &["Memory-optimized"], Some("25.1724")),
        ("m2-ultramem-208", sized(208, 6_029_312), &["Memory-optimized", "Memory Optimized Upgrade"], Some("42.111936")),
        ("m4-ultramem-224", sized(224, 6_094_848), &["M4Ultramem224"], Some("41.088")),
        ("a2-highgpu-2g", with_cards(24, 174_080, "nvidia-tesla-a100", 2, 0), &["A2 Instance", "Nvidia Tesla A100 GPU"], Some("7.34677")),
        ("a2-ultragpu-1g", with_cards(12, 174_080, "nvidia-a100-80gb", 1, 1), &[], None),
        ("g2-standard-24", with_cards(24, 98_304, "nvidia-l4", 2, 0), &[], None),
        ("g2-custom-24-98304", with_cards(24, 98_304, "nvidia-l4", 2, 0), &[], None),
        ("g4-standard-12", with_cards(12, 46_080, "nvidia-rtx-pro-6000", 1, 1), &["1/8 vGPU", "vGPU G4"], Some("1.33876")),
        ("ct5p-hightpu-4t", sized(208, 458_752), &[], None),
    ]
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::as_published("", |rate: u64| vec![Some(rate)])]
#[case::without_the_meter_of_a_part("E2 Instance Ram", |_: u64| vec![])]
#[case::with_an_unreadable_meter("Memory Optimized Upgrade Premium for Memory-optimized Instance Core", |_: u64| vec![None])]
#[case::with_two_meters_for_one_part("Nvidia Tesla A100 GPU", |rate: u64| vec![Some(rate), Some(rate + 1)])]
#[case::with_an_unreadable_meter_beside_the_right_one("vGPU G4 Instance Local SSD", |rate: u64| vec![Some(rate), None])]
fn a_machine_costs_the_sum_of_its_billed_parts_and_stays_listed_without_one(#[case] broken: &'static str, #[case] sold: fn(u64) -> Vec<Option<u64>>) -> Outcome {
    let shelf = list(move |subject, rate| if subject == broken { sold(rate) } else { vec![Some(rate)] });
    let want = machines().into_iter().map(|(name, _, meters, published)| {
        let amount = published.filter(|_| !meters.iter().any(|meter| broken.starts_with(meter))).map(str::parse::<Decimal>).transpose()?;
        Ok((name.to_owned(), amount))
    });
    let want = want.collect::<Outcome<BTreeMap<_, _>>>()?;
    online(shelf, async |_| {
        let listed = google()?.offers(None, TODAY).await?;
        assert!(listed.iter().all(|offer| offer.locations.iter().all(|place| place.availability == Availability::Offered)), "{listed:?}");
        let priced = listed.into_iter().map(|offer| (offer.name, offer.estimate.cost().ok().map(|cost| cost.hourly.round_dp(9))));
        assert_eq!(priced.collect::<BTreeMap<_, _>>(), want);
        Ok(())
    })
}
