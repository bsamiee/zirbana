#![cfg(target_os = "linux")]

use core::num::NonZero;

use reqwest::Url;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Declaration, Location, Lookup, Progress, Provider, Records, Resource, Standing, Supplier, azure, digitalocean, google, hostinger, incus};
use zirbana_accounts_tests::{Answers, Internet, Outcome, Shelf, bought, google_key, keeps_the_contract, online};
use zirbana_compute::addresses::{self, Address, AddressFamily};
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
        machines::Request { name: "web", size: &self.size, boot: BootDisk::default(), network: self.network.as_ref(), public_key: "ssh-ed25519 AAAA web", launch: &self.launch }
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
        keep_the_contract(internet, &team, &Server::new("s-1vcpu-1gb", launch)).await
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
        keep_the_contract(internet, &subscription, &Server { network: Some(network), ..Server::new("Standard_DS3_v2", launch) }).await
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
        keep_the_contract(internet, &project, &Server::new("e2-small", launch)).await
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
        let launch = machines::hostinger::Launch { price: "hostingercom-vps-kvm2-usd-1m".to_owned(), template: const { NonZero::new(6523).unwrap() }, payment_method: None, post_install_script: None };
        let server = &Server::new("hostingercom-vps-kvm2", launch);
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
