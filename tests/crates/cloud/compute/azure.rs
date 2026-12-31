use reqwest::Method;
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_INTERFACES, NetworkInterface, Resource};
use zirbana_accounts::{ProviderError, Supplier};
use zirbana_accounts_tests::{Cloud, Objects, Outcome, Request, Shelf, census, converges, online};
use zirbana_compute::addresses::Address;
use zirbana_compute::attachments::{self, Placement};
use zirbana_compute::machines::{Lifecycle, LocalStorage, Machine};

use crate::accounts::{WEB, azure, found, owned, stock_azure};

// --- [FIXTURES] ------------------------------------------------------------------------

const CARD: &str = "/subscriptions/prod/resourcegroups/shop/providers/microsoft.network/networkinterfaces/web";

const ADDRESSES: &str = "/subscriptions/prod/resourcegroups/shop/providers/microsoft.network/publicipaddresses";

fn stock_server(objects: &mut Objects, joined: &Value) {
    let configuration = json!({ "id": format!("{CARD}/ipConfigurations/main"), "properties": joined });
    stock_azure(objects, WEB, &json!({ "vmId": "web", "networkProfile": { "networkInterfaces": [{ "id": CARD }] } }));
    stock_azure(objects, CARD, &json!({ "virtualMachine": { "id": WEB }, "ipConfigurations": [configuration] }));
    stock_azure(objects, &format!("{ADDRESSES}/front"), &json!({ "resourceGuid": "front", "ipAddress": "203.0.113.7" }));
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::without_local_disks("plain", LocalStorage::None, false)]
#[case::with_a_temporary_disk("temporary", LocalStorage::Temporary, false)]
#[case::with_local_nvme_disks("nvme", LocalStorage::Data, true)]
fn a_stop_erases_what_the_local_disks_of_a_size_hold(#[case] size: &str, #[case] local: LocalStorage, #[case] loses_data: bool) -> Outcome {
    let shelf = Shelf::azure(|objects| {
        for (size, temporary, nvme) in [("plain", "0", "0"), ("temporary", "102400", "0"), ("nvme", "0", "1831420")] {
            stock_azure(objects, &WEB.replace("/web", &format!("/{size}")), &json!({ "vmId": size, "hardwareProfile": { "vmSize": size } }));
            let capabilities = [("MaxResourceVolumeMB", temporary), ("NvmeDiskSizeInMiB", nvme)].map(|(name, value)| json!({ "name": name, "value": value }));
            objects.stock("skus", &format!("subscriptions/prod/providers/microsoft.compute/skus/{size}"), &json!({ "name": size, "resourceType": "virtualMachines", "capabilities": capabilities }));
        }
    });
    online(shelf, async |_| {
        let lifecycle = found::<Machine>(&azure()?, size).await?.observed.lifecycle;
        assert_eq!((lifecycle, lifecycle.loses_data_when_stopped()), (Lifecycle::Persistent { local }, loses_data));
        Ok(())
    })
}

#[rstest]
#[case::adds_a_tag(json!({ "etag": "2", "tags": { "team": "billing" } }), true)]
#[case::takes_it_over(json!({ "etag": "2", "tags": { "owning-request": Uuid::from_u128(8) } }), false)]
fn an_address_is_assigned_unless_another_writer_takes_the_interface_over_meanwhile(#[case] rival: Value, #[case] is_ours: bool) -> Outcome {
    let shelf = Shelf::azure(|objects| stock_server(objects, &json!({ "primary": true, "privateIPAddressVersion": "IPv4", "privateIPAddress": "10.0.0.4" })));
    let contested = shelf.preceded(1, move |request| {
        let is_edit = request.method() == Method::PUT && request.uri().path().eq_ignore_ascii_case(CARD);
        Request::builder().method(Method::PATCH).uri(request.uri().clone()).body(rival.to_string().into()).ok().filter(|_| is_edit)
    });
    online(contested, async |_| {
        let subscription = &azure()?;
        let (addresses, machine): (&dyn Supplier<Address>, _) = (subscription, found::<Machine>(subscription, "web").await?);
        let place = Placement { machine: &machine, interface: None };
        let sent = addresses.change(&owned(&found(addresses, "front").await?), &attachments::Change::Attach { to: place, .. }, Uuid::new_v4()).await;
        let card = subscription.client.find::<Resource<NetworkInterface>>(&subscription.url(NETWORK_INTERFACES, "web")?).await?.ok_or("the interface is gone")?;
        let assigned = card.properties.as_ref().and_then(|card| card.ip_configurations.first()?.properties.as_ref()?.public_ip_address.as_ref()?.id.as_deref());
        let want = is_ours.then(|| (format!("{ADDRESSES}/front"), "billing"));
        assert_eq!(assigned.map(str::to_ascii_lowercase).zip(card.tag("team")), want, "the address and the tag of the other writer: {sent:?}");
        assert_eq!(sent.err().as_ref().is_some_and(ProviderError::is_rejected), !is_ours, "nothing was sent to an interface of another owner");
        Ok(())
    })
}

#[test]
fn an_address_change_at_azure_removes_the_address_of_the_launch_after_any_lost_reply() -> Outcome {
    let shelf = Shelf::azure(|objects| {
        let launched = format!("{ADDRESSES}/launched");
        stock_server(objects, &json!({ "primary": true, "privateIPAddressVersion": "IPv4", "privateIPAddress": "10.0.0.4", "publicIPAddress": { "id": launched } }));
        stock_azure(objects, &launched, &json!({ "resourceGuid": "launched", "ipAddress": "203.0.113.6", "deleteOption": "Delete" }));
    });
    online(shelf, async |internet| {
        let subscription = &azure()?;
        let addresses: &dyn Supplier<Address> = subscription;
        let assign = async |(): &()| {
            let (machine, front) = (found::<Machine>(subscription, "web").await?, owned(&found(addresses, "front").await?));
            addresses.change(&front, &attachments::Change::Attach { to: Placement { machine: &machine, interface: None }, .. }, Uuid::new_v4()).await?;
            Outcome::Ok(())
        };
        let left = async |(): &()| Outcome::Ok(census(addresses).await?.into_iter().map(|address| (address.name, address.observed.attached.len())).collect::<Vec<_>>());
        converges(internet, async || Outcome::Ok(()), assign, left).await?;
        assert_eq!(left(&()).await?, [(Some("front".to_owned()), 1)], "the address of the launch is gone and billed no longer");
        Ok(())
    })
}
