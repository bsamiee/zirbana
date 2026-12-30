use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::future::OptionFuture;
use jiff::Timestamp;
use reqwest::StatusCode;
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::google::{Client, Credential, Project};
use zirbana_accounts::{Kind, Location, Lookup, ObjectReference, Provider, ProviderError, Refusal, Resource, Supplier};
use zirbana_accounts_tests::{Answers, Bytes, Cloud, Outcome, Reply, Request, Shelf, bought, census, google_key, online, reply};
use zirbana_compute::addresses::Address;
use zirbana_compute::attachments::Slot;
use zirbana_compute::disks::{self, Disk, Snapshot};
use zirbana_compute::hardware::DiskKind;
use zirbana_compute::machines::{self, AddressScope, BootDisk, Machine, NetworkAttachment, Size};
use zirbana_compute::offers::Catalog;
use zirbana_compute::quotas::{DiskOrder, MachineOrder, Order};
use zirbana_costs::rates::{Currency, Period, Rate};

use crate::azure::OWNER;

// --- [VALUES] --------------------------------------------------------------------------

const CUSTOM: &str = "custom-2-16384-ext";

const METERS: [(&str, &str, &str, u64); 28] = [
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
    ("SSD", "SSD backed PD Capacity", "GiBy.mo", 170_000_000),
    ("SSD", "Hyperdisk Balanced Capacity", "GiBy.mo", 80_000_000),
    ("SSD", "Hyperdisk Balanced IOPS", "mo", 6_000_000),
    ("SSD", "Hyperdisk Balanced Throughput", "mo", 40_000_000),
    ("GPU", "1/8 vGPU no lssd", "h", 646_880_000),
    ("LocalSSD", "vGPU G4 Instance Local SSD", "GiBy.h", 120_000),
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
}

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

fn catalog(sold: impl Fn(&str, u64) -> Vec<Option<u64>>) -> Vec<Value> {
    let money = |nanos: u64| json!({ "currencyCode": "USD", "units": (nanos / 1_000_000_000).to_string(), "nanos": nanos % 1_000_000_000 });
    let meters = METERS.into_iter().flat_map(|(group, subject, unit, rate)| {
        let sku = |usage: &str, region: &str, nanos: Option<u64>| {
            json!({
                "description": format!("{subject} running in Americas"),
                "category": { "resourceFamily": "Compute", "resourceGroup": group, "usageType": usage },
                "serviceRegions": [region],
                "pricingInfo": [{ "pricingExpression": { "usageUnit": unit, "tieredRates": [{ "startUsageAmount": 0, "unitPrice": nanos.map(money) }] } }]
            })
        };
        let here = sold(subject, rate).into_iter().map(|nanos| sku("OnDemand", "us-central1", nanos)).collect();
        [vec![sku("Preemptible", "us-central1", Some(rate / 2))], here, vec![sku("OnDemand", "us-east1", Some(rate * 2))]].concat()
    });
    meters.collect()
}

fn shelf() -> Shelf {
    Shelf::google(|objects| {
        let resources = [("zones/us-central1-a", "disks", "logs"), ("regions/us-central1", "disks", "copied"), ("regions/us-central1", "addresses", "web"), ("global", "addresses", "entry")];
        for (scope, kind, name) in resources {
            objects.stock(kind, &format!("compute/v1/projects/shop/{scope}/{kind}/{name}"), &json!({ "name": name, "id": "7000", "sizeGb": "10" }));
        }
    })
}

pub(crate) fn project(cloud: impl Cloud + 'static, key: &str, run: impl AsyncFnOnce(&Project) -> Outcome) -> Outcome {
    let location = Location { region: None, zone: Some("us-central1-a".to_owned()) };
    online(cloud, async |_| run(&Project { client: Client::connect(Credential::ServiceAccount(key))?, id: "shop".to_owned(), location }).await)
}

fn rate(want: Option<(&str, Period)>) -> Outcome<Option<Rate>> { want.map(|(amount, period)| Ok(Rate::new(amount.parse()?, Currency::USD, period)?)).transpose() }

async fn taken_over_and_removed<T: Resource>(supplier: &dyn Supplier<T>, id: &str, change: Option<T::Change<'_>>) -> Outcome<T> {
    let ids = async || Ok::<_, ProviderError>(census(supplier).await?.into_iter().map(|resource| resource.identity.id).collect::<BTreeSet<_>>());
    let listed = ids().await?;
    let reference = ObjectReference::new::<T>(supplier.read(Lookup::Id(id)).await?.ok_or("nothing is read by the ID")?.identity, Some(OWNER));
    supplier.adopt(&reference, None).await?;
    OptionFuture::from(change.as_ref().map(|change| supplier.settle(&reference, change, Uuid::new_v4(), Duration::from_mins(10)))).await.transpose()?;
    let changed = supplier.require(&reference).await?.observed;
    supplier.remove(&reference, Uuid::new_v4()).await?;
    assert_eq!(&ids().await? | &BTreeSet::from([id.to_owned()]), listed, "{id} is listed by its ID");
    assert_eq!(supplier.read(Lookup::Id(id)).await?.map(|left| left.identity), None, "{id} is removed");
    Ok(changed)
}

fn assert_offers(key: &str, google: Google, case: &str, is_priced: impl Fn(&[&str]) -> bool) -> Outcome {
    let is_whole = google.is_whole;
    let want = machines().into_iter().map(|(machine, meters, published)| {
        let rate = rate(published.filter(|_| is_priced(meters)).map(|amount| (amount, Period::Hour)))?;
        Ok((machine.get("name").and_then(Value::as_str).unwrap_or_default().to_owned(), (rate.is_none() && is_whole, rate.is_none() && !is_whole, rate)))
    });
    let want = want.collect::<Outcome<BTreeMap<_, _>>>()?;
    project(google, key, async |project| {
        let listed = project.offers(None, Timestamp::UNIX_EPOCH).await?;
        let custom = project.offer(&MachineOrder { size: &Size::Named(CUSTOM.to_owned()), .. }, Timestamp::UNIX_EPOCH).await?;
        let priced = listed.into_iter().chain([custom]).map(|offer| (offer.name, (!offer.estimate.omissions.is_empty(), !offer.estimate.failures.is_empty(), offer.estimate.rate().ok())));
        assert_eq!(priced.collect::<BTreeMap<_, _>>(), want, "each machine with whether its price is said to be unlisted or unread, and its price: {case}");
        Ok(())
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::with_the_cards_of_the_listed_size("g2-custom-24-98304", Some(2))]
#[case::of_a_size_without_listed_cards("g2-custom-64-131072", None)]
fn a_custom_machine_has_the_cards_of_the_listed_size_with_as_many_vcpus(#[case] name: &str, #[case] want: Option<u32>) -> Outcome {
    const LISTED: Answers = Answers(|request| {
        let card = || json!([{ "guestAcceleratorType": "nvidia-l4", "guestAcceleratorCount": 2 }]);
        let is_listed = request.uri().path().ends_with("/machineTypes/g2-standard-24");
        is_listed.then(|| json!({ "name": "g2-standard-24", "guestCpus": 24, "memoryMb": 98_304, "accelerators": card() }))
    });
    project(LISTED, &google_key("shop")?, async |project| {
        let gpus = match project.offer(&MachineOrder { size: &Size::Named(name.to_owned()), .. }, Timestamp::UNIX_EPOCH).await {
            Err(error) if matches!(error.refusal(), Some(Refusal::Unsupported(_))) => None,
            offer => offer?.hardware.gpus,
        };
        assert_eq!(gpus, want, "{name}");
        Ok(())
    })
}

#[test]
fn a_machine_costs_the_published_sum_of_its_billed_parts() -> Outcome {
    let google = Google { skus: catalog(|_, rate| vec![Some(rate)]), is_whole: true };
    assert_offers(&google_key("shop")?, google, "every part has its meter", |_| true)
}

#[rstest]
#[case::by_its_size_alone("pd-ssd", Some(("1.7", Period::Month)))]
#[case::by_the_rates_its_size_gives_too("hyperdisk-balanced", Some(("1.76", Period::Month)))]
#[case::by_iops_the_order_leaves_out("pd-extreme", None)]
fn a_compute_engine_disk_costs_its_capacity_and_the_performance_beyond_what_is_free(#[case] name: &str, #[case] want: Option<(&str, Period)>) -> Outcome {
    project(Google { skus: catalog(|_, rate| vec![Some(rate)]), is_whole: true }, &google_key("shop")?, async |project| {
        let kind = DiskKind { name: name.to_owned(), iops: None, throughput: None };
        let order = Order::Disk(DiskOrder { bytes: const { NonZero::new(10 << 30).unwrap() }, kind: Some(&kind), .. });
        let estimate = project.estimate(order, Timestamp::UNIX_EPOCH).await?;
        let rounded = |rate: Rate| rate.hourly().round_dp(12);
        assert_eq!(estimate.rate().ok().map(rounded), rate(want)?.map(rounded), "10 GiB of {name}: {estimate}");
        Ok(())
    })
}

#[rstest]
#[case::missing(|_| vec![])]
#[case::unreadable(|_| vec![None])]
#[case::competing(|rate: u64| vec![Some(rate), Some(rate + 1)])]
#[case::beside_an_unreadable_one(|rate| vec![Some(rate), None])]
fn a_machine_stays_listed_without_a_price_unless_each_part_has_one_readable_meter(
    #[case] sold: fn(u64) -> Vec<Option<u64>>,
    #[values("E2 Instance Ram", "Memory Optimized Upgrade Premium for Memory-optimized Instance Core", "Nvidia Tesla A100 GPU", "vGPU G4 Instance Local SSD")] broken: &str,
) -> Outcome {
    let skus = catalog(|subject, rate| if subject == broken { sold(rate) } else { vec![Some(rate)] });
    assert_offers(&google_key("shop")?, Google { skus, is_whole: true }, broken, |meters| !meters.iter().any(|meter| broken.starts_with(meter)))
}

#[test]
fn a_catalog_read_in_part_prices_no_machine_and_hides_none() -> Outcome {
    let google = Google { skus: catalog(|_, rate| vec![Some(rate)]), is_whole: false };
    assert_offers(&google_key("shop")?, google, "the second page of the catalog is refused", |_| false)
}

#[rstest]
#[case::in_a_zone("logs")]
#[case::in_a_region("projects/shop/regions/us-central1/disks/copied")]
fn a_disk_is_taken_over_grown_and_removed_by_the_id_it_is_listed_by(#[case] id: &str) -> Outcome {
    project(shelf(), &google_key("shop")?, async |project| {
        let grown = taken_over_and_removed::<Disk>(project, id, NonZero::new(20 << 30).map(disks::Change::Grow)).await?;
        assert_eq!(grown.bytes, Some(20 << 30), "{id}");
        Ok(())
    })
}

#[rstest]
#[case::in_a_region("web")]
#[case::in_every_region("projects/shop/global/addresses/entry")]
fn an_address_is_taken_over_and_removed_by_the_id_it_is_listed_by(#[case] id: &str) -> Outcome {
    project(shelf(), &google_key("shop")?, async |project| taken_over_and_removed::<Address>(project, id, None).await.map(drop))
}

#[test]
fn an_address_and_a_regional_disk_are_found_at_the_server_of_another_zone_and_not_at_its_namesake() -> Outcome {
    const ZONES: [&str; 2] = ["us-central1-a", "us-central1-b"];
    let shelf = Shelf::google(|objects| {
        for zone in ZONES {
            let place = format!("projects/shop/zones/{zone}/instances/web");
            let (card, data) = (json!({ "name": "nic1", "accessConfigs": [{ "natIP": "203.0.113.7" }] }), json!({ "deviceName": "data", "source": "projects/shop/regions/us-central1/disks/data" }));
            objects.stock("instances", &format!("compute/v1/{place}"), &json!({ "name": "web", "id": "7000", "networkInterfaces": [card], "disks": [data] }));
        }
        let users = [format!("projects/shop/zones/{}/instances/web", ZONES[1])];
        for (kind, name) in [("addresses", "entry"), ("disks", "data")] {
            let resource = json!({ "name": name, "id": "7000", "address": "203.0.113.7", "users": users });
            objects.stock(kind, &format!("compute/v1/projects/shop/regions/us-central1/{kind}/{name}"), &resource);
        }
    });
    project(shelf, &google_key("shop")?, async |project| {
        let (addresses, disks): (&dyn Supplier<Address>, &dyn Supplier<Disk>) = (project, project);
        let entry = addresses.read(Lookup::Id("entry")).await?.ok_or("the address is gone")?.observed;
        let data = disks.read(Lookup::Id("projects/shop/regions/us-central1/disks/data")).await?.ok_or("the disk is gone")?.observed;
        let found = ZONES.map(|zone| {
            let location = Location { region: None, zone: Some(zone.to_owned()) };
            let slot = |interface| Slot { machine: "web", location: Some(&location), interface: Some(interface) };
            (entry.is_at(Provider::Google, slot("nic1")), data.attached.iter().any(|attachment| attachment.is_at(Provider::Google, slot("data"))))
        });
        assert_eq!(found, [(false, false), (true, true)], "{entry:?} {data:?}");
        Ok(())
    })
}

#[test]
fn a_machine_taken_back_by_its_lost_mark_brings_its_boot_disk_along() -> Outcome {
    const PLACE: &str = "projects/shop/zones/us-central1-a";
    const LOST: Uuid = Uuid::from_u128(3);
    let shelf = Shelf::google(|objects| {
        let boot = json!({ "boot": true, "autoDelete": true, "deviceName": "boot", "source": format!("{PLACE}/disks/root") });
        let marks = json!({ "owning-request": LOST });
        let server = json!({ "name": "web", "id": "7000", "labels": marks, "status": "TERMINATED", "machineType": "machineTypes/e2-small", "zone": "zones/us-central1-a", "disks": [boot] });
        let disk = json!({ "name": "root", "id": "7000", "labels": marks, "status": "READY", "sizeGb": "10", "users": [format!("{PLACE}/instances/web")] });
        [("instances", "web", server), ("disks", "root", disk)].iter().for_each(|(kind, name, resource)| objects.stock(kind, &format!("compute/v1/{PLACE}/{kind}/{name}"), resource));
    });
    project(shelf, &google_key("shop")?, async |project| {
        let (machines, disks): (&dyn Supplier<Machine>, &dyn Supplier<Disk>) = (project, project);
        let web = ObjectReference::new::<Machine>(machines.read(Lookup::Id("web")).await?.ok_or("the machine is gone")?.identity, Some(OWNER));
        machines.adopt(&web, Some(LOST)).await?;
        let root = disks.read(Lookup::Id("root")).await?.and_then(|disk| disk.owning_request());
        machines.remove(&web, Uuid::new_v4()).await?;
        assert_eq!((root, machines.read(Lookup::Id("web")).await?, disks.read(Lookup::Id("root")).await?), (Some(OWNER), None, None), "the disk takes the new owner and leaves with the machine");
        Ok(())
    })
}

#[test]
fn a_removed_machine_leaves_every_disk_it_was_told_to_keep() -> Outcome {
    let shelf = Shelf::google(|objects| {
        let disks = ["boot", "data", "logs"].map(|name| {
            let place = format!("compute/v1/projects/shop/zones/us-central1-a/disks/{name}");
            objects.stock("disks", &place, &json!({ "name": name, "id": "7000", "sizeGb": "10" }));
            json!({ "boot": name == "boot", "autoDelete": true, "deviceName": name, "source": format!("https://www.googleapis.com/{place}") })
        });
        objects.stock("instances", "compute/v1/projects/shop/zones/us-central1-a/instances/web", &json!({ "name": "web", "id": "7000", "disks": disks }));
    });
    project(shelf, &google_key("shop")?, async |project| {
        let keep = machines::DiskRetention::Retain;
        taken_over_and_removed::<Machine>(project, "web", Some(machines::Change::Retain(machines::DiskDisposition { boot: keep, data: keep }))).await?;
        let left = census::<Disk>(project).await?.into_iter().map(|disk| disk.identity.id).collect::<BTreeSet<_>>();
        assert_eq!(left, BTreeSet::from(["boot", "data", "logs"].map(str::to_owned)), "the disks after the machine was removed");
        Ok(())
    })
}

#[rstest]
#[case::still_being_taken("creating", |refusal| matches!(refusal, Refusal::State(_)))]
#[case::that_failed("failed", |refusal| matches!(refusal, Refusal::State(_)))]
#[case::larger_than_the_disk("large", |refusal| matches!(refusal, Refusal::Unsupported(_)))]
fn no_disk_is_ordered_from_a_snapshot(#[case] id: &str, #[case] is_expected: fn(Refusal) -> bool) -> Outcome {
    let shelf = Shelf::google(|objects| {
        for (name, status, size) in [("creating", "CREATING", "10"), ("failed", "FAILED", "10"), ("large", "READY", "20")] {
            objects.stock("snapshots", &format!("compute/v1/projects/shop/global/snapshots/{name}"), &json!({ "name": name, "id": "7000", "status": status, "diskSizeGb": size }));
        }
    });
    project(shelf, &google_key("shop")?, async |project| {
        let (disks, snapshots): (&dyn Supplier<Disk>, &dyn Supplier<Snapshot>) = (project, project);
        let snapshot = ObjectReference::new::<Snapshot>(snapshots.read(Lookup::Id(id)).await?.ok_or("the snapshot is gone")?.identity, None);
        let ordered = disks.create(disks::Request { bytes: const { NonZero::new(10 << 30).unwrap() }, kind: None, snapshot: Some(&snapshot) }, Uuid::new_v4()).await;
        assert!(ordered.as_ref().err().and_then(ProviderError::refusal).is_some_and(is_expected), "{ordered:?}");
        assert_eq!(census(disks).await?, Vec::new(), "nothing was ordered");
        Ok(())
    })
}

#[rstest]
#[case::with_a_disk_of_another_owner("foreign")]
#[case::with_a_disk_another_machine_has_too("shared")]
fn a_machine_stays_while_its_removal_would_delete_what_others_use(#[case] id: &str) -> Outcome {
    const PLACE: &str = "projects/shop/zones/us-central1-a";
    let shelf = Shelf::google(|objects| {
        for (name, owner, users) in [("foreign", Uuid::from_u128(8), vec!["foreign"]), ("shared", OWNER, vec!["shared", "other"])] {
            let data = json!({ "autoDelete": true, "deviceName": "data", "source": format!("{PLACE}/disks/{name}") });
            objects.stock("instances", &format!("compute/v1/{PLACE}/instances/{name}"), &json!({ "name": name, "id": "7000", "labels": { "owning-request": OWNER }, "disks": [data] }));
            let users = users.into_iter().map(|user| format!("{PLACE}/instances/{user}")).collect::<Vec<_>>();
            objects.stock("disks", &format!("compute/v1/{PLACE}/disks/{name}"), &json!({ "name": name, "id": "7000", "labels": { "owning-request": owner }, "users": users }));
        }
    });
    project(shelf, &google_key("shop")?, async |project| {
        let machines: &dyn Supplier<Machine> = project;
        let machine = ObjectReference::new::<Machine>(machines.read(Lookup::Id(id)).await?.ok_or("the machine is gone")?.identity, Some(OWNER));
        let removed = machines.remove(&machine, Uuid::new_v4()).await;
        assert_eq!(removed.as_ref().err().and_then(ProviderError::refusal), Some(Refusal::Foreign), "{removed:?}");
        assert_eq!(machines.require(&machine).await?.identity, machine.identity);
        Ok(())
    })
}

#[rstest]
#[case::without_ipv6(None, None, &[])]
#[case::with_an_internal_range(Some(AddressScope::Private), Some("IPV4_IPV6"), &[])]
#[case::with_an_external_range(Some(AddressScope::Public), Some("IPV4_IPV6"), &["DIRECT_IPV6"])]
fn a_new_server_takes_an_ipv6_address_from_the_range_of_its_subnet(#[case] ipv6: Option<AddressScope>, #[case] stack: Option<&str>, #[case] public: &[&str]) -> Outcome {
    let shelf = Shelf::google(|objects| objects.stock("projects", "compute/v1/projects/shop", &json!({ "name": "shop" })));
    project(shelf, &google_key("shop")?, async |project| {
        let launch = machines::google::Launch { image: "debian".to_owned(), network: None, subnetwork: None, external_ip: false, user: "deploy".to_owned() };
        let network =
            NetworkAttachment { provider: Provider::Google, network: "global/networks/shop".to_owned(), subnet: "regions/us-central1/subnetworks/web".to_owned(), ip_forwarding: false, ipv6 };
        let size = Size::Named("e2-small".to_owned());
        let order = machines::Request { name: "web", size: &size, boot: BootDisk::default(), network: Some(&network), public_key: "ssh-ed25519 AAAA web", port: None, launch: &launch };
        let web = bought::<Machine>(project, order, OWNER).await?;
        let instance = <Machine as Kind<Project>>::fetch(project, &web.identity.id).await?.ok_or("the server is gone")?;
        let interface = instance.network_interfaces.first().ok_or("the server has no network interface")?;
        let configurations = interface.ipv_6_access_configs.iter().filter_map(|config| config.r#type.as_ref()?.name()).collect::<Vec<_>>();
        assert_eq!((interface.stack_type.as_ref().and_then(|stack| stack.name()), configurations.as_slice()), (stack, public));
        Ok(())
    })
}
