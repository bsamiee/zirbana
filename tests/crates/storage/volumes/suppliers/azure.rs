use core::assert_matches;
use std::io::ErrorKind;

use rstest::rstest;
use serde_json::json;
use zirbana_accounts::{Condition, Lookup, Refusal, Supplier};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, accounts, online};
use zirbana_volumes::filesystems::{Files, MountTarget, MountTargetRequest, Redundancy, Request, SharedFilesystem};
use zirbana_volumes::{Locality, Throughput, Transport, Tunnel};

use super::AZURE_FILES;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const SUBNET: &str = "/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Network/virtualNetworks/shop/subnets/files";

const NETWORKING: &str = "subscriptions/prod/resourcegroups/shop/providers/microsoft.network";
const SHARES: &str = "subscriptions/prod/resourcegroups/shop/providers/microsoft.fileshares/fileshares";

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn shares(objects: &mut Objects) {
    interface(objects, "share", "10.0.0.7");
    let database = json!([{ "properties": { "privateLinkServiceId": "/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Sql/servers/orders" } }]);
    let endpoint = format!("{NETWORKING}/privateendpoints/database");
    objects.stock(&endpoint, &json!({ "id": format!("/{endpoint}"), "name": "database", "properties": { "privateLinkServiceConnections": database } }));
    let properties = json!({ "provisionedStorageGiB": 100, "mountName": "media", "redundancy": "Local" });
    objects.stock(&format!("{SHARES}/other"), &json!({ "id": format!("/{SHARES}/other"), "name": "other", "location": "westus", "properties": properties }));
}

fn interface(objects: &mut Objects, name: &str, address: &str) -> String {
    let id = format!("{NETWORKING}/networkinterfaces/{name}");
    let configurations = json!([{ "properties": { "privateIPAddress": address } }]);
    objects.stock(&id, &json!({ "id": format!("/{id}"), "properties": { "ipConfigurations": configurations } }));
    format!("/{id}")
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::without_a_capacity(Request { capacity: None, ..AZURE_FILES }, ErrorKind::InvalidInput)]
#[case::with_backups_of_another_supplier(Request { automatic_backups: Some(true), ..AZURE_FILES }, ErrorKind::Unsupported)]
#[case::with_throughput_that_follows_use(Request { throughput: Some(Throughput::Elastic), ..AZURE_FILES }, ErrorKind::Unsupported)]
fn a_share_is_ordered_with_the_settings_that_azure_has(#[case] request: Request<'static>, #[case] kind: ErrorKind) -> Outcome {
    let filesystems: &dyn Supplier<SharedFilesystem> = &accounts::azure(None, None)?;
    let refusal = filesystems.review(&request).err().and_then(|error| error.refusal());
    assert_eq!(refusal.map(Refusal::kind), Some(kind), "{refusal:?}");
    Ok(())
}

#[test]
fn a_machine_mounts_an_azure_share_through_its_private_endpoint_under_the_name_of_the_share() -> Outcome {
    const HOST: &str = "fs-vl0a1b2c3.z1.file.storage.azure.net";
    const NETWORK: &str = "/subscriptions/prod/resourcegroups/shop/providers/microsoft.network/virtualnetworks/shop";
    let shelf = Shelf::azure(|objects| {
        shares(objects);
        for (name, status, network, address) in [("abroad", "Approved", "media", "10.1.0.7"), ("files", "Approved", "shop", "10.0.0.8"), ("rejected", "Rejected", "shop", "10.0.0.9")] {
            let (id, interface) = (format!("{NETWORKING}/privateendpoints/{name}"), interface(objects, name, address));
            let connection = json!({ "privateLinkServiceId": format!("/{SHARES}/other"), "privateLinkServiceConnectionState": { "status": status } });
            let subnet = SUBNET.replace("virtualNetworks/shop", &format!("virtualNetworks/{network}"));
            let endpoint = json!({ "subnet": { "id": subnet }, "networkInterfaces": [{ "id": interface }], "privateLinkServiceConnections": [{ "properties": connection }] });
            objects.stock(&id, &json!({ "id": format!("/{id}"), "name": name, "properties": endpoint }));
        }
    });
    online(shelf, async |_| {
        let subscription = &accounts::azure(Some("shop"), Some("westus"))?;
        let share = Supplier::<SharedFilesystem>::find(subscription, Lookup::Id(&format!("/{SHARES}/other"))).await?.ok_or("the share is missing")?;
        let export = subscription.export(&share, &Locality { network: Some(NETWORK.to_owned()), .. }).await?;
        assert_eq!((export.source().to_string().as_str(), &export.transport), ("10.0.0.8:/fs-vl0a1b2c3/media", &Transport::Tunnel(Tunnel { name: HOST.to_owned(), .. })));
        let targets = subscription.mount_targets(&share).await?;
        let states = targets.iter().map(|target| (target.name.as_deref(), target.is_ready(), target.failure().is_some())).collect::<Vec<_>>();
        assert_eq!(states, [(Some("abroad"), true, false), (Some("files"), true, false), (Some("rejected"), false, true)]);
        assert_eq!((share.observed.redundancy, share.location.region.as_deref()), (Some(Redundancy::Zonal), Some("westus")));
        let request = MountTargetRequest { filesystem: &share, subnet: SUBNET, security_groups: Some(&["sg-1".to_owned()].into()) };
        let refusal = Supplier::<MountTarget>::check(subscription, &request).err().and_then(|error| error.refusal());
        assert_matches!(refusal, Some(Refusal::Unsupported(_)), "a security group that nothing would ask");
        Ok(())
    })
}

#[rstest]
#[case::repeated_by_azure("TransientFailure", Condition::Pending)]
#[case::ended("Failed", Condition::Failed("its provisioning ended as Failed".to_owned()))]
fn a_share_that_failed_is_pending_while_azure_repeats_it(#[case] state: &'static str, #[case] condition: Condition) -> Outcome {
    let shelf = Shelf::azure(move |objects| {
        shares(objects);
        objects.edit(&format!("{SHARES}/other"), &json!({ "properties": { "provisioningState": state } }));
    });
    online(shelf, async |_| {
        let share = Supplier::<SharedFilesystem>::find(&accounts::azure(Some("shop"), Some("westus"))?, Lookup::Id(&format!("/{SHARES}/other"))).await?;
        assert_eq!(share.map(|share| share.condition), Some(condition));
        Ok(())
    })
}
