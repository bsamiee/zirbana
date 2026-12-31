use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;

use futures::{StreamExt, future::OptionFuture};
use reqwest::{Method, StatusCode};
use rstest::rstest;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::google::Project;
use zirbana_accounts::{Kind, Lookup, Observation, Provider, ProviderError, Refusal, Resource, Supplier};
use zirbana_accounts_tests::{Cloud, Outcome, Shelf, bought, census, online, reply};
use zirbana_compute::addresses::{self, Address, AddressFamily};
use zirbana_compute::attachments::{self, Placement};
use zirbana_compute::disks::{self, Disk, Snapshot};
use zirbana_compute::machines::{self, AddressScope, Machine, NetworkAttachment};

use crate::accounts::{OWNER, OwnedRequest, ZONE, found, google, owned};

// --- [FIXTURES] ------------------------------------------------------------------------

const TEN_GIBIBYTES: NonZero<u64> = NonZero::new(10 << 30).unwrap();

fn placed(kind: &str, name: &str) -> String { format!("projects/shop/zones/us-central1-a/{kind}/{name}") }

fn several() -> Shelf {
    Shelf::google(|objects| {
        for (scope, kind, name) in [("zones/us-central1-a", "disks", "logs"), ("regions/us-central1", "disks", "copied"), ("regions/us-central1", "addresses", "web"), ("global", "addresses", "entry")]
        {
            objects.stock(kind, &format!("compute/v1/projects/shop/{scope}/{kind}/{name}"), &json!({ "name": name, "id": "7000", "sizeGb": "10" }));
        }
    })
}

fn addressed() -> Shelf {
    Shelf::google(|objects| {
        let ephemeral = json!({ "name": "External IPv6", "type": "DIRECT_IPV6", "externalIpv6": "2600:1900:4000:7:0:9:0:0", "externalIpv6PrefixLength": 96 });
        let subnet = "https://www.googleapis.com/compute/v1/projects/shop/regions/us-central1/subnetworks/web";
        let interface = json!({ "name": "nic0", "fingerprint": "AAAA", "stackType": "IPV4_IPV6", "ipv6AccessConfigs": [ephemeral], "subnetwork": subnet });
        objects.stock("instances", &format!("{ZONE}/instances/web"), &json!({ "name": "web", "id": "7000", "networkInterfaces": [interface] }));
    })
}

async fn reserved(project: &Project) -> Outcome<(Observation<Machine>, Observation<Address>)> {
    let machine = found::<Machine>(project, "web").await?;
    let range = bought::<Address>(project, addresses::Request { family: AddressFamily::Ipv6(None), machine: Some(&machine) }, OWNER).await?;
    Ok((machine, range))
}

async fn taken_over_and_removed<T: Resource>(supplier: &dyn Supplier<T>, id: &str, change: Option<T::Change<'_>>) -> Outcome<T> {
    let ids = async || Ok::<_, ProviderError>(census(supplier).await?.into_iter().map(|resource| resource.identity.id).collect::<BTreeSet<_>>());
    let (listed, reference) = (ids().await?, owned(&found(supplier, id).await?));
    supplier.adopt(&reference, None).await?;
    OptionFuture::from(change.as_ref().map(|change| supplier.settle(&reference, change, Uuid::new_v4(), Duration::from_mins(10)))).await.transpose()?;
    let changed = supplier.require(&reference).await?.observed;
    supplier.remove(&reference, Uuid::new_v4()).await?;
    assert_eq!(&ids().await? | &BTreeSet::from([id.to_owned()]), listed, "{id} is listed by its ID");
    assert_eq!(supplier.read(Lookup::Id(id)).await?.map(|left| left.identity), None, "{id} is removed");
    Ok(changed)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_disk_is_marked_although_somebody_else_wrote_its_labels_first() -> Outcome {
    let raced = several().answering(1, |request| request.uri().path().ends_with("/setLabels").then(|| reply(StatusCode::PRECONDITION_FAILED, "{}")));
    online(raced, async |_| taken_over_and_removed::<Disk>(&google()?, "logs", None).await.map(drop))
}

#[test]
fn a_zone_that_google_did_not_reach_is_named_by_the_listing() -> Outcome {
    let silent = Shelf::google(|_| ()).answering(usize::MAX, |request| {
        let is_listing = request.uri().path().ends_with("/aggregated/disks");
        is_listing.then(|| reply(StatusCode::OK, json!({ "items": {}, "unreachables": ["zones/us-central1-b"] }).to_string()))
    });
    online(silent, async |_| {
        let project = google()?;
        let listed = Supplier::<Disk>::list(&project).collect::<Vec<_>>().await;
        assert!(matches!(listed.as_slice(), [Err(ProviderError::Unread { location, .. })] if location == "zones/us-central1-b"), "{listed:?}");
        Ok(())
    })
}

#[test]
fn a_machine_keeps_a_reserved_ipv6_range_however_google_spells_it() -> Outcome {
    let occupied = addressed().answering(usize::MAX, |request| {
        let held = json!({ "name": "held", "id": "7001", "address": "2600:1900:4000:7:0:9::", "region": "regions/us-central1" });
        let is_listing = request.uri().path().ends_with("/aggregated/addresses");
        is_listing.then(|| reply(StatusCode::OK, json!({ "items": { "regions/us-central1": { "addresses": [held] } } }).to_string()))
    });
    online(occupied, async |_| {
        let project = &google()?;
        let (machine, range) = reserved(project).await?;
        let change = attachments::Change::Attach { to: Placement { machine: &machine, interface: None }, .. };
        let refused = (project as &dyn Supplier<Address>).change(&owned(&range), &change, Uuid::new_v4()).await;
        assert!(refused.as_ref().is_err_and(|error| matches!(error.refusal(), Some(Refusal::State(_)))), "its interface holds another reserved range: {refused:?}");
        Ok(())
    })
}

#[rstest]
#[case::in_a_zone("logs")]
#[case::in_a_region("projects/shop/regions/us-central1/disks/copied")]
fn a_disk_is_taken_over_grown_and_removed_by_the_id_it_is_listed_by(#[case] id: &str) -> Outcome {
    online(several(), async |_| {
        let grown = taken_over_and_removed::<Disk>(&google()?, id, NonZero::new(20 << 30).map(disks::Change::Grow)).await?;
        assert_eq!(grown.bytes, Some(20 << 30), "{id}");
        Ok(())
    })
}

#[rstest]
#[case::in_a_region("web")]
#[case::in_every_region("projects/shop/global/addresses/entry")]
fn an_address_is_taken_over_and_removed_by_the_id_it_is_listed_by(#[case] id: &str) -> Outcome { online(several(), async |_| taken_over_and_removed::<Address>(&google()?, id, None).await.map(drop)) }

#[test]
fn an_address_and_a_regional_disk_are_found_at_the_server_of_another_zone_and_not_at_its_namesake() -> Outcome {
    const ZONES: [&str; 2] = ["us-central1-a", "us-central1-b"];
    let shelf = Shelf::google(|objects| {
        for zone in ZONES {
            let (card, data) = (json!({ "name": "nic1", "accessConfigs": [{ "natIP": "203.0.113.7" }] }), json!({ "deviceName": "data", "source": "projects/shop/regions/us-central1/disks/data" }));
            objects.stock("instances", &format!("compute/v1/projects/shop/zones/{zone}/instances/web"), &json!({ "name": "web", "id": "7000", "networkInterfaces": [card], "disks": [data] }));
        }
        for (kind, name) in [("addresses", "entry"), ("disks", "data")] {
            let resource = json!({ "name": name, "id": "7000", "address": "203.0.113.7", "users": [format!("projects/shop/zones/{}/instances/web", ZONES[1])] });
            objects.stock(kind, &format!("compute/v1/projects/shop/regions/us-central1/{kind}/{name}"), &resource);
        }
    });
    online(shelf, async |_| {
        let project = &google()?;
        let entry = found::<Address>(project, "entry").await?.observed.attached;
        let data = found::<Disk>(project, "projects/shop/regions/us-central1/disks/data").await?.observed.attached;
        let places = [entry, data].map(|attached| attached.into_iter().map(|held| (held.machine, held.location.and_then(|location| location.zone), held.interface)).collect::<Vec<_>>());
        let at = |interface: &str| vec![("web".to_owned(), Some("us-central1-b".to_owned()), Some(interface.to_owned()))];
        assert_eq!(places, [at("nic1"), at("data")]);
        Ok(())
    })
}

#[test]
fn a_machine_taken_back_by_its_lost_mark_brings_its_boot_disk_along() -> Outcome {
    const LOST: Uuid = Uuid::from_u128(3);
    let shelf = Shelf::google(|objects| {
        let boot = json!({ "boot": true, "autoDelete": true, "deviceName": "boot", "source": placed("disks", "root") });
        objects.stock("instances", &format!("{ZONE}/instances/web"), &json!({ "name": "web", "id": "7000", "labels": { "owning-request": LOST }, "disks": [boot] }));
        let root = json!({ "name": "root", "id": "7000", "labels": { "owning-request": LOST }, "sizeGb": "10", "users": [placed("instances", "web")] });
        objects.stock("disks", &format!("{ZONE}/disks/root"), &root);
    });
    online(shelf, async |_| {
        let project = &google()?;
        let machines: &dyn Supplier<Machine> = project;
        let web = owned(&found(machines, "web").await?);
        machines.adopt(&web, Some(LOST)).await?;
        let root = found::<Disk>(project, "root").await?.owning_request();
        machines.remove(&web, Uuid::new_v4()).await?;
        let left = (census::<Machine>(project).await?, census::<Disk>(project).await?);
        assert_eq!((root, left), (Some(OWNER), (Vec::new(), Vec::new())), "the disk takes the new owner and leaves with the machine");
        Ok(())
    })
}

#[test]
fn a_removed_machine_leaves_every_disk_it_was_told_to_keep() -> Outcome {
    let shelf = Shelf::google(|objects| {
        let disks = ["boot", "data", "logs"].map(|name| {
            objects.stock("disks", &format!("{ZONE}/disks/{name}"), &json!({ "name": name, "id": "7000", "sizeGb": "10" }));
            json!({ "boot": name == "boot", "autoDelete": true, "deviceName": name, "source": format!("https://www.googleapis.com/{ZONE}/disks/{name}") })
        });
        objects.stock("instances", &format!("{ZONE}/instances/web"), &json!({ "name": "web", "id": "7000", "disks": disks }));
    });
    online(shelf, async |_| {
        let (project, keep) = (&google()?, machines::DiskRetention::Retain);
        taken_over_and_removed::<Machine>(project, "web", Some(machines::Change::Retain(machines::DiskDisposition { boot: keep, data: keep }))).await?;
        let left = census::<Disk>(project).await?.into_iter().map(|disk| disk.identity.id).collect::<BTreeSet<_>>();
        assert_eq!(left, BTreeSet::from(["boot", "data", "logs"].map(str::to_owned)), "the disks after the machine was removed");
        Ok(())
    })
}

#[rstest]
#[case::with_a_disk_of_another_owner("foreign")]
#[case::with_a_disk_another_machine_has_too("shared")]
fn a_machine_stays_while_its_removal_would_delete_what_others_use(#[case] id: &str) -> Outcome {
    let shelf = Shelf::google(|objects| {
        for (name, owner, users) in [("foreign", Uuid::from_u128(8), vec!["foreign"]), ("shared", OWNER, vec!["shared", "other"])] {
            let data = json!({ "autoDelete": true, "deviceName": "data", "source": placed("disks", name) });
            objects.stock("instances", &format!("{ZONE}/instances/{name}"), &json!({ "name": name, "id": "7000", "labels": { "owning-request": OWNER }, "disks": [data] }));
            let users = users.into_iter().map(|user| placed("instances", user)).collect::<Vec<_>>();
            objects.stock("disks", &format!("{ZONE}/disks/{name}"), &json!({ "name": name, "id": "7000", "labels": { "owning-request": owner }, "users": users }));
        }
    });
    online(shelf, async |_| {
        let machines: &dyn Supplier<Machine> = &google()?;
        let machine = owned(&found(machines, id).await?);
        let removed = machines.remove(&machine, Uuid::new_v4()).await;
        assert_eq!(removed.as_ref().err().and_then(ProviderError::refusal), Some(Refusal::Foreign), "{removed:?}");
        assert_eq!(machines.require(&machine).await?.identity, machine.identity);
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
            objects.stock(
                "snapshots",
                &format!("compute/v1/projects/shop/global/snapshots/{name}"),
                &json!({ "name": name, "id": "7000", "labels": { "owning-request": OWNER }, "status": status, "diskSizeGb": size }),
            );
        }
    });
    online(shelf, async |_| {
        let project = &google()?;
        let (disks, snapshot): (&dyn Supplier<Disk>, _) = (project, owned(&found::<Snapshot>(project, id).await?));
        let ordered = disks.create(disks::Request { bytes: TEN_GIBIBYTES, kind: None, snapshot: Some(&snapshot) }, Uuid::new_v4()).await;
        assert!(ordered.as_ref().err().and_then(ProviderError::refusal).is_some_and(is_expected), "{ordered:?}");
        assert_eq!(census(disks).await?, Vec::new(), "nothing was ordered");
        Ok(())
    })
}

#[rstest]
#[case::without_ipv6(None, None, &[])]
#[case::with_an_internal_range(Some(AddressScope::Private), Some("IPV4_IPV6"), &[])]
#[case::with_an_external_range(Some(AddressScope::Public), Some("IPV4_IPV6"), &["DIRECT_IPV6"])]
fn a_new_server_takes_an_ipv6_address_from_the_range_of_its_subnet(#[case] ipv6: Option<AddressScope>, #[case] stack: Option<&str>, #[case] public: &[&str]) -> Outcome {
    let shelf = Shelf::google(|objects| objects.stock("projects", "compute/v1/projects/shop", &json!({ "name": "shop" })));
    online(shelf, async |_| {
        let (network, subnet) = ("global/networks/shop".to_owned(), "regions/us-central1/subnetworks/web".to_owned());
        let network = NetworkAttachment { provider: Provider::Google, network, subnet, ip_forwarding: false, ipv6 };
        let launch = machines::google::Launch { image: "debian".to_owned(), network: None, subnetwork: None, external_ip: false };
        let (project, order) = (&google()?, OwnedRequest { network: Some(network), ..OwnedRequest::new("e2-small", launch) });
        let web = bought::<Machine>(project, order.request(), OWNER).await?;
        let instance = <Machine as Kind<Project>>::fetch(project, &web.identity.id).await?.ok_or("the server is gone")?;
        let interface = instance.network_interfaces.first().ok_or("the server has no network interface")?;
        let configurations = interface.ipv_6_access_configs.iter().filter_map(|config| config.r#type.as_ref()?.name()).collect::<Vec<_>>();
        assert_eq!((interface.stack_type.as_ref().and_then(|stack| stack.name()), configurations.as_slice()), (stack, public));
        Ok(())
    })
}

#[test]
fn a_machine_takes_a_reserved_ipv6_range_for_its_ephemeral_one_and_gives_it_back() -> Outcome {
    online(addressed(), async |_| {
        let project = &google()?;
        let (machine, range) = reserved(project).await?;
        let (addresses, place): (&dyn Supplier<Address>, _) = (project, Placement { machine: &machine, interface: None });
        for (change, want) in [(attachments::Change::Attach { to: place, .. }, vec![Some("nic0".to_owned())]), (attachments::Change::Detach(place), Vec::new())] {
            addresses.change(&owned(&range), &change, Uuid::new_v4()).await?;
            let held = addresses.require(&owned(&range)).await?.observed.attached.into_iter().map(|held| held.interface).collect::<Vec<_>>();
            assert_eq!(held, want, "{change:?}");
        }
        Ok(())
    })
}

#[test]
fn an_assignment_refused_after_the_former_address_went_leaves_an_unknown_outcome() -> Outcome {
    let refused = addressed().answering(usize::MAX, |request| {
        let is_assigned = request.method() == Method::PATCH && str::from_utf8(request.body()).is_ok_and(|body| body.contains("IPV4_IPV6"));
        is_assigned.then(|| reply(StatusCode::FORBIDDEN, "{}"))
    });
    online(refused, async |_| {
        let project = &google()?;
        let (machine, range) = reserved(project).await?;
        let change = attachments::Change::Attach { to: Placement { machine: &machine, interface: None }, .. };
        let refused = (project as &dyn Supplier<Address>).change(&owned(&range), &change, Uuid::new_v4()).await;
        assert!(refused.as_ref().is_err_and(|error| !error.is_rejected()), "the machine has lost its former address: {refused:?}");
        Ok(())
    })
}
