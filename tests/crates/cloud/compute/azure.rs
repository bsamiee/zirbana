use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;

use async_trait::async_trait;
use reqwest::Method;
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Identity, Location, Lookup, ObjectReference, Supplier, azure};
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Objects, Outcome, Reply, Request, Shelf, census, converges, online};
use zirbana_compute::addresses::{self, Address};
use zirbana_compute::attachments::Placement;
use zirbana_compute::machines::{Change, Lifecycle, LocalStorage, Machine, Power, PowerState};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const WEB: &str = "subscriptions/prod/resourcegroups/shop/providers/microsoft.compute/virtualmachines/web";
pub(crate) const OWNER: Uuid = Uuid::from_u128(7);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Contested {
    shelf: Shelf,
    place: &'static str,
    rival: &'static str,
    is_met: AtomicBool = AtomicBool::new(false),
}

#[async_trait]
impl Cloud for Contested {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let is_first = request.method() == Method::PUT && request.uri().path().trim_start_matches('/').eq_ignore_ascii_case(self.place) && !self.is_met.swap(true, Ordering::Relaxed);
        if is_first {
            let mut rival = Request::new(Bytes::from_static(self.rival.as_bytes()));
            (*rival.method_mut(), *rival.uri_mut()) = (Method::PATCH, request.uri().clone());
            self.shelf.answer(rival).await;
        }
        self.shelf.answer(request).await
    }

    async fn reset(&self) -> Outcome { self.shelf.reset().await }
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn web(immutable: &str, owner: Option<Uuid>) -> ObjectReference { ObjectReference::new::<Machine>(Identity { id: format!("/{WEB}"), immutable: immutable.to_owned() }, owner) }

pub(crate) fn server(objects: &mut Objects, view: &Value) {
    objects.publish("instanceView", view);
    objects.stock("virtualMachines", WEB, &json!({ "id": format!("/{WEB}"), "name": "web", "location": "westus", "tags": { "owning-request": OWNER }, "properties": { "vmId": "7000" } }));
}

pub(crate) fn powered(objects: &mut Objects, states: &[&str]) { server(objects, &json!({ "statuses": states.iter().map(|state| json!({ "code": state })).collect::<Vec<_>>() })); }

pub(crate) fn subscription(cloud: impl Cloud + 'static, run: impl AsyncFnOnce(&Internet, &azure::Subscription) -> Outcome) -> Outcome {
    online(cloud, async |internet| {
        let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        let location = Location { region: Some("westus".to_owned()), zone: None };
        run(internet, &azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location }).await
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::off(Shelf::azure(|objects| powered(objects, &["PowerState/running"])), Power::Off, PowerState::Stopped, 2)]
#[case::off_after_its_guest_shut_down(Shelf::azure(|objects| powered(objects, &["PowerState/stopped"])), Power::Off, PowerState::Stopped, 1)]
#[case::on_from_its_hibernation(Shelf::azure(|objects| powered(objects, &["PowerState/deallocated", "HibernationState/Hibernated"])), Power::On, PowerState::Running, 1)]
fn a_power_change_at_azure_sends_what_the_state_of_the_server_needs(#[case] shelf: Shelf, #[case] power: Power, #[case] want: PowerState, #[case] written: usize) -> Outcome {
    subscription(shelf, async |internet, subscription| {
        let machines: &dyn Supplier<Machine> = subscription;
        let settled = machines.settle(&web("7000", Some(OWNER)), &Change::Power(power), Uuid::new_v4(), Duration::from_mins(10)).await?;
        assert_eq!((settled.observed.power, internet.written()), (want, written), "Azure bills a server its guest shut down until it is deallocated");
        Ok(())
    })
}

#[rstest]
#[case::without_local_disks("plain", LocalStorage::None)]
#[case::with_a_temporary_disk("temporary", LocalStorage::Temporary)]
#[case::with_local_nvme_disks("nvme", LocalStorage::Data)]
fn a_stop_erases_what_the_local_disks_of_a_size_hold(#[case] size: &str, #[case] local: LocalStorage) -> Outcome {
    let shelf = Shelf::azure(|objects| {
        for (size, temporary, nvme) in [("plain", "0", "0"), ("temporary", "102400", "0"), ("nvme", "0", "1831420")] {
            let place = format!("subscriptions/prod/resourcegroups/shop/providers/microsoft.compute/virtualmachines/{size}");
            let properties = json!({ "vmId": size, "hardwareProfile": { "vmSize": size }, "storageProfile": { "osDisk": {} } });
            objects.stock("virtualMachines", &place, &json!({ "id": format!("/{place}"), "name": size, "location": "westus", "properties": properties }));
            let capabilities = [("MaxResourceVolumeMB", temporary), ("NvmeDiskSizeInMiB", nvme)].map(|(name, value)| json!({ "name": name, "value": value }));
            objects.stock("skus", &format!("subscriptions/prod/providers/microsoft.compute/skus/{size}"), &json!({ "name": size, "resourceType": "virtualMachines", "capabilities": capabilities }));
        }
    });
    subscription(shelf, async |_, subscription| {
        let machine = Supplier::<Machine>::find(subscription, Lookup::Id(size)).await?.ok_or("the server is gone")?;
        assert_eq!(machine.observed.lifecycle, Lifecycle::Persistent { local }, "{}", machine.observed);
        Ok(())
    })
}

#[rstest]
#[case::adds_a_tag(r#"{ "etag": "2", "tags": { "team": "billing" } }"#, true)]
#[case::takes_it_over(r#"{ "etag": "2", "tags": { "owning-request": "00000000-0000-0000-0000-000000000008" } }"#, false)]
fn an_address_is_assigned_unless_another_writer_takes_the_interface_over_meanwhile(#[case] rival: &'static str, #[case] is_ours: bool) -> Outcome {
    const INTERFACE: &str = "subscriptions/prod/resourcegroups/shop/providers/microsoft.network/networkinterfaces/web";
    const ADDRESS: &str = "subscriptions/prod/resourcegroups/shop/providers/microsoft.network/publicipaddresses/web";
    let shelf = Shelf::azure(|objects| {
        let named = |place: &str, properties| json!({ "id": format!("/{place}"), "name": "web", "location": "westus", "etag": "1", "tags": { "owning-request": OWNER }, "properties": properties });
        let configuration = json!({ "id": format!("/{INTERFACE}/ipConfigurations/main"), "properties": { "primary": true, "privateIPAddressVersion": "IPv4", "privateIPAddress": "10.0.0.4" } });
        objects.stock("virtualMachines", WEB, &named(WEB, json!({ "vmId": "web", "networkProfile": { "networkInterfaces": [{ "id": format!("/{INTERFACE}") }] } })));
        objects.stock("networkInterfaces", INTERFACE, &named(INTERFACE, json!({ "virtualMachine": { "id": format!("/{WEB}") }, "ipConfigurations": [configuration] })));
        objects.stock("publicIPAddresses", ADDRESS, &named(ADDRESS, json!({ "resourceGuid": "web", "ipAddress": "203.0.113.7" })));
    });
    subscription(Contested { shelf, place: INTERFACE, rival, .. }, async |_, subscription| {
        let (machines, addresses): (&dyn Supplier<Machine>, &dyn Supplier<Address>) = (subscription, subscription);
        let machine = &machines.read(Lookup::Id("web")).await?.ok_or("the machine is gone")?;
        let address = ObjectReference::new::<Address>(addresses.read(Lookup::Id("web")).await?.ok_or("the address is gone")?.identity, Some(OWNER));
        let place = Placement { machine, interface: None };
        let sent = addresses.change(&address, &addresses::Change::Assign(place), Uuid::new_v4()).await;
        let interface = subscription.client.find::<azure::Resource<azure::NetworkInterface>>(&subscription.url(azure::NETWORK_INTERFACES, "web")?).await?.ok_or("the interface is gone")?;
        let assigned = interface.properties.as_ref().and_then(|card| card.ip_configurations.first()?.properties.as_ref()?.public_ip_address.as_ref()?.id.as_deref());
        let want = is_ours.then(|| (format!("/{ADDRESS}"), "billing"));
        assert_eq!(assigned.map(str::to_ascii_lowercase).zip(interface.tag("team")), want, "the address and the tag of the other writer: {sent:?}");
        assert_eq!(sent.err().is_some_and(|error| error.is_rejected()), !is_ours, "nothing was sent to an interface of another owner");
        Ok(())
    })
}

#[test]
fn an_address_change_at_azure_removes_the_address_of_the_launch_after_any_lost_reply() -> Outcome {
    let shelf = Shelf::azure(|objects| {
        let place = |part: &str| format!("subscriptions/prod/resourcegroups/shop/providers/microsoft.{part}");
        let [machine, card] = ["compute/virtualmachines/web", "network/networkinterfaces/web"].map(place);
        let [launched, front] = ["network/publicipaddresses/launched", "network/publicipaddresses/front"].map(place);
        let named = |place: &str, properties| {
            let name = place.rsplit('/').next();
            json!({ "id": format!("/{place}"), "name": name, "location": "westus", "etag": "1", "tags": { "owning-request": OWNER }, "properties": properties })
        };
        let joined = json!({ "primary": true, "privateIPAddressVersion": "IPv4", "privateIPAddress": "10.0.0.4", "publicIPAddress": { "id": format!("/{launched}") } });
        let configuration = json!({ "id": format!("/{card}/ipConfigurations/main"), "properties": joined });
        objects.stock("virtualMachines", &machine, &named(&machine, json!({ "vmId": "web", "networkProfile": { "networkInterfaces": [{ "id": format!("/{card}") }] } })));
        objects.stock("networkInterfaces", &card, &named(&card, json!({ "virtualMachine": { "id": format!("/{machine}") }, "ipConfigurations": [configuration] })));
        objects.stock("publicIPAddresses", &launched, &named(&launched, json!({ "resourceGuid": "launched", "ipAddress": "203.0.113.6", "deleteOption": "Delete" })));
        objects.stock("publicIPAddresses", &front, &named(&front, json!({ "resourceGuid": "front", "ipAddress": "203.0.113.7" })));
    });
    subscription(shelf, async |internet, subscription| {
        let (machines, addresses): (&dyn Supplier<Machine>, &dyn Supplier<Address>) = (subscription, subscription);
        let assign = async |(): &()| {
            let machine = &machines.read(Lookup::Id("web")).await?.ok_or("the machine is gone")?;
            let front = ObjectReference::new::<Address>(addresses.read(Lookup::Id("front")).await?.ok_or("the address is gone")?.identity, Some(OWNER));
            addresses.change(&front, &addresses::Change::Assign(Placement { machine, interface: None }), Uuid::new_v4()).await?;
            Outcome::Ok(())
        };
        let left = async |(): &()| Outcome::Ok(census(addresses).await?.into_iter().map(|address| (address.name, address.observed.assigned.len())).collect::<Vec<_>>());
        converges(internet, async || Outcome::Ok(()), assign, left).await?;
        assert_eq!(left(&()).await?, [(Some("front".to_owned()), 1)], "the address of the launch is gone and billed no longer");
        Ok(())
    })
}
