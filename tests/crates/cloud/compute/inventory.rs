use core::iter;

use itertools::Itertools;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{Declaration, Holder, Identity, ObjectReference, Records, Refusal, Survey, Surveyed, SyncStatus};
use zirbana_accounts_tests::{Internet, Outcome, Shelf, accounts, online, swept};
use zirbana_compute::Compute;
use zirbana_compute::addresses::Address;
use zirbana_compute::attachments::Attachment;
use zirbana_compute::inventory::{AttachmentDeclaration, Declared, Inventory};
use zirbana_compute::machines::{Change, Machine, Size};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default, PartialEq, Eq)]
struct SurveySummary {
    resources: Vec<(String, Holder, Vec<(String, SyncStatus)>)>,
    absent: Vec<String>,
    unread: usize,
}

impl SurveySummary {
    fn new<T>(survey: Survey<T>) -> Self {
        let rows = survey
            .resources
            .into_iter()
            .map(|Surveyed { found, holder, declared, .. }| (found.identity.id, holder, declared.into_iter().map(|(field, status)| (field.into_owned(), status)).collect()));
        Self { resources: rows.sorted_by(|(left, ..), (right, ..)| left.cmp(right)).collect(), absent: survey.absent, unread: survey.failures.len() }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn account(run: impl AsyncFnOnce(&Internet, &Team) -> Outcome) -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        objects.publish("droplets", &json!({ "status": "off", "region": { "slug": "nyc1" } }));
        objects.publish("reserved_ips", &json!({ "project_id": "shop", "region": { "slug": "nyc1" } }));
        for (id, owner) in [(1, Uuid::from_u128(1).to_string()), (2, Uuid::from_u128(2).to_string()), (3, Uuid::from_u128(3).to_string()), (4, "payments".to_owned())] {
            objects.stock("droplets", &format!("droplets/{id}"), &json!({ "id": id, "tags": [format!("owning-request:{owner}")] }));
        }
        objects.stock("droplets", "droplets/5", &json!({ "id": 5 }));
        objects.stock("droplets", "droplets/6", &json!({ "id": 6, "region": { "slug": "nyc3" } }));
        objects.stock("volumes", "volumes/data", &json!({ "id": "data" }));
        objects.stock("snapshots", "snapshots/nightly", &json!({ "id": "nightly" }));
        objects.stock("snapshots", "snapshots/golden", &json!({ "id": "golden", "resource_type": "droplet" }));
        ["192.0.2.1", "192.0.2.2"].into_iter().for_each(|ip| objects.stock("reserved_ips", &format!("reserved_ips/{ip}"), &json!({ "ip": ip })));
        objects.stock("reserved_ipv6", "reserved_ipv6/2001:db8::1", &json!({ "ip": "2001:db8::1", "region_slug": "nyc1", "reserved_at": "2026-06-01T00:00:00Z" }));
    });
    online(shelf, async |internet| run(internet, &accounts::digitalocean(Some("nyc1"))?).await)
}

async fn surveyed(compute: &dyn Compute) -> [SurveySummary; 5] {
    let identity = |id: &str, immutable: &str| Identity { id: id.to_owned(), immutable: immutable.to_owned() };
    let addresses = [("192.0.2.1", "192.0.2.1"), ("2001:db8::1", "2001:db8::1@2025-06-01T00:00:00Z")];
    let addresses = addresses.map(|(id, immutable)| ObjectReference::new::<Address>(identity(id, immutable), None));
    let objects = iter::once(ObjectReference::new::<Machine>(identity("1", "1"), Some(Uuid::from_u128(1)))).chain(addresses).collect();
    let (size, web) = (Size::Named("s-2vcpu-2gb".to_owned()), Attachment { machine: "1".to_owned(), .. });
    let declared = Declared {
        machines: ["4", "5"].map(|id| Declaration { id, changes: vec![Change::Resize(&size)] }).into(),
        disks: vec![AttachmentDeclaration { id: "data", attachment: Some(&web), .. }, AttachmentDeclaration { id: "gone", .. }],
        snapshots: vec![Declaration { id: "nightly", changes: Vec::new() }],
        images: vec![Declaration { id: "golden", changes: Vec::new() }],
        addresses: vec![AttachmentDeclaration { id: "192.0.2.1", attachment: Some(&web), .. }],
    };
    let Inventory { machines, disks, snapshots, images, addresses } = compute.survey(&Records { objects, requests: [Uuid::from_u128(2)].into() }, &declared).await;
    [
        SurveySummary::new(machines),
        disks.map_or_default(SurveySummary::new),
        snapshots.map_or_default(SurveySummary::new),
        images.map_or_default(SurveySummary::new),
        addresses.map_or_default(SurveySummary::new),
    ]
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_inventory_names_who_holds_each_resource_and_what_a_declaration_changes_or_conflicts_with() -> Outcome {
    account(async |_, team| {
        let row = |id: &str, holder, declared: &[(&str, SyncStatus)]| (id.to_owned(), holder, declared.iter().map(|&(field, status)| (field.to_owned(), status)).collect());
        let [owner, size, attached] = ["owner", "size", "attached"].map(|field| (field, SyncStatus::OutOfSync));
        let machines = vec![
            row("1", Holder::Project, &[]),
            row("2", Holder::Project, &[]),
            row("3", Holder::Another(Uuid::from_u128(3)), &[]),
            row("4", Holder::Other("payments".to_owned()), &[("owner", SyncStatus::Refused(Refusal::Foreign)), size]),
            row("5", Holder::Nobody, &[owner, size]),
        ];
        let addresses = vec![row("192.0.2.1", Holder::Project, &[("owner", SyncStatus::Synced), attached]), row("192.0.2.2", Holder::Unrecorded, &[]), row("2001:db8::1", Holder::Unrecorded, &[])];
        let others = [row("data", Holder::Nobody, &[owner, attached]), row("nightly", Holder::Nobody, &[owner]), row("golden", Holder::Nobody, &[owner])];
        let [disks, snapshots, images] = others.map(|row| vec![row]);
        let want = [(machines, vec![]), (disks, vec!["gone".to_owned()]), (snapshots, vec![]), (images, vec![]), (addresses, vec![])];
        assert_eq!(surveyed(team).await, want.map(|(resources, absent)| SurveySummary { resources, absent, unread: 0 }));
        Ok(())
    })
}

#[test]
fn a_kind_that_could_not_be_read_is_unread_and_never_absent_while_the_others_stay_listed() -> Outcome {
    account(async |internet, team| {
        let intact = &surveyed(team).await;
        for &(fault, loss) in internet.losses() {
            swept(fault, async |line| {
                let survey = internet.losing(line, loss, surveyed(team)).await;
                for (cut, whole) in survey.iter().zip(intact) {
                    assert!(cut == whole || cut.unread > 0, "{line} {loss} goes unsaid: {cut:?}");
                    assert!(cut.absent.iter().all(|id| whole.absent.contains(id)), "{line} {loss} counts as absence: {cut:?}");
                }
                let shortened = survey.iter().zip(intact).filter(|(cut, whole)| cut.resources.len() != whole.resources.len()).count();
                assert!(shortened <= 1, "{line} {loss} reaches the other kinds: {survey:?}");
                Ok(())
            })
            .await?;
        }
        Ok(())
    })
}

#[test]
fn a_disk_declared_in_other_letters_at_a_machine_nobody_read_is_found_and_said_to_be_uncompared() -> Outcome {
    account(async |_, team| {
        let gone = Attachment { machine: "9".to_owned(), .. };
        let declared = Declared { disks: vec![AttachmentDeclaration { id: "DATA", attachment: Some(&gone), .. }], ..Declared::default() };
        let compute: &dyn Compute = team;
        let disks = compute.survey(&Records::default(), &declared).await.disks.map(SurveySummary::new);
        let data = ("data".to_owned(), Holder::Nobody, vec![("owner".to_owned(), SyncStatus::OutOfSync)]);
        assert_eq!(disks, Some(SurveySummary { resources: vec![data], absent: Vec::new(), unread: 1 }));
        Ok(())
    })
}
