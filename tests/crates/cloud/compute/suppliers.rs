#![cfg(target_os = "linux")]

use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use azure_core::base64;
use reqwest::{Method, Url};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Declaration, Kind, Location, Lookup, Natives, Progress, Provider, Recorded, Records, Resource, Standing, Supplier, azure, digitalocean, google, hostinger, incus};
use zirbana_accounts_tests::{Answers, Bytes, Cloud, Internet, Outcome, Reply, Request, Shelf, bought, google_key, keeps_the_contract, online};
use zirbana_compute::addresses::{self, Address, AddressFamily, Endpoint, SubnetRange};
use zirbana_compute::disks::{self, Disk, Snapshot};
use zirbana_compute::images::Image;
use zirbana_compute::inventory::{Compute, Stock};
use zirbana_compute::machines::incus::{InstanceSnapshot, SnapshotRequest};
use zirbana_compute::machines::{self, BootDisk, Change, Launch, Machine, NetworkAttachment, Power, PowerState, Size};

// --- [FIXTURES] ------------------------------------------------------------------------

struct Server {
    size: Size,
    launch: Launch,
    network: Option<NetworkAttachment>,
}

impl Server {
    fn new(size: &str, launch: impl Into<Launch>) -> Self { Self { size: Size::Named(size.to_owned()), launch: launch.into(), network: None } }

    fn request(&self) -> machines::Request<'_> {
        machines::Request {
            name: "web",
            size: &self.size,
            boot: BootDisk::default(),
            network: self.network.as_ref(),
            public_key: "ssh-ed25519 AAAA web",
            port: NonZero::new(2222),
            launch: &self.launch,
        }
    }
}

async fn keep_the_contract(internet: &Internet, compute: &dyn Compute, server: &Server) -> Outcome {
    const DISK: disks::Request<'static> = disks::Request { bytes: NonZero::<u64>::MIN, kind: None, snapshot: None };
    let Stock { machines, disks, snapshots, images, addresses } = compute.stock();
    let ((disks, snapshots), images) = disks.zip(snapshots).zip(images).ok_or("the account stocks machines alone")?;
    keeps_the_contract::<Machine, _>(internet, machines, async || Ok(server), |server| server.request()).await?;
    keeps_the_contract::<Disk, _>(internet, disks, async || Ok(()), |()| DISK).await?;
    keeps_the_contract::<Snapshot, _>(internet, snapshots, async || bought(disks, DISK, Uuid::new_v4()).await, |held| held).await?;
    keeps_the_contract::<Image, _>(internet, images, async || bought(machines, server.request(), Uuid::new_v4()).await, |held| held).await?;
    let Some(addresses) = addresses else {
        assert_eq!(compute.provider(), Provider::Incus, "the account stocks no addresses");
        return Ok(());
    };
    keeps_the_contract::<Address, _>(internet, addresses, async || Ok(()), |()| addresses::Request { family: AddressFamily::Ipv4, machine: None }).await
}

async fn ordered<Account>(account: &Account, server: &Server) -> Outcome<<Machine as Kind<Account>>::Native>
where
    Account: Natives<<Machine as Kind<Account>>::Native>,
    Machine: Kind<Account>,
{
    let made = bought::<Machine>(account, server.request(), Uuid::new_v4()).await?;
    Ok(<Machine as Kind<Account>>::fetch(account, &made.identity.id).await?.ok_or("the order left nothing")?)
}

#[track_caller]
fn assert_listens(settings: Option<&str>) { assert!(settings.is_some_and(|settings| settings.contains("2222")), "the first boot reads the port of the order: {settings:?}") }

#[derive(Debug)]
struct Contested {
    shelf: Shelf,
    place: &'static str,
    is_met: AtomicBool,
}

#[async_trait]
impl Cloud for Contested {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let is_first = request.method() == Method::PUT && request.uri().path().trim_start_matches('/').eq_ignore_ascii_case(self.place) && !self.is_met.swap(true, Ordering::Relaxed);
        if is_first {
            let mut rival = Request::new(Bytes::from_static(br#"{ "etag": "2", "tags": { "team": "billing" } }"#));
            (*rival.method_mut(), *rival.uri_mut()) = (Method::PATCH, request.uri().clone());
            self.shelf.answer(rival).await;
        }
        self.shelf.answer(request).await
    }

    async fn reset(&self) -> Outcome { self.shelf.reset().await }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn digitalocean_keeps_the_contract() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        ["droplets", "volumes", "reserved_ips"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "status": "off", "region": { "slug": "fra1" } })));
        objects.publish("snapshots", &json!({ "regions": ["fra1"] }));
        objects.stock("droplets", "droplets/7", &json!({ "id": 7 }));
        objects.stock("volumes", "volumes/logs", &json!({ "id": "logs" }));
        objects.stock("snapshots", "snapshots/logs", &json!({ "id": "logs" }));
        objects.stock("snapshots", "snapshots/web", &json!({ "id": "web", "resource_type": "droplet" }));
        objects.stock("reserved_ips", "reserved_ips/203.0.113.200", &json!({ "ip": "203.0.113.200" }));
    });
    online(shelf, async |internet| {
        let team = digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned()));
        let launch = machines::digitalocean::Launch { image: "debian-13-x64".to_owned(), vpc: None, subnet: None, ipv6: false, user: "deploy".to_owned() };
        let server = Server::new("s-1vcpu-1gb", launch);
        assert_listens(ordered(&team, &server).await?.pointer("/user_data").and_then(Value::as_str));
        keep_the_contract(internet, &team, &server).await
    })
}

#[test]
fn azure_keeps_the_contract_and_lists_a_disk_declared_in_another_case_once() -> Outcome {
    let shelf = Shelf::azure(|objects| {
        objects.publish("instanceView", &json!({ "statuses": [{ "code": "OSState/generalized" }, { "code": "PowerState/deallocated" }] }));
        for (namespace, kind) in [("Compute", "virtualMachines"), ("Compute", "disks"), ("Compute", "snapshots"), ("Compute", "images"), ("Network", "publicIPAddresses")] {
            let place = format!("subscriptions/prod/resourceGroups/shop/providers/Microsoft.{namespace}/{kind}/other");
            let other = json!({ "id": format!("/{place}"), "name": "other", "location": "westus", "properties": { "uniqueId": "other", "resourceGuid": "other", "vmId": "other" } });
            objects.stock(kind, &place.to_ascii_lowercase(), &other);
        }
    });
    online(shelf, async |internet| {
        let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        let subscription = azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location { region: Some("westus".to_owned()), zone: None } };
        let disks: &dyn Supplier<Disk> = &subscription;
        let declared = Declaration { id: "/subscriptions/prod/resourcegroups/SHOP/providers/microsoft.compute/disks/OTHER", changes: Vec::new() };
        let survey = disks.survey(&Records::default(), &[declared]).await;
        assert_eq!((survey.resources.len(), survey.absent.len(), survey.failures.len()), (1, 0, 0), "{survey:?}");
        let image = machines::azure::Image::Marketplace { publisher: "Debian".to_owned(), offer: "debian-13".to_owned(), sku: "13-gen2".to_owned(), version: "latest".to_owned() };
        let launch = machines::azure::Launch { image, network_interface: None, private: false, security: None, user: "deploy".to_owned() };
        let network = NetworkAttachment { provider: Provider::Azure, network: "shop".to_owned(), subnet: "web".to_owned(), ip_forwarding: false };
        let server = Server { network: Some(network), ..Server::new("Standard_DS3_v2", launch) };
        let settings = ordered(&subscription, &server).await?.properties.and_then(|settings| Some(base64::decode(settings.pointer("/osProfile/customData")?.as_str()?))).transpose()?;
        assert_listens(settings.as_deref().map(str::from_utf8).transpose()?);
        keep_the_contract(internet, &subscription, &server).await
    })
}

#[test]
fn google_keeps_the_contract() -> Outcome {
    let shelf = Shelf::google(|objects| {
        for (scope, kind) in [("zones/europe-west1-b", "instances"), ("zones/europe-west1-b", "disks"), ("global", "snapshots"), ("global", "images"), ("regions/europe-west1", "addresses")] {
            objects.stock(kind, &format!("compute/v1/projects/shop/{scope}/{kind}/other"), &json!({ "name": "other", "id": "7000" }));
        }
    });
    online(shelf, async |internet| {
        let client = google::Client::connect(google::Credential::ServiceAccount(&google_key("shop")?))?;
        let project = google::Project { client, id: "shop".to_owned(), location: Location { region: None, zone: Some("europe-west1-b".to_owned()) } };
        let network = Some("global/networks/default".to_owned());
        let launch = machines::google::Launch { image: "projects/debian-cloud/global/images/family/debian-13".to_owned(), network, subnetwork: None, external_ip: true, user: "deploy".to_owned() };
        let server = Server::new("e2-small", launch);
        let made = ordered(&project, &server).await?;
        let script = made.metadata.iter().flat_map(|metadata| &metadata.items).find(|item| item.key.as_deref() == Some("startup-script"));
        assert_listens(script.and_then(|script| script.value.as_deref()));
        keep_the_contract(internet, &project, &server).await?;
        let range = SubnetRange { subnet: "projects/shop/regions/europe-west1/subnetworks/web", endpoint: Endpoint::LoadBalancer };
        keeps_the_contract::<Address, _>(internet, &project, async || Ok(()), |()| addresses::Request { family: AddressFamily::Ipv6(Some(range)), machine: None }).await
    })
}

#[test]
fn hostinger_keeps_the_contract() -> Outcome {
    let shelf = Shelf::hostinger(|objects| {
        objects.publish("virtual-machines", &json!({ "state": "stopped" }));
        objects.stock("virtual-machines", "api/vps/v1/virtual-machines/7000", &json!({ "id": 7000 }));
    });
    online(shelf, async |internet| {
        let account = machines::hostinger::Account::new(hostinger::Client::connect("token")?, NonZero::new(521));
        let launch = machines::hostinger::Launch {
            price: "hostingercom-vps-kvm2-usd-1m".to_owned(),
            template: const { NonZero::new(6523).unwrap() },
            payment_method: None,
            post_install_script: NonZero::new(1),
        };
        let server = &Server::new("hostingercom-vps-kvm2", launch.clone());
        let unset = Server::new("hostingercom-vps-kvm2", machines::hostinger::Launch { post_install_script: None, ..launch });
        assert!((&account as &dyn Supplier<Machine>).create(unset.request(), Uuid::new_v4()).await.is_err_and(|refused| refused.is_rejected()), "no script sets the port");
        keeps_the_contract::<Machine, _>(internet, &account, async || Ok(server), |server| server.request()).await
    })
}

#[test]
fn incus_keeps_the_contract() -> Outcome {
    let shelf = Shelf::incus(|objects| {
        objects.stock("instances", "instances/other", &json!({ "name": "other" }));
        objects.stock("custom", "storage-pools/default/volumes/custom/other", &json!({ "name": "other" }));
        ["other", "debian"].into_iter().for_each(|image| objects.stock("images", &format!("images/{image}"), &json!({ "fingerprint": image })));
    });
    online(shelf, async |internet| {
        let client = incus::Client::new(reqwest::Client::new(), Url::parse(&internet.address)?, "default")?;
        let project = incus::Project::new(client, Some("default".to_owned()));
        let launch = machines::incus::Launch { image: "debian".to_owned(), remote: None, network: None, profiles: None, user: "deploy".to_owned() };
        let server = Server { size: Size::Limits { cpus: NonZero::new(2), memory_bytes: None }, ..Server::new("", launch) };
        assert_listens(ordered(&project, &server).await?.native.pointer("/config/cloud-init.user-data").and_then(Value::as_str));
        keep_the_contract(internet, &project, &server).await?;
        let machine = async || bought::<Machine>(&project, server.request(), Uuid::new_v4()).await;
        keeps_the_contract::<InstanceSnapshot, _>(internet, &project, machine, |machine| SnapshotRequest { machine, stateful: false, expires_at: None }).await
    })
}

#[test]
fn a_paid_machine_whose_setup_failed_waits_for_a_person_and_is_no_new_order() -> Outcome {
    let shelf = Shelf::hostinger(|objects| objects.publish("virtual-machines", &json!({ "state": "error" })));
    online(shelf, async |_| {
        let account = &machines::hostinger::Account::new(hostinger::Client::connect("token")?, NonZero::new(521));
        let launch = machines::hostinger::Launch {
            price: "hostingercom-vps-kvm2-usd-1m".to_owned(),
            template: const { NonZero::new(6523).unwrap() },
            payment_method: None,
            post_install_script: NonZero::new(1),
        };
        let (server, owner) = (Server::new("hostingercom-vps-kvm2", launch), Uuid::new_v4());
        let machines: &dyn Supplier<Machine> = account;
        let operation = machines.create(server.request(), owner).await?.operation.ok_or("the purchase names no order")?;
        let progress = machines.status(&operation).await?;
        assert!(matches!(progress, Progress::Awaiting(_)), "{progress:?}");
        let bought = machines.read(Lookup::Owner(owner)).await?.ok_or("the purchase left nothing")?;
        assert_eq!((bought.failure.is_some(), Machine::removal(&bought)), (true, Standing::Differs));
        Ok(())
    })
}

#[test]
fn a_hibernated_machine_is_suspended_and_resumes() -> Outcome {
    const PLACE: &str = "subscriptions/prod/resourcegroups/shop/providers/microsoft.compute/virtualmachines/web";
    let shelf = Shelf::azure(|objects| {
        objects.publish("instanceView", &json!({ "statuses": [{ "code": "PowerState/deallocated" }, { "code": "HibernationState/Hibernated" }] }));
        objects.stock("virtualMachines", PLACE, &json!({ "id": format!("/{PLACE}"), "name": "web", "location": "westus", "properties": { "vmId": "web", "storageProfile": { "osDisk": {} } } }));
    });
    online(shelf, async |_| {
        let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        let subscription = &azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location { region: Some("westus".to_owned()), zone: None } };
        let machines: &dyn Supplier<Machine> = subscription;
        let found = machines.read(Lookup::Id("web")).await?.ok_or("the machine is gone")?;
        assert_eq!((found.observed.power, Machine::compare(&found, &Change::Power(Power::On), Provider::Azure)), (PowerState::Suspended, Standing::Differs));
        Ok(())
    })
}

#[test]
fn an_address_is_assigned_though_another_writer_changes_the_interface_meanwhile() -> Outcome {
    const MACHINE: &str = "subscriptions/prod/resourcegroups/shop/providers/microsoft.compute/virtualmachines/web";
    const INTERFACE: &str = "subscriptions/prod/resourcegroups/shop/providers/microsoft.network/networkinterfaces/web";
    const ADDRESS: &str = "subscriptions/prod/resourcegroups/shop/providers/microsoft.network/publicipaddresses/web";
    const OWNER: Uuid = Uuid::from_u128(7);
    let shelf = Shelf::azure(|objects| {
        let named = |place: &str, properties| json!({ "id": format!("/{place}"), "name": "web", "location": "westus", "etag": "1", "tags": { "owning-request": OWNER }, "properties": properties });
        let configuration = json!({ "id": format!("/{INTERFACE}/ipConfigurations/main"), "properties": { "primary": true, "privateIPAddressVersion": "IPv4", "privateIPAddress": "10.0.0.4" } });
        objects.stock("virtualMachines", MACHINE, &named(MACHINE, json!({ "vmId": "web", "networkProfile": { "networkInterfaces": [{ "id": format!("/{INTERFACE}") }] } })));
        objects.stock("networkInterfaces", INTERFACE, &named(INTERFACE, json!({ "virtualMachine": { "id": format!("/{MACHINE}") }, "ipConfigurations": [configuration] })));
        objects.stock("publicIPAddresses", ADDRESS, &named(ADDRESS, json!({ "resourceGuid": "web", "ipAddress": "203.0.113.7" })));
    });
    online(Contested { shelf, place: INTERFACE, is_met: AtomicBool::new(false) }, async |_| {
        let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        let subscription = &azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location { region: Some("westus".to_owned()), zone: None } };
        let (machines, addresses): (&dyn Supplier<Machine>, &dyn Supplier<Address>) = (subscription, subscription);
        let machine = &machines.read(Lookup::Id("web")).await?.ok_or("the machine is gone")?;
        let held = addresses.read(Lookup::Id("web")).await?.ok_or("the address is gone")?;
        let place = disks::Placement { machine, interface: None };
        addresses.change(&Recorded { identity: held.identity, owner: Some(OWNER), account: None }, &addresses::Change::Assign(place), Uuid::new_v4()).await?;
        let interface = subscription.client.find::<azure::Resource<azure::NetworkInterface>>(&subscription.url(azure::NETWORK_INTERFACES, "web")?).await?.ok_or("the interface is gone")?;
        let assigned = interface.properties.as_ref().and_then(|card| card.ip_configurations.first()?.properties.as_ref()?.public_ip_address.as_ref()?.id.as_deref());
        assert_eq!((assigned.map(str::to_ascii_lowercase), interface.tag("team")), (Some(format!("/{ADDRESS}")), Some("billing")), "the address and what the other writer stated");
        Ok(())
    })
}

#[test]
fn a_google_machine_takes_a_reserved_ipv6_range_for_its_ephemeral_one_and_gives_it_back() -> Outcome {
    let shelf = Shelf::google(|objects| {
        let ephemeral = json!({ "name": "External IPv6", "type": "DIRECT_IPV6", "externalIpv6": "2600:1900:4000:7:0:9:0:0", "externalIpv6PrefixLength": 96 });
        let subnet = "https://www.googleapis.com/compute/v1/projects/shop/regions/europe-west1/subnetworks/web";
        let interface = json!({ "name": "nic0", "fingerprint": "AAAA", "stackType": "IPV4_IPV6", "ipv6AccessConfigs": [ephemeral], "subnetwork": subnet });
        objects.stock("instances", "compute/v1/projects/shop/zones/europe-west1-b/instances/web", &json!({ "name": "web", "id": "7000", "networkInterfaces": [interface] }));
    });
    online(shelf, async |_| {
        let client = google::Client::connect(google::Credential::ServiceAccount(&google_key("shop")?))?;
        let project = &google::Project { client, id: "shop".to_owned(), location: Location { region: None, zone: Some("europe-west1-b".to_owned()) } };
        let (machines, addresses, owner): (&dyn Supplier<Machine>, &dyn Supplier<Address>, _) = (project, project, Uuid::new_v4());
        let machine = &machines.read(Lookup::Id("web")).await?.ok_or("the machine is gone")?;
        let range = bought(addresses, addresses::Request { family: AddressFamily::Ipv6(None), machine: Some(machine) }, owner).await?;
        let recorded = Recorded { identity: range.identity, owner: Some(owner), account: None };
        let place = disks::Placement { machine, interface: None };
        for (change, want) in [(addresses::Change::Assign(place), vec![Some("nic0".to_owned())]), (addresses::Change::Unassign(place), Vec::new())] {
            addresses.change(&recorded, &change, Uuid::new_v4()).await?;
            let held = addresses.require(&recorded).await?.observed.assigned.into_iter().map(|held| held.interface).collect::<Vec<_>>();
            assert_eq!(held, want, "{change:?}");
        }
        Ok(())
    })
}

#[test]
fn a_droplet_boots_with_the_login_its_launch_states() -> Outcome {
    const BOOTED: Answers = Answers(|request| {
        let order = str::from_utf8(request.body()).ok()?.parse::<Value>().ok()?;
        let (_, settings) = order.get("user_data")?.as_str()?.split_once('\n')?;
        let settings = settings.parse::<Value>().ok()?;
        let boots = (settings.pointer("/users/0/name")?.as_str()?, settings.get("disable_root")?.as_bool()?);
        (boots == ("deploy", true)).then(|| json!({ "droplet": { "id": 7 } }))
    });
    online(BOOTED, async |_| {
        let team = &digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned()));
        let server = Server::new("s-1vcpu-1gb", machines::digitalocean::Launch { image: "debian-13-x64".to_owned(), vpc: None, subnet: None, ipv6: false, user: "deploy".to_owned() });
        let machines: &dyn Supplier<Machine> = team;
        assert_eq!(machines.create(server.request(), Uuid::new_v4()).await?.id.as_deref(), Some("7"));
        Ok(())
    })
}
