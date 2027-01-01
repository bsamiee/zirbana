use core::iter;

use itertools::Itertools;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Holder, Identity, ObjectReference, Records, Resource, Supplier, Survey, Surveyed};
use zirbana_accounts_tests::{Outcome, Shelf, accounts, online};
use zirbana_compute::addresses::Address;
use zirbana_compute::machines::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

type Told = (Vec<(String, Holder)>, Vec<String>, bool);

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn told<T: Resource>(supplier: &dyn Supplier<T>, records: &Records, ids: &[&str]) -> Told {
    let Survey { resources, absent, failures } = supplier.survey(records, ids).await;
    let holders = resources.into_iter().map(|Surveyed { found, holder, .. }| (found.identity.id, holder));
    (holders.sorted_by(|(left, _), (right, _)| left.cmp(right)).collect(), absent, failures.is_empty())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_survey_names_who_holds_each_resource_and_takes_none_for_absent_that_it_could_not_read() -> Outcome {
    let [first, second, third] = [1, 2, 3].map(Uuid::from_u128);
    let shelf = Shelf::digitalocean(move |objects| {
        objects.publish("droplets", &json!({ "region": { "slug": "nyc1" } }));
        objects.publish("reserved_ips", &json!({ "region": { "slug": "nyc1" } }));
        for (id, owner) in [(1, first.to_string()), (2, second.to_string()), (3, third.to_string()), (4, "payments".to_owned())] {
            objects.stock(&format!("droplets/{id}"), &json!({ "tags": [format!("owning-request:{owner}")] }));
        }
        ["droplets/5", "reserved_ips/192.0.2.1", "reserved_ips/192.0.2.2"].into_iter().for_each(|place| objects.stock(place, &json!({})));
        objects.stock("droplets/6", &json!({ "region": { "slug": "nyc3" } }));
        objects.stock("reserved_ipv6/2001:db8::1", &json!({ "region_slug": "nyc1", "reserved_at": "2026-06-01T00:00:00Z" }));
    });
    let identity = |id: &str, immutable: &str| Identity { id: id.to_owned(), immutable: immutable.to_owned() };
    let addresses = [("192.0.2.1", "192.0.2.1"), ("2001:db8::1", "2001:db8::1@2025-06-01T00:00:00Z")];
    let addresses = addresses.map(|(id, immutable)| ObjectReference::new::<Address>(identity(id, immutable), None));
    let objects = iter::once(ObjectReference::new::<Machine>(identity("1", "1"), Some(first))).chain(addresses).collect();
    let records = Records { objects, requests: [second].into() };
    online(shelf, async |internet| {
        let team = &accounts::digitalocean(Some("nyc1"))?;
        let survey = async || [told::<Machine>(team, &records, &["4", "5", "70"]).await, told::<Address>(team, &records, &["192.0.2.1", "2001:DB8::1"]).await];
        let machines = [("1", Holder::Project), ("2", Holder::Project), ("3", Holder::Another(third)), ("4", Holder::Other("payments".to_owned())), ("5", Holder::Nobody)];
        let addresses = [("192.0.2.1", Holder::Project), ("192.0.2.2", Holder::Unrecorded), ("2001:db8::1", Holder::Unrecorded)];
        let held = |holders: &[(&str, Holder)]| holders.iter().map(|(id, holder)| ((*id).to_owned(), holder.clone())).collect();
        let whole: [Told; 2] = [(held(&machines), vec!["70".to_owned()], true), (held(&addresses), Vec::new(), true)];
        assert_eq!(survey().await, whole);
        let reading = internet.sweep(async |line| {
            for (cut, whole) in iter::zip(line.during(survey()).await, &whole) {
                let (_, absent, is_read) = &cut;
                assert!(cut == *whole || !is_read, "{line} goes unsaid: {cut:?}");
                assert!(absent.iter().all(|id| whole.1.contains(id)), "{line} counts as absence: {cut:?}");
            }
            Ok(())
        });
        reading.await
    })
}
