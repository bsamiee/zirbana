use rstest::rstest;
use zirbana::provider::google;
use zirbana::reference::Address;
use zirbana_accounts::Owner;
use zirbana_accounts_tests::{Objects, Outcome, Shelf};
use zirbana_declarations::{backend, environment, json};
use zirbana_deployment::retirement::report::{Settlement, Target};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::work::filesystems::{FilesystemDetails, HostedFilesystem};
use zirbana_provisioning::record::Request;
use zirbana_volumes::filesystems::SharedFilesystem;

use crate::environments::{Checkout, OWNER, bought, naming, object};
use crate::supplied;

// --- [VALUES] --------------------------------------------------------------------------

const MEDIA: &str = "projects/shop/locations/europe-west3/instances/media";

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn filestore(state: &mut Snapshot) -> Outcome {
    let (network, size) = (Some("projects/shop/global/networks/default".parse()?), Some("1TiB".parse()?));
    let source = google::Filestore { project: "shop".parse()?, location: google::Location::Region("europe-west3".parse()?), network, size, .. };
    let order = HostedFilesystem { source: source.into(), .. };
    state.place(&"shared-filesystem:media".parse()?, Request::completed(order, bought(object::<SharedFilesystem>(None, MEDIA), FilesystemDetails { .. })));
    Ok(())
}

fn kept(objects: &mut Objects) {
    let instance = json!({
        "name": MEDIA, "state": "READY", "tier": "REGIONAL", "protocol": "NFS_V4_1", "labels": { (Owner::KEY): OWNER },
        "fileShares": [{ "name": "share", "capacityGb": "1024" }], "networks": [{ "network": "default", "ipAddresses": ["10.0.0.2"] }]
    });
    let nightly = format!("{MEDIA}/snapshots/nightly");
    objects.stock(&format!("v1/{MEDIA}"), &instance);
    objects.stock(&format!("v1/{nightly}"), &json!({ "name": nightly, "state": "READY" }));
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::unnamed(&[], None)]
#[case::named(&["shared-filesystem:media"], Some(format!("delete {MEDIA} with its snapshots {MEDIA}/snapshots/nightly")))]
fn a_hosted_filesystem_that_left_the_definition_stays_until_it_is_named(#[case] data: &[&str], #[case] deleted: Option<String>) -> Outcome {
    supplied(Shelf::google(kept), async || {
        let checkout = Checkout::declaring(&backend("tools").environments(environment("production")))?;
        checkout.update(filestore).await??;
        let (planned, media) = (checkout.removal(naming(data)?).await?, Target::from("shared-filesystem:media".parse::<Address>()?));
        let is_kept = planned.outcomes.iter().any(|outcome| outcome.target == media && matches!(outcome.settlement, Settlement::Kept(_)));
        let removal = planned.removals.iter().find(|removal| removal.target == media).map(|removal| removal.effect.to_string());
        assert_eq!((is_kept, removal), (deleted.is_none(), deleted), "{:?}", planned.outcomes);
        Ok(())
    })
}
