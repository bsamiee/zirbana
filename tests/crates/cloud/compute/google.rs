use core::{num::NonZero, time::Duration};

use futures::StreamExt;
use reqwest::{Method, StatusCode};
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::google::Project;
use zirbana_accounts::{Kind, ProviderError, Refusal, Resource, Status, Supplier};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, bought, census, online, reply};
use zirbana_compute::addresses::{self, Address, AddressFamily};
use zirbana_compute::attachments::{self, Placement};
use zirbana_compute::disks::{self, Disk};
use zirbana_compute::machines::{self, AddressScope, DiskDisposition, DiskRetention, Machine};

use crate::accounts::{OWNER, ZONE, found, google, order, owned, request};

// --- [VALUES] --------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_mins(10);
const LOST: Uuid = Uuid::from_u128(3);
const FOREIGN: Uuid = Uuid::from_u128(8);

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn taken_over_and_removed<T: Resource>(supplier: &dyn Supplier<T>, id: &str, change: Option<T::Change<'_>>) -> Outcome<T> {
    let listed = async || Outcome::Ok(census(supplier).await?.into_iter().map(|resource| resource.identity.id).collect::<Vec<_>>());
    let before = listed().await?;
    let (reference, adopted) = supplier.adopt(&found(supplier, id).await?, OWNER, None, WITHIN).await?;
    let changed = match &change {
        Some(change) => supplier.change(&reference, change, Uuid::new_v4(), WITHIN).await?,
        None => adopted,
    };
    supplier.remove(&reference, Uuid::new_v4(), WITHIN).await?;
    assert_eq!((before, listed().await?), (vec![id.to_owned()], Vec::new()), "listed by its ID and then removed");
    Ok(changed.observed)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_regional_disk_and_a_global_address_are_taken_over_after_a_lost_race_and_removed_by_the_ids_they_are_listed_by() -> Outcome {
    const DISK: &str = "projects/shop/regions/us-central1/disks/data";
    const ADDRESS: &str = "projects/shop/global/addresses/entry";
    let shelf = Shelf::google(|objects| {
        objects.stock(&format!("compute/v1/{DISK}"), &json!({ "id": "7000", "sizeGb": "10" }));
        objects.stock(&format!("compute/v1/{ADDRESS}"), &json!({ "id": "7000" }));
    });
    let raced = shelf.answering(1, |request| request.uri().path().ends_with("/setLabels").then(|| reply(StatusCode::PRECONDITION_FAILED, "{}")));
    online(raced, async |_| {
        let project = &google()?;
        let grown = taken_over_and_removed::<Disk>(project, DISK, NonZero::new(20 << 30).map(disks::Change::Grow)).await?;
        assert_eq!(grown.bytes, Some(20 << 30));
        taken_over_and_removed::<Address>(project, ADDRESS, None).await.map(drop)
    })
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
fn an_address_and_a_regional_disk_are_found_at_the_server_of_another_zone_and_not_at_its_namesake() -> Outcome {
    const ZONES: [&str; 2] = ["us-central1-a", "us-central1-b"];
    let shelf = Shelf::google(|objects| {
        for zone in ZONES {
            let (card, data) = (json!({ "name": "nic1", "accessConfigs": [{ "natIP": "203.0.113.7" }] }), json!({ "deviceName": "data", "source": "projects/shop/regions/us-central1/disks/data" }));
            objects.stock(&format!("compute/v1/projects/shop/zones/{zone}/instances/web"), &json!({ "id": "7000", "networkInterfaces": [card], "disks": [data] }));
        }
        for (kind, name) in [("addresses", "entry"), ("disks", "data")] {
            let resource = json!({ "id": "7000", "address": "203.0.113.7", "users": [format!("projects/shop/zones/{}/instances/web", ZONES[1])] });
            objects.stock(&format!("compute/v1/projects/shop/regions/us-central1/{kind}/{name}"), &resource);
        }
    });
    online(shelf, async |_| {
        let project = &google()?;
        let entry = found::<Address>(project, "entry").await?.observed.attached;
        let data = found::<Disk>(project, "projects/shop/regions/us-central1/disks/data").await?.observed.attached;
        let places = [entry, data].map(|attached| attached.into_iter().map(|held| (held.machine, held.location.zone, held.interface)).collect::<Vec<_>>());
        let at = |interface: &str| vec![("web".to_owned(), Some("us-central1-b".to_owned()), Some(interface.to_owned()))];
        assert_eq!(places, [at("nic1"), at("data")]);
        Ok(())
    })
}

#[rstest]
#[case::with_the_boot_disk_of_its_lost_record(&[("boot", Some(LOST))], false, DiskRetention::Delete, true, &[])]
#[case::without_the_disks_it_was_told_to_keep(&[("boot", Some(LOST)), ("data", Some(LOST)), ("logs", Some(LOST))], false, DiskRetention::Retain, true, &["boot", "data", "logs"])]
#[case::never_with_a_disk_of_another_owner(&[("boot", Some(LOST)), ("data", Some(FOREIGN))], false, DiskRetention::Delete, false, &["boot", "data"])]
#[case::never_with_a_disk_another_machine_has_too(&[("boot", None)], true, DiskRetention::Delete, false, &["boot"])]
fn a_machine_that_was_taken_back_goes(
    #[case] disks: &'static [(&'static str, Option<Uuid>)],
    #[case] is_shared: bool,
    #[case] kept: DiskRetention,
    #[case] is_removed: bool,
    #[case] left: &[&str],
) -> Outcome {
    let shelf = Shelf::google(move |objects| {
        let slots = disks.iter().map(|(name, owner)| {
            objects.stock(&format!("{ZONE}/disks/{name}"), &json!({ "id": "7000", "sizeGb": "10", "labels": owner.map(|owner| json!({ "owning-request": owner })) }));
            json!({ "boot": *name == "boot", "autoDelete": true, "deviceName": name, "source": format!("projects/shop/zones/us-central1-a/disks/{name}") })
        });
        let slots = slots.collect::<Value>();
        objects.stock(&format!("{ZONE}/instances/web"), &json!({ "id": "7000", "labels": { "owning-request": LOST }, "disks": slots }));
        objects.stock(&format!("{ZONE}/instances/other"), &json!({ "id": "7001", "disks": is_shared.then_some(slots) }));
    });
    online(shelf, async |_| {
        let project = &google()?;
        let machines: &dyn Supplier<Machine> = project;
        let (web, _) = machines.adopt(&found(machines, "web").await?, OWNER, Some(LOST), WITHIN).await?;
        machines.change(&web, &machines::Change::Retain(DiskDisposition { boot: kept, data: kept }), Uuid::new_v4(), WITHIN).await?;
        let refusal = machines.remove(&web, Uuid::new_v4(), WITHIN).await.err().and_then(|error| error.refusal());
        let remaining = census::<Disk>(project).await?.into_iter().map(|disk| disk.identity.id).collect::<Vec<_>>();
        assert_eq!((refusal, machines.recorded(&web).await?.is_none()), ((!is_removed).then_some(Refusal::Foreign), is_removed));
        assert_eq!(remaining, left, "the disks that are left");
        Ok(())
    })
}

#[rstest]
#[case::with_an_internal_range(Some(AddressScope::Private), Some("IPV4_IPV6"), &[])]
#[case::with_an_external_range(Some(AddressScope::Public), Some("IPV4_IPV6"), &["DIRECT_IPV6"])]
fn a_new_server_takes_an_ipv6_address_from_the_range_of_its_subnet(#[case] ipv6: Option<AddressScope>, #[case] stack: Option<&str>, #[case] public: &[&str]) -> Outcome {
    let shelf = Shelf::google(|objects| objects.stock("compute/v1/projects/shop", &json!({ "name": "shop" })));
    online(shelf, async |_| {
        let subnetwork = Some("regions/us-central1/subnetworks/web".to_owned());
        let (project, order) = (&google()?, order("e2-small", machines::google::Launch { image: "debian".to_owned(), subnetwork, ipv6, .. }));
        let web = bought::<Machine>(project, request(&order), OWNER).await?;
        let instance = <Machine as Kind<Project>>::fetch(project, &web.identity.id).await?.ok_or("the server is gone")?;
        let interface = instance.network_interfaces.first().ok_or("the server has no network interface")?;
        let configurations = interface.ipv_6_access_configs.iter().filter_map(|config| config.r#type.as_ref()?.name()).collect::<Vec<_>>();
        assert_eq!((interface.stack_type.as_ref().and_then(|stack| stack.name()), configurations.as_slice()), (stack, public));
        Ok(())
    })
}

#[rstest]
#[case::and_gives_it_back(|_: &Request<Bytes>| None, None, &["nic0"])]
#[case::unless_it_holds_another_one_in_any_spelling(
    |request: &Request<Bytes>| {
        let held = json!({ "name": "held", "id": "7001", "address": "2600:1900:4000:7:0:9::", "region": "regions/us-central1" });
        let is_listing = request.uri().path().ends_with("/aggregated/addresses");
        is_listing.then(|| reply(StatusCode::OK, json!({ "items": { "regions/us-central1": { "addresses": [held] } } }).to_string()))
    },
    Some((Status::Conflict, true)),
    &[]
)]
#[case::or_leaves_an_unknown_outcome_once_the_former_one_went(
    |request: &Request<Bytes>| {
        let is_assigned = request.method() == Method::PATCH && str::from_utf8(request.body()).is_ok_and(|body| body.contains("IPV4_IPV6"));
        is_assigned.then(|| reply(StatusCode::FORBIDDEN, "{}"))
    },
    Some((Status::Forbidden, false)),
    &[]
)]
fn a_machine_takes_a_reserved_ipv6_range_for_its_ephemeral_one(#[case] answer: fn(&Request<Bytes>) -> Option<Reply>, #[case] refused: Option<(Status, bool)>, #[case] interfaces: &[&str]) -> Outcome {
    let shelf = Shelf::google(|objects| {
        let ephemeral = json!({ "name": "External IPv6", "type": "DIRECT_IPV6", "externalIpv6": "2600:1900:4000:7:0:9:0:0", "externalIpv6PrefixLength": 96 });
        let subnet = "https://www.googleapis.com/compute/v1/projects/shop/regions/us-central1/subnetworks/web";
        let interface = json!({ "name": "nic0", "fingerprint": "AAAA", "stackType": "IPV4_IPV6", "ipv6AccessConfigs": [ephemeral], "subnetwork": subnet });
        objects.stock(&format!("{ZONE}/instances/web"), &json!({ "id": "7000", "networkInterfaces": [interface] }));
    });
    online(shelf.answering(usize::MAX, answer), async |_| {
        let project = &google()?;
        let (addresses, machine): (&dyn Supplier<Address>, _) = (project, found::<Machine>(project, "web").await?);
        let range = owned(&bought(addresses, addresses::Request { family: AddressFamily::Ipv6(None), machine: Some(&machine) }, OWNER).await?);
        let place = Placement { machine: &machine, interface: None };
        let held = async || Outcome::Ok(addresses.require(&range).await?.observed.attached.into_iter().filter_map(|held| held.interface).collect::<Vec<_>>());
        let sent = addresses.change(&range, &attachments::Change::Attach { to: place, .. }, Uuid::new_v4(), WITHIN).await;
        assert_eq!(sent.as_ref().err().map(|error| (error.status(), error.is_rejected())), refused, "{sent:?}");
        assert_eq!(held().await?, interfaces);
        addresses.change(&range, &attachments::Change::Detach { from: &place.into(), .. }, Uuid::new_v4(), WITHIN).await?;
        assert_eq!(held().await?, Vec::<String>::new(), "a range that is given back is at no machine");
        Ok(())
    })
}
