#![cfg(target_os = "linux")]

use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::future::OptionFuture;
use google_cloud_billing_v1::model::geo_taxonomy::Type;
use google_cloud_billing_v1::model::{GeoTaxonomy, Sku};
use jiff::Timestamp;
use reqwest::{Method, StatusCode};
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::google::{Client, Credential, Project};
use zirbana_accounts::{Location, Lookup, ProviderError, Recorded, Resource, Supplier};
use zirbana_accounts_tests::{Answers, Bytes, Cloud, Outcome, Reply, Request, Shelf, census, google_key, online, reply};
use zirbana_compute::addresses::Address;
use zirbana_compute::disks::{self, Disk, DiskKind};
use zirbana_compute::inventory::{Compute, KeyAuthority, LoginKey};
use zirbana_compute::machines::{self, BootDisk, Machine, Size};
use zirbana_compute::offers::Catalog;
use zirbana_costs::prices::google::{covers, price};
use zirbana_costs::prices::{Measure, Period, Price};

// --- [VALUES] --------------------------------------------------------------------------

const CUSTOM: &str = "custom-2-16384-ext";

const METERS: [(&str, &str, &str, u64); 23] = [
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

fn shelf() -> Shelf {
    Shelf::google(|objects| {
        let held = [("zones/us-central1-a", "disks", "logs"), ("regions/us-central1", "disks", "copied"), ("regions/us-central1", "addresses", "web"), ("global", "addresses", "entry")];
        for (scope, kind, name) in held {
            objects.stock(kind, &format!("compute/v1/projects/shop/{scope}/{kind}/{name}"), &json!({ "name": name, "id": "7000", "sizeGb": "10" }));
        }
    })
}

fn project(cloud: impl Cloud + 'static, key: &str, run: impl AsyncFnOnce(&Project) -> Outcome) -> Outcome {
    let location = Location { region: None, zone: Some("us-central1-a".to_owned()) };
    online(cloud, async |_| run(&Project { client: Client::connect(Credential::ServiceAccount(key))?, id: "shop".to_owned(), location }).await)
}

fn priced(want: Option<(&str, Measure, Period)>) -> Outcome<Option<(Decimal, String, Measure, Period)>> {
    Ok(want.map(|(amount, measure, period)| amount.parse::<Decimal>().map(|amount| (amount, "USD".to_owned(), measure, period))).transpose()?)
}

async fn taken_over_and_removed<T: Resource>(supplier: &dyn Supplier<T>, id: &str, change: Option<T::Change<'_>>) -> Outcome<T> {
    let ids = async || Ok::<_, ProviderError>(census(supplier).await?.into_iter().map(|found| found.identity.id).collect::<BTreeSet<_>>());
    let listed = ids().await?;
    let found = supplier.read(Lookup::Id(id)).await?.ok_or("nothing is read by the ID")?;
    let held = Recorded { identity: found.identity, owner: Some(Uuid::from_u128(7)), account: None, scope: None };
    supplier.adopt(&held, None).await?;
    OptionFuture::from(change.as_ref().map(|change| supplier.change(&held, change, Uuid::new_v4()))).await.transpose()?;
    let changed = supplier.require(&held).await?.observed;
    supplier.remove(&held, Uuid::new_v4()).await?;
    assert_eq!(&ids().await? | &BTreeSet::from([id.to_owned()]), listed, "{id} is listed by its ID");
    assert_eq!(supplier.read(Lookup::Id(id)).await?.map(|left| left.identity), None, "{id} is removed");
    Ok(changed)
}

fn assert_offers(key: &str, google: Google, case: &str, is_priced: impl Fn(&[&str]) -> bool) -> Outcome {
    let want = machines().into_iter().map(|(machine, meters, published)| {
        let price = priced(published.filter(|_| is_priced(meters)).map(|amount| (amount, Measure::Item, Period::Hour)))?;
        Ok((machine.get("name").and_then(Value::as_str).unwrap_or_default().to_owned(), (price.is_none(), price.into_iter().collect::<Vec<_>>())))
    });
    let want = want.collect::<Outcome<BTreeMap<_, _>>>()?;
    project(google, key, async |project| {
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
    assert_eq!(price(&sku).ok().map(rate), priced(want)?, "{tiers:?} per {unit}");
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
#[case::billed_by_its_size_alone("pd-ssd", Some(("1.7", Measure::Item, Period::Month)))]
#[case::billed_by_its_rates_too("hyperdisk-balanced", None)]
fn a_disk_has_a_price_only_if_its_size_decides_it(#[case] name: &str, #[case] want: Option<(&str, Measure, Period)>) -> Outcome {
    project(Google { skus: catalog(|_, rate| vec![Some(rate)]), is_whole: true }, &google_key("shop")?, async |project| {
        let kind = DiskKind { name: name.to_owned(), iops: None, throughput: None };
        let found = project.disk_price(Some(&kind), NonZero::new(10 << 30).ok_or("a size")?, Timestamp::UNIX_EPOCH).await?;
        assert_eq!(found.map(rate), priced(want)?, "10 GiB of {name}");
        Ok(())
    })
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
fn a_machine_taken_back_by_its_lost_mark_brings_its_boot_disk_along() -> Outcome {
    const PLACE: &str = "projects/shop/zones/us-central1-a";
    const LOST: Uuid = Uuid::from_u128(3);
    let owner = Uuid::from_u128(7);
    let shelf = Shelf::google(|objects| {
        let boot = json!({ "boot": true, "autoDelete": true, "deviceName": "boot", "source": format!("{PLACE}/disks/root") });
        let marks = json!({ "owning-request": LOST });
        let server = json!({ "name": "web", "id": "7000", "labels": marks, "status": "TERMINATED", "machineType": "machineTypes/e2-small", "zone": "zones/us-central1-a", "disks": [boot] });
        let disk = json!({ "name": "root", "id": "7000", "labels": marks, "status": "READY", "sizeGb": "10", "users": [format!("{PLACE}/instances/web")] });
        [("instances", "web", server), ("disks", "root", disk)].iter().for_each(|(kind, name, stated)| objects.stock(kind, &format!("compute/v1/{PLACE}/{kind}/{name}"), stated));
    });
    project(shelf, &google_key("shop")?, async |project| {
        let (machines, disks): (&dyn Supplier<Machine>, &dyn Supplier<Disk>) = (project, project);
        let found = machines.read(Lookup::Id("web")).await?.ok_or("the machine is gone")?;
        let held = Recorded { identity: found.identity, owner: Some(owner), account: None, scope: None };
        machines.adopt(&held, Some(LOST)).await?;
        let root = disks.read(Lookup::Id("root")).await?.and_then(|disk| disk.owning_request());
        machines.remove(&held, Uuid::new_v4()).await?;
        assert_eq!((root, machines.read(Lookup::Id("web")).await?, disks.read(Lookup::Id("root")).await?), (Some(owner), None, None), "the disk takes the new owner and leaves with the machine");
        Ok(())
    })
}

#[test]
fn a_missing_project_leaves_ssh_key_authority_unresolved() -> Outcome {
    let shelf = Shelf::google(|objects| {
        objects.stock("instances", "compute/v1/projects/shop/zones/us-central1-a/instances/web", &json!({ "name": "web", "id": "7000", "zone": "zones/us-central1-a" }));
    });
    project(shelf, &google_key("shop")?, async |project| {
        let machines: &dyn Supplier<Machine> = project;
        let web = machines.read(Lookup::Id("web")).await?.ok_or("the machine is gone")?;
        let authority = project.key_authority(&web, LoginKey { user: "deploy", public: "ssh-ed25519 AAAA" }).await;
        assert!(authority.is_err_and(|error| error.status() == Some(StatusCode::NOT_FOUND)));
        Ok(())
    })
}

#[test]
fn a_key_comment_containing_the_provider_name_keeps_its_instance_authority() -> Outcome {
    let shelf = Shelf::google(|objects| {
        let keys = "deploy:ssh-ed25519 AAAA google-ssh-workstation\ndeploy:ssh-ed25519 BBBB google-ssh {\"userName\":\"deploy\",\"expireOn\":\"2030-04-01T00:00:00+0000\"}";
        let items = json!([{ "key": "enable-oslogin", "value": "false" }, { "key": "block-project-ssh-keys", "value": "true" }, { "key": "ssh-keys", "value": keys }]);
        objects.stock("instances", "compute/v1/projects/shop/zones/us-central1-a/instances/web", &json!({ "name": "web", "id": "7000", "metadata": { "items": items } }));
    });
    project(shelf, &google_key("shop")?, async |project| {
        let machines: &dyn Supplier<Machine> = project;
        let web = machines.read(Lookup::Id("web")).await?.ok_or("the machine is gone")?;
        let authority = async |public| project.key_authority(&web, LoginKey { user: "deploy", public }).await;
        assert_eq!((authority("ssh-ed25519 AAAA").await?, authority("ssh-ed25519 BBBB").await?), (KeyAuthority::Machine, KeyAuthority::Shared));
        Ok(())
    })
}

#[test]
fn a_project_with_os_login_takes_the_key_into_the_account_and_names_its_user() -> Outcome {
    const GOVERNED: Answers = Answers(|request| {
        const SERVER: &str = "/compute/v1/projects/shop/zones/us-central1-a/instances";
        let governed = || json!({ "items": [{ "key": "enable-oslogin", "value": "TRUE" }] });
        let stated = str::from_utf8(request.body()).ok().and_then(|body| body.parse::<Value>().ok()).unwrap_or_default();
        match (request.method(), request.uri().path()) {
            (&Method::GET, "/compute/v1/projects/shop") => Some(json!({ "commonInstanceMetadata": governed() })),
            (&Method::GET, "/compute/v1/projects/shop/zones/us-central1-a/machineTypes/e2-small") => Some(json!({ "name": "e2-small", "guestCpus": 2, "memoryMb": 2_048 })),
            (&Method::POST, "/v1/users/deploy@shop.iam.gserviceaccount.com:importSshPublicKey") => (stated == json!({ "key": "ssh-ed25519 AAAA web" })).then(|| json!({})),
            (&Method::GET, "/v1/users/deploy@shop.iam.gserviceaccount.com/loginProfile") => Some(json!({
                "name": "7",
                "posixAccounts": [{ "username": "windows", "primary": true, "systemId": "1" }, { "username": "sa_7", "primary": true }, { "username": "former" }],
                "sshPublicKeys": { "1": { "key": "ssh-ed25519 AAAA" } }
            })),
            (&Method::POST, SERVER) => (stated.get("metadata") == Some(&governed())).then(|| json!({ "name": "operation-1" })),
            (&Method::GET, path) if path.strip_prefix(SERVER) == Some("/web") =>
                Some(json!({ "name": "web", "id": "7000", "status": "RUNNING", "machineType": "machineTypes/e2-small", "zone": "zones/us-central1-a", "metadata": governed() })),
            _ => None,
        }
    });
    project(GOVERNED, &google_key("shop")?, async |project| {
        let launch = machines::google::Launch { image: "debian".to_owned(), network: Some("global/networks/default".to_owned()), subnetwork: None, external_ip: true, user: "deploy".to_owned() };
        let size = Size::Named("e2-small".to_owned());
        let order = machines::Request { name: "web", size: &size, boot: BootDisk::default(), network: None, public_key: "ssh-ed25519 AAAA web", port: None, launch: &launch };
        let machines: &dyn Supplier<Machine> = project;
        machines.create(order, Uuid::new_v4()).await?;
        let web = machines.read(Lookup::Id("web")).await?.ok_or("the machine is gone")?;
        let users = (project.user(&web, "ssh-ed25519 AAAA another-comment").await?, project.user(&web, "ssh-ed25519 BBBB web").await?);
        assert_eq!(users, (Some("sa_7".to_owned()), None), "the user of a key the account holds, and of one it does not");
        Ok(())
    })
}
