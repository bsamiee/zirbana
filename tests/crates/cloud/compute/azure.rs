use core::net::IpAddr;

use reqwest::Method;
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_INTERFACES, NetworkInterface, Resource};
use zirbana_accounts::{ProviderError, Supplier};
use zirbana_accounts_tests::{Cloud, Outcome, Request, Shelf, online};
use zirbana_compute::addresses::Address;
use zirbana_compute::attachments::{self, Placement};
use zirbana_compute::machines::azure::{Image, Interface, Launch};
use zirbana_compute::machines::{Lifecycle, LocalStorage, Machine};

use crate::accounts::{OWNER, WEB, azure, found, order, owned, request, stock_azure};

// --- [VALUES] --------------------------------------------------------------------------

const CARD: &str = "/subscriptions/prod/resourcegroups/shop/providers/microsoft.network/networkinterfaces/web";

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::without_local_disks("0", "0", LocalStorage::None, false)]
#[case::with_a_temporary_disk("102400", "0", LocalStorage::Temporary, false)]
#[case::with_local_nvme_disks("0", "1831420", LocalStorage::Data, true)]
fn a_stop_erases_what_the_local_disks_of_a_size_hold(#[case] temporary: &'static str, #[case] nvme: &'static str, #[case] local: LocalStorage, #[case] loses_data: bool) -> Outcome {
    let shelf = Shelf::azure(move |objects| {
        stock_azure(objects, WEB, &json!({ "vmId": "web" }));
        let capabilities = [("MaxResourceVolumeMB", temporary), ("NvmeDiskSizeInMiB", nvme)].map(|(name, value)| json!({ "name": name, "value": value }));
        let size = json!({ "name": "Standard_DS3_v2", "resourceType": "virtualMachines", "capabilities": capabilities });
        objects.stock("subscriptions/prod/providers/microsoft.compute/skus/Standard_DS3_v2", &size);
    });
    online(shelf, async |_| {
        let lifecycle = found::<Machine>(&azure()?, "web").await?.observed.lifecycle;
        assert_eq!((lifecycle, lifecycle.loses_data_when_stopped()), (Lifecycle::Persistent { local }, loses_data));
        Ok(())
    })
}

#[test]
fn a_machine_is_reached_at_its_primary_card_wherever_the_other_ones_stand() -> Outcome {
    let shelf = Shelf::azure(|objects| {
        let cards = [("spare", "10.0.0.4", false), ("main", "10.0.1.4", true)].map(|(name, address, primary)| {
            let card = CARD.replace("/web", &format!("/{name}"));
            let configuration = json!({ "id": format!("{card}/ipConfigurations/main"), "properties": { "primary": true, "privateIPAddress": address } });
            stock_azure(objects, &card, &json!({ "virtualMachine": { "id": WEB }, "ipConfigurations": [configuration] }));
            json!({ "id": card, "properties": { "primary": primary } })
        });
        stock_azure(objects, WEB, &json!({ "vmId": "web", "networkProfile": { "networkInterfaces": cards } }));
    });
    online(shelf, async |_| {
        let web = found::<Machine>(&azure()?, "web").await?.observed;
        assert_eq!(web.address(None), Some(IpAddr::from([10, 0, 1, 4])), "Azure gives the other cards no gateway: {:?}", web.private);
        Ok(())
    })
}

#[rstest]
#[case::in_the_subnet_of_the_order("web", true, true)]
#[case::in_another_subnet("data", true, false)]
#[case::that_forwards_nothing("web", false, false)]
fn a_new_server_takes_an_existing_interface_that_has_what_its_order_states(#[case] subnet: &'static str, #[case] forwards: bool, #[case] is_taken: bool) -> Outcome {
    let shelf = Shelf::azure(move |objects| {
        let configuration = json!({ "id": format!("{CARD}/ipConfigurations/main"), "properties": { "primary": true, "subnet": { "id": subnet } } });
        stock_azure(objects, CARD, &json!({ "enableIPForwarding": forwards, "ipConfigurations": [configuration] }));
    });
    online(shelf, async |internet| {
        let machines: &dyn Supplier<Machine> = &azure()?;
        let image = Image::Id("/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Compute/images/web".to_owned());
        let launch = Launch { image, interface: Interface::Existing(CARD.to_owned()), subnet: Some("web".to_owned()), ip_forwarding: true, .. };
        let ordered = machines.create(request(&order("Standard_DS3_v2", launch)), OWNER).await;
        assert_eq!((ordered.is_ok(), internet.written() > 0), (is_taken, is_taken), "{ordered:?}");
        Ok(())
    })
}

#[rstest]
#[case::adds_a_tag(json!({ "etag": "2", "tags": { "team": "billing" } }), true)]
#[case::takes_it_over(json!({ "etag": "2", "tags": { "owning-request": Uuid::from_u128(8) } }), false)]
fn an_address_is_assigned_unless_another_writer_takes_the_interface_over_meanwhile(#[case] rival: Value, #[case] is_ours: bool) -> Outcome {
    const FRONT: &str = "/subscriptions/prod/resourcegroups/shop/providers/microsoft.network/publicipaddresses/front";
    let shelf = Shelf::azure(|objects| {
        let configuration = json!({ "id": format!("{CARD}/ipConfigurations/main"), "properties": { "primary": true, "privateIPAddressVersion": "IPv4", "privateIPAddress": "10.0.0.4" } });
        stock_azure(objects, WEB, &json!({ "vmId": "web", "networkProfile": { "networkInterfaces": [{ "id": CARD }] } }));
        stock_azure(objects, CARD, &json!({ "virtualMachine": { "id": WEB }, "ipConfigurations": [configuration] }));
        stock_azure(objects, FRONT, &json!({ "resourceGuid": "front", "ipAddress": "203.0.113.7" }));
    });
    let contested = shelf.preceded(1, move |request| {
        let is_edit = request.method() == Method::PUT && request.uri().path().eq_ignore_ascii_case(CARD);
        Request::builder().method(Method::PATCH).uri(request.uri().clone()).body(rival.to_string().into()).ok().filter(|_| is_edit)
    });
    online(contested, async |_| {
        let subscription = &azure()?;
        let (addresses, machine): (&dyn Supplier<Address>, _) = (subscription, found::<Machine>(subscription, "web").await?);
        let place = Placement { machine: &machine, interface: None };
        let sent = addresses.change(&owned(&found(addresses, "front").await?), &attachments::Change::Attach { to: place, .. }, Uuid::new_v4(), addresses.limits().step).await;
        let card = subscription.client.find::<Resource<NetworkInterface>>(&subscription.url(NETWORK_INTERFACES, "web")?).await?.ok_or("the interface is gone")?;
        let assigned = card.properties.ip_configurations.first().and_then(|address| address.properties.public_ip_address.as_ref()?.id.as_deref());
        assert_eq!(assigned.map(str::to_ascii_lowercase).as_deref().zip(card.tag("team")), is_ours.then_some((FRONT, "billing")), "the address and the tag of the other writer: {sent:?}");
        assert_eq!(sent.err().as_ref().is_some_and(ProviderError::is_rejected), !is_ours, "nothing was sent to an interface of another owner");
        Ok(())
    })
}
