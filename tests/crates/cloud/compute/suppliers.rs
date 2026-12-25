#![cfg(target_os = "linux")]

use core::num::NonZero;

use reqwest::Url;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Location, Lookup, Observation, Progress, Provider, Resource, Standing, Supplier, azure, digitalocean, google, hostinger, incus};
use zirbana_accounts_tests::{Outcome, Shelf, bought, google_key, keeps_the_contract, online};
use zirbana_compute::addresses::{self, Address, AddressFamily};
use zirbana_compute::disks::{self, Disk, Snapshot};
use zirbana_compute::images::Image;
use zirbana_compute::machines::incus::{InstanceSnapshot, SnapshotRequest};
use zirbana_compute::machines::{self, BootDisk, Change, Launch, Machine, NetworkAttachment, Power, PowerState, Size};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Clone)]
struct Server {
    size: Size,
    launch: Launch,
    network: Option<NetworkAttachment>,
}

impl Server {
    fn new(size: &str, launch: impl Into<Launch>) -> Self { Self { size: Size::Named(size.to_owned()), launch: launch.into(), network: None } }

    fn request(&self) -> machines::Request<'_> {
        machines::Request { name: "web", size: &self.size, boot: BootDisk::default(), network: self.network.as_ref(), public_key: "ssh-ed25519 AAAA web", launch: &self.launch }
    }
}

const DISK: disks::Request<'static> = disks::Request { bytes: NonZero::<u64>::MIN, kind: None, snapshot: None };

const ADDRESS: addresses::Request<'static> = addresses::Request { family: AddressFamily::Ipv4, machine: None };

async fn machine(supplier: &dyn Supplier<Machine>, server: &Server) -> Outcome<Observation<Machine>> { bought(supplier, server.request(), Uuid::new_v4()).await }

async fn volume(supplier: &dyn Supplier<Disk>) -> Outcome<Observation<Disk>> { bought(supplier, DISK, Uuid::new_v4()).await }

async fn nothing() -> Outcome { Ok(()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn digitalocean_keeps_the_contract() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        let place = json!({ "region": { "slug": "fra1" } });
        ["volumes", "reserved_ips"].into_iter().for_each(|kind| objects.publish(kind, &place));
        objects.publish("droplets", &json!({ "status": "off", "region": { "slug": "fra1" } }));
        objects.publish("snapshots", &json!({ "regions": ["fra1"] }));
        objects.stock("droplets", "droplets/7", &json!({ "id": 7 }));
        objects.stock("volumes", "volumes/logs", &json!({ "id": "logs" }));
        objects.stock("snapshots", "snapshots/logs", &json!({ "id": "logs", "resource_type": "volume" }));
        objects.stock("snapshots", "snapshots/web", &json!({ "id": "web", "resource_type": "droplet" }));
        objects.stock("reserved_ips", "reserved_ips/203.0.113.200", &json!({ "ip": "203.0.113.200" }));
    });
    online(shelf, async |internet| {
        let team = &digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned()));
        let server = &Server::new("s-1vcpu-1gb", machines::digitalocean::Launch { image: "debian-13-x64".to_owned(), vpc: None, subnet: None, ipv6: false });
        keeps_the_contract::<Machine, _>(internet, team, async || Ok(server.clone()), Server::request).await?;
        keeps_the_contract::<Disk, _>(internet, team, nothing, |()| DISK).await?;
        keeps_the_contract::<Snapshot, _>(internet, team, async || volume(team).await, |held| held).await?;
        keeps_the_contract::<Image, _>(internet, team, async || machine(team, server).await, |held| held).await?;
        keeps_the_contract::<Address, _>(internet, team, nothing, |()| ADDRESS).await
    })
}

#[test]
fn azure_keeps_the_contract() -> Outcome {
    const COMPUTE: &str = "subscriptions/prod/resourcegroups/shop/providers/microsoft.compute";
    const NETWORK: &str = "subscriptions/prod/resourcegroups/shop/providers/microsoft.network";
    let shelf = Shelf::azure(|objects| {
        objects.publish("instanceView", &json!({ "statuses": [{ "code": "OSState/generalized" }, { "code": "PowerState/deallocated" }] }));
        let other = |place: &str| json!({ "id": format!("/{place}"), "name": "other", "location": "westus", "properties": { "uniqueId": "other", "resourceGuid": "other", "vmId": "other", "storageProfile": { "osDisk": {} } } });
        for (kind, place) in [("virtualMachines", format!("{COMPUTE}/virtualmachines/other")), ("disks", format!("{COMPUTE}/disks/other")), ("snapshots", format!("{COMPUTE}/snapshots/other")), ("images", format!("{COMPUTE}/images/other")), ("publicIPAddresses", format!("{NETWORK}/publicipaddresses/other"))] {
            objects.stock(kind, &place, &other(&place));
        }
    });
    online(shelf, async |internet| {
        let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        let subscription = &azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location { region: Some("westus".to_owned()), zone: None } };
        let image = machines::azure::Image::Marketplace { publisher: "Debian".to_owned(), offer: "debian-13".to_owned(), sku: "13-gen2".to_owned(), version: "latest".to_owned() };
        let launch = machines::azure::Launch { image, network_interface: None, private: false, security: None, user: "deploy".to_owned() };
        let network = NetworkAttachment { provider: Provider::Azure, network: "shop".to_owned(), subnet: "web".to_owned(), ip_forwarding: false };
        let server = &Server { network: Some(network), ..Server::new("Standard_DS3_v2", launch) };
        keeps_the_contract::<Machine, _>(internet, subscription, async || Ok(server.clone()), Server::request).await?;
        keeps_the_contract::<Disk, _>(internet, subscription, nothing, |()| DISK).await?;
        keeps_the_contract::<Snapshot, _>(internet, subscription, async || volume(subscription).await, |held| held).await?;
        keeps_the_contract::<Image, _>(internet, subscription, async || machine(subscription, server).await, |held| held).await?;
        keeps_the_contract::<Address, _>(internet, subscription, nothing, |()| ADDRESS).await
    })
}

#[test]
fn google_keeps_the_contract() -> Outcome {
    const PROJECT: &str = "compute/v1/projects/shop";
    let shelf = Shelf::google(|objects| {
        for (kind, place) in [("instances", "zones/europe-west1-b/instances"), ("disks", "zones/europe-west1-b/disks"), ("snapshots", "global/snapshots"), ("images", "global/images"), ("addresses", "regions/europe-west1/addresses")] {
            let scope = json!({ "zone": "zones/europe-west1-b", "region": "regions/europe-west1", "machineType": "machineTypes/e2-small" });
            let known = scope.as_object().into_iter().flatten().filter(|(field, _)| match field.as_str() { "zone" => place.starts_with("zones"), "region" => place.starts_with("regions"), _ => kind == "instances" });
            let stated = known.map(|(field, value)| (field.clone(), value.clone())).chain([("name".to_owned(), json!("other")), ("id".to_owned(), json!("7000"))]).collect();
            objects.stock(kind, &format!("{PROJECT}/{place}/other"), &stated);
        }
    });
    online(shelf, async |internet| {
        let client = google::Client::connect(google::Credential::ServiceAccount(&google_key("shop")?))?;
        let project = &google::Project { client, id: "shop".to_owned(), location: Location { region: None, zone: Some("europe-west1-b".to_owned()) } };
        let launch = machines::google::Launch { image: "projects/debian-cloud/global/images/family/debian-13".to_owned(), network: Some("global/networks/default".to_owned()), subnetwork: None, external_ip: true, user: "deploy".to_owned() };
        let server = &Server::new("e2-small", launch);
        keeps_the_contract::<Machine, _>(internet, project, async || Ok(server.clone()), Server::request).await?;
        keeps_the_contract::<Disk, _>(internet, project, nothing, |()| DISK).await?;
        keeps_the_contract::<Snapshot, _>(internet, project, async || volume(project).await, |held| held).await?;
        keeps_the_contract::<Image, _>(internet, project, async || machine(project, server).await, |held| held).await?;
        keeps_the_contract::<Address, _>(internet, project, nothing, |()| ADDRESS).await
    })
}

#[test]
fn hostinger_keeps_the_contract() -> Outcome {
    let shelf = Shelf::hostinger(|objects| {
        objects.publish("virtual-machines", &json!({ "state": "stopped" }));
        objects.stock("virtual-machines", "api/vps/v1/virtual-machines/7000", &json!({ "id": 7000 }));
    });
    online(shelf, async |internet| {
        let account = &machines::hostinger::Account::new(hostinger::Client::connect("token")?, NonZero::new(521));
        let launch = machines::hostinger::Launch { price: "hostingercom-vps-kvm2-usd-1m".to_owned(), template: const { NonZero::new(6523).unwrap() }, payment_method: None, post_install_script: None };
        let server = &Server::new("hostingercom-vps-kvm2", launch);
        keeps_the_contract::<Machine, _>(internet, account, async || Ok(server.clone()), Server::request).await
    })
}

#[test]
fn incus_keeps_the_contract() -> Outcome {
    let shelf = Shelf::incus(|objects| {
        objects.stock("instances", "instances/other", &json!({ "name": "other" }));
        objects.stock("custom", "storage-pools/default/volumes/custom/other", &json!({ "name": "other" }));
        objects.stock("images", "images/other", &json!({ "fingerprint": "other" }));
        objects.stock("images", "images/debian", &json!({ "fingerprint": "debian" }));
    });
    online(shelf, async |internet| {
        let client = incus::Client::new(reqwest::Client::new(), Url::parse(&internet.address)?, "default")?;
        let project = &incus::Project::new(client, Some("default".to_owned()));
        let launch = machines::incus::Launch { image: "debian".to_owned(), remote: None, network: None, profiles: None, user: "deploy".to_owned() };
        let server = &Server { size: Size::Limits { cpus: NonZero::new(2), memory_bytes: None }, ..Server::new("", launch) };
        keeps_the_contract::<Machine, _>(internet, project, async || Ok(server.clone()), Server::request).await?;
        keeps_the_contract::<Disk, _>(internet, project, nothing, |()| DISK).await?;
        keeps_the_contract::<Snapshot, _>(internet, project, async || volume(project).await, |held| held).await?;
        keeps_the_contract::<Image, _>(internet, project, async || machine(project, server).await, |held| held).await?;
        keeps_the_contract::<InstanceSnapshot, _>(internet, project, async || machine(project, server).await, |machine| SnapshotRequest { machine, stateful: false, expires_at: None }).await
    })
}

#[test]
fn a_paid_machine_whose_setup_failed_waits_for_a_person_and_is_no_new_order() -> Outcome {
    let shelf = Shelf::hostinger(|objects| objects.publish("virtual-machines", &json!({ "state": "error" })));
    online(shelf, async |_| {
        let account = &machines::hostinger::Account::new(hostinger::Client::connect("token")?, NonZero::new(521));
        let launch = machines::hostinger::Launch { price: "hostingercom-vps-kvm2-usd-1m".to_owned(), template: const { NonZero::new(6523).unwrap() }, payment_method: None, post_install_script: None };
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
