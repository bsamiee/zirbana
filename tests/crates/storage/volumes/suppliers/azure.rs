use core::{num::NonZero, time::Duration};

use rstest::rstest;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::azure::{Client, Credential, Subscription};
use zirbana_accounts::{Location, Lookup, Refusal, Supplier};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, bought, online};
use zirbana_volumes::filesystems::{Files, MountTarget, MountTargetRequest, Redundancy, Request, Service, SharedFilesystem, Snapshot, State, Throughput};
use zirbana_volumes::{Locality, Transport};

use super::{TEBIBYTE, keeps_the_contract_of_filesystems, keeps_the_contract_of_mount_targets, keeps_the_contract_of_snapshots, ordered};

// --- [VALUES] --------------------------------------------------------------------------

const AZURE_FILES: Request<'static> = Request { redundancy: Redundancy::Regional, service: Service::AzureFiles { capacity: TEBIBYTE, iops: None, throughput_mibps: None } };

const NETWORKING: &str = "subscriptions/prod/resourcegroups/shop/providers/microsoft.network";
const SHARES: &str = "subscriptions/prod/resourcegroups/shop/providers/microsoft.fileshares/fileshares";
const SUBNET: &str = "/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Network/virtualNetworks/shop/subnets/files";

// --- [FIXTURES] ------------------------------------------------------------------------

fn shares(objects: &mut Objects) {
    let created = json!({ "createdAt": "2026-12-24T00:00:00Z" });
    let performance = json!({
        "hostName": "fs-vl0a1b2c3.z1.file.storage.azure.net",
        "provisioningState": "Succeeded",
        "provisionedIOPerSec": 4_000,
        "provisionedThroughputMiBPerSec": 200
    });
    objects.publish("fileShares", &json!({ "systemData": created, "properties": performance }));
    objects.publish("fileShareSnapshots", &json!({ "systemData": created, "properties": { "snapshotTime": "2026-12-24T00:00:00Z" } }));
    let connection = json!({ "networkInterfaces": [{ "id": format!("/{NETWORKING}/networkinterfaces/share") }] });
    objects.publish("privateEndpoints", &json!({ "properties": { "provisioningState": "Succeeded", "resourceGuid": "1" } }));
    objects.publish("privateEndpoints", &json!({ "properties": connection }));
    let address = json!({ "ipConfigurations": [{ "properties": { "privateIPAddress": "10.0.0.7" } }] });
    objects.stock("networkInterfaces", &format!("{NETWORKING}/networkinterfaces/share"), &json!({ "id": format!("/{NETWORKING}/networkinterfaces/share"), "properties": address }));
    let database = json!([{ "properties": { "privateLinkServiceId": "/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Sql/servers/orders" } }]);
    let endpoint = format!("{NETWORKING}/privateendpoints/database");
    objects.stock("privateEndpoints", &endpoint, &json!({ "id": format!("/{endpoint}"), "name": "database", "properties": { "privateLinkServiceConnections": database } }));
    let other = json!({ "id": format!("/{SHARES}/other"), "name": "other", "location": "westus", "properties": { "provisionedStorageGiB": 100, "mountName": "media", "redundancy": "Local" } });
    objects.stock("fileShares", &format!("{SHARES}/other"), &other);
}

pub(super) fn subscription() -> Outcome<Subscription> {
    let client = Client::connect(Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
    Ok(Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location { region: Some("westus".to_owned()), zone: None } })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn azure_files_keeps_the_contract() -> Outcome {
    online(Shelf::azure(shares), async |internet| {
        let subscription = &subscription()?;
        keeps_the_contract_of_filesystems(internet, subscription, AZURE_FILES).await?;
        keeps_the_contract_of_mount_targets(internet, subscription, subscription, AZURE_FILES, SUBNET).await?;
        keeps_the_contract_of_snapshots(internet, subscription, subscription, AZURE_FILES).await
    })
}

#[test]
fn a_change_of_an_azure_share_leaves_undeclared_rates_as_azure_chose_them() -> Outcome {
    online(Shelf::azure(shares), async |_| {
        let subscription = &subscription()?;
        let filesystems: &dyn Supplier<SharedFilesystem> = subscription;
        let share = ordered(filesystems, AZURE_FILES).await?;
        let reference = filesystems.record(&share, share.owning_request()).await?;
        let capacity = TEBIBYTE.saturating_add(1);
        let service = Service::AzureFiles { capacity, iops: NonZero::new(5_000), throughput_mibps: None };
        let settled = filesystems.settle(&reference, &Request { service, ..AZURE_FILES }, Uuid::new_v4(), Duration::from_mins(5)).await?;
        let rates = [share.observed, settled.observed].map(|share| (share.capacity.map(|bytes| bytes.get() >> 30), share.iops.map(NonZero::get), share.throughput));
        let throughput = NonZero::new(200).map(Throughput::Provisioned);
        assert_eq!(rates, [(Some(1_024), Some(4_000), throughput), (Some(1_025), Some(5_000), throughput)]);
        Ok(())
    })
}

#[test]
fn a_machine_mounts_an_azure_share_through_its_private_endpoint_under_the_name_of_the_share() -> Outcome {
    const HOST: &str = "fs-vl0a1b2c3.z1.file.storage.azure.net";
    let shelf = Shelf::azure(|objects| {
        shares(objects);
        for (name, status, network, address) in [("abroad", "Approved", "media", "10.1.0.7"), ("files", "Approved", "shop", "10.0.0.8"), ("rejected", "Rejected", "shop", "10.0.0.9")] {
            let (id, interface) = (format!("{NETWORKING}/privateendpoints/{name}"), format!("{NETWORKING}/networkinterfaces/{name}"));
            let connection = json!({ "privateLinkServiceId": format!("/{SHARES}/other"), "privateLinkServiceConnectionState": { "status": status } });
            let endpoint = json!({
                "subnet": { "id": SUBNET.replace("virtualNetworks/shop", &format!("virtualNetworks/{network}")) },
                "networkInterfaces": [{ "id": format!("/{interface}") }],
                "privateLinkServiceConnections": [{ "properties": connection }],
            });
            objects.stock("networkInterfaces", &interface, &json!({ "id": format!("/{interface}"), "properties": { "ipConfigurations": [{ "properties": { "privateIPAddress": address } }] } }));
            objects.stock("privateEndpoints", &id, &json!({ "id": format!("/{id}"), "name": name, "properties": endpoint }));
        }
    });
    online(shelf, async |_| {
        let subscription = &subscription()?;
        let share = Supplier::<SharedFilesystem>::find(subscription, Lookup::Id(&format!("/{SHARES}/other"))).await?.ok_or("the share is missing")?;
        let network = SUBNET.strip_suffix("/subnets/files").ok_or("the subnet has no network")?;
        let export = subscription.export(&share, &Locality { network: Some(network.to_ascii_lowercase()), .. }).await?;
        assert_eq!((export.source().to_string().as_str(), &export.transport), ("10.0.0.8:/fs-vl0a1b2c3/media", &Transport::Tunnel { name: HOST.to_owned(), authority: None }));
        let targets = subscription.mount_targets(&share).await?;
        let states = targets.iter().map(|target| (target.name.as_deref(), target.ready, target.failure.is_some())).collect::<Vec<_>>();
        assert_eq!(states, [(Some("abroad"), true, false), (Some("files"), true, false), (Some("rejected"), false, true)]);
        assert_eq!((share.observed.redundancy, share.location.region.as_deref()), (Some(Redundancy::Zonal), Some("westus")));
        Ok(())
    })
}

#[rstest]
#[case::repeated_by_azure("TransientFailure", true, false)]
#[case::ended("Failed", false, true)]
fn a_share_that_failed_is_pending_while_azure_repeats_it(#[case] state: &'static str, #[case] is_pending: bool, #[case] has_failed: bool) -> Outcome {
    let shelf = Shelf::azure(|objects| {
        shares(objects);
        for state in ["TransientFailure", "Failed"] {
            let id = format!("{SHARES}/{}", state.to_ascii_lowercase());
            objects.stock("fileShares", &id, &json!({ "id": format!("/{id}"), "name": state, "properties": { "provisioningState": state } }));
        }
    });
    online(shelf, async |_| {
        let subscription = subscription()?;
        let filesystems: &dyn Supplier<SharedFilesystem> = &subscription;
        let share = filesystems.read(Lookup::Id(&format!("/{SHARES}/{}", state.to_ascii_lowercase()))).await?.ok_or("the share is missing")?;
        assert_eq!((share.is_pending(), share.failure.is_some(), share.observed.state), (is_pending, has_failed, Some(State::Native(state.to_owned()))));
        Ok(())
    })
}

#[test]
fn azure_reads_a_snapshot_below_the_mount_and_takes_no_security_group() -> Outcome {
    online(Shelf::azure(shares), async |internet| {
        let subscription = &subscription()?;
        let share = ordered(subscription, AZURE_FILES).await?;
        let owner = Uuid::new_v4();
        let snapshot = bought::<Snapshot>(subscription, &share, owner).await?;
        assert_eq!((snapshot.observed.path, snapshot.owner.and_then(|owner| owner.request()), snapshot.ready), (format!(".snapshots/snapshot-{}", owner.simple()), Some(owner), true));
        internet.written();
        let request = MountTargetRequest { filesystem: &share, subnet: SUBNET, security_groups: Some(&["sg-1".to_owned()].into()) };
        let refusal = Supplier::<MountTarget>::create(subscription, request, owner).await.err().and_then(|error| error.refusal());
        assert!(matches!(refusal, Some(Refusal::Unsupported(_))) && internet.written() == 0, "{refusal:?}");
        Ok(())
    })
}
