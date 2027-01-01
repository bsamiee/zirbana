use core::iter;

use itertools::Itertools;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Holder, Identity, ObjectReference, Records, Survey, Surveyed};
use zirbana_accounts_tests::{Outcome, Shelf, accounts, online};
use zirbana_compute::Compute;
use zirbana_compute::addresses::Address;
use zirbana_compute::inventory::{Inventory, Requested};
use zirbana_compute::machines::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default, PartialEq, Eq)]
struct Told {
    holders: Vec<(String, Holder)>,
    absent: Vec<String>,
    is_read: bool,
}

impl<T> From<Survey<T>> for Told {
    fn from(survey: Survey<T>) -> Self {
        let holders = survey.resources.into_iter().map(|Surveyed { found, holder, .. }| (found.identity.id, holder));
        Self { holders: holders.sorted_by(|(left, _), (right, _)| left.cmp(right)).collect(), absent: survey.absent, is_read: survey.failures.is_empty() }
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_inventory_names_who_holds_each_resource_and_takes_none_for_absent_that_it_could_not_read() -> Outcome {
    let [first, second, third] = [1, 2, 3].map(Uuid::from_u128);
    let shelf = Shelf::digitalocean(move |objects| {
        objects.publish("droplets", &json!({ "status": "off", "region": { "slug": "nyc1" } }));
        objects.publish("reserved_ips", &json!({ "project_id": "shop", "region": { "slug": "nyc1" } }));
        for (id, owner) in [(1, first.to_string()), (2, second.to_string()), (3, third.to_string()), (4, "payments".to_owned())] {
            objects.stock(&format!("droplets/{id}"), &json!({ "tags": [format!("owning-request:{owner}")] }));
        }
        ["droplets/5", "volumes/data", "snapshots/nightly", "reserved_ips/192.0.2.1", "reserved_ips/192.0.2.2"].into_iter().for_each(|place| objects.stock(place, &json!({})));
        objects.stock("droplets/6", &json!({ "region": { "slug": "nyc3" } }));
        objects.stock("snapshots/golden", &json!({ "resource_type": "droplet" }));
        objects.stock("reserved_ipv6/2001:db8::1", &json!({ "region_slug": "nyc1", "reserved_at": "2026-06-01T00:00:00Z" }));
    });
    let identity = |id: &str, immutable: &str| Identity { id: id.to_owned(), immutable: immutable.to_owned() };
    let addresses = [("192.0.2.1", "192.0.2.1"), ("2001:db8::1", "2001:db8::1@2025-06-01T00:00:00Z")];
    let addresses = addresses.map(|(id, immutable)| ObjectReference::new::<Address>(identity(id, immutable), None));
    let objects = iter::once(ObjectReference::new::<Machine>(identity("1", "1"), Some(first))).chain(addresses).collect();
    let records = Records { objects, requests: [second].into() };
    let requested = Requested { machines: vec!["4", "5"], disks: vec!["DATA", "gone"], snapshots: vec!["nightly"], images: vec!["golden"], addresses: vec!["192.0.2.1"] };
    online(shelf, async |internet| {
        let team: &dyn Compute = &accounts::digitalocean(Some("nyc1"))?;
        let survey = async || {
            let Inventory { machines, disks, snapshots, images, addresses } = team.survey(&records, &requested).await;
            [Told::from(machines), disks.map_or_default(Told::from), snapshots.map_or_default(Told::from), images.map_or_default(Told::from), addresses.map_or_default(Told::from)]
        };
        let machines = [("1", Holder::Project), ("2", Holder::Project), ("3", Holder::Another(third)), ("4", Holder::Other("payments".to_owned())), ("5", Holder::Nobody)];
        let addresses = [("192.0.2.1", Holder::Project), ("192.0.2.2", Holder::Unrecorded), ("2001:db8::1", Holder::Unrecorded)];
        let [disks, snapshots, images] = ["data", "nightly", "golden"].map(|id| vec![(id, Holder::Nobody)]);
        let whole = [(machines.to_vec(), None), (disks, Some("gone")), (snapshots, None), (images, None), (addresses.to_vec(), None)].map(|(holders, absent)| Told {
            holders: holders.into_iter().map(|(id, holder)| (id.to_owned(), holder)).collect(),
            absent: absent.into_iter().map(str::to_owned).collect(),
            is_read: true,
        });
        assert_eq!(survey().await, whole);
        let reading = internet.sweep(async |line| {
            let told = line.during(survey()).await;
            for (cut, whole) in told.iter().zip(&whole) {
                assert!(cut == whole || !cut.is_read, "{line} goes unsaid: {cut:?}");
                assert!(cut.absent.iter().all(|id| whole.absent.contains(id)), "{line} counts as absence: {cut:?}");
            }
            let shortened = told.iter().zip(&whole).filter(|(cut, whole)| cut.holders.len() != whole.holders.len()).count();
            assert!(shortened <= 1, "{line} reaches the other kinds: {told:?}");
            Ok(())
        });
        reading.await
    })
}
