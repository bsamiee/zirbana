use core::sync::atomic::{AtomicBool, Ordering};
use core::{net::IpAddr, num::NonZero, time::Duration};
use std::path::Path;

use async_trait::async_trait;
use azure_core::base64;
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream, stream::BoxStream};
use reqwest::{Method, StatusCode, Url};
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{
    Company, Declaration, Kind, Location, Lookup, Natives, ObjectReference, Observation, Operation, Owner, Progress, Provider, ProviderError, Records, Resource, Scope, Submission, Supplier,
    SyncStatus, azure, digitalocean, google, hostinger, http, incus,
};
use zirbana_accounts_tests::{Answers, Bytes, Cloud, Internet, Outcome, Reply, Request, Shelf, bought, census, converges, google_key, keeps_the_contract, online, reply};
use zirbana_compute::addresses::{self, Address, AddressFamily, Endpoint, SubnetRange};
use zirbana_compute::disks::{self, Attachment, Disk, GuestDevice, Image, Placement, Snapshot};
use zirbana_compute::hardware::Hardware;
use zirbana_compute::inventory::{Compute, Suppliers};
use zirbana_compute::machines::incus::{InstanceSnapshot, SnapshotRequest};
use zirbana_compute::machines::{self, BootDisk, Change, Launch, Machine, NetworkAttachment, Power, PowerState, Size};

// --- [FIXTURES] ------------------------------------------------------------------------

struct Server {
    size: Size,
    launch: Box<dyn Launch>,
    network: Option<NetworkAttachment>,
}

impl Server {
    fn new(size: &str, launch: impl Launch) -> Self { Self { size: Size::Named(size.to_owned()), launch: Box::new(launch), network: None } }

    fn request(&self) -> machines::Request<'_> {
        machines::Request {
            name: "web",
            size: &self.size,
            boot: BootDisk::default(),
            network: self.network.as_ref(),
            public_key: "ssh-ed25519 AAAA web",
            port: NonZero::new(2222),
            launch: self.launch.as_ref(),
        }
    }
}

fn vps(post_install_script: Option<NonZero<u64>>) -> Outcome<(machines::hostinger::Account, Server)> {
    let (price, template) = ("hostingercom-vps-kvm2-usd-1m".to_owned(), const { NonZero::new(6523).unwrap() });
    let server = Server::new("hostingercom-vps-kvm2", machines::hostinger::Launch { price, template, payment_method: None, post_install_script });
    Ok((machines::hostinger::Account::new(hostinger::Client::connect("token")?, NonZero::new(521)), server))
}

const DISK: disks::Request<'static> = disks::Request { bytes: NonZero::<u64>::MIN, kind: None, snapshot: None };
const ADDRESS: addresses::Request<'static> = addresses::Request { family: AddressFamily::Ipv4, machine: None };

async fn keep_the_contract(internet: &Internet, compute: &dyn Compute, server: &Server) -> Outcome {
    let Suppliers { machines, disks, snapshots, images, addresses } = compute.suppliers();
    let ((disks, snapshots), images) = disks.zip(snapshots).zip(images).ok_or("the account supplies machines alone")?;
    keeps_the_contract::<Machine, _>(internet, machines, async || Ok(server), |server| server.request()).await?;
    keeps_the_contract::<Disk, _>(internet, disks, async || Ok(()), |()| DISK).await?;
    keeps_the_contract::<Snapshot, _>(internet, snapshots, async || bought(disks, DISK, Uuid::new_v4()).await, |held| held).await?;
    keeps_the_contract::<Image, _>(internet, images, async || bought(machines, server.request(), Uuid::new_v4()).await, |held| held).await?;
    let Some(addresses) = addresses else {
        assert_eq!(compute.provider(), Provider::Incus, "the account supplies no addresses");
        return Ok(());
    };
    keeps_the_contract::<Address, _>(internet, addresses, async || Ok(()), |()| ADDRESS).await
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
fn assert_configures_ssh_port(settings: Option<&str>) { assert!(settings.is_some_and(|settings| settings.contains("2222")), "the first boot reads the port of the order: {settings:?}") }

#[derive(Debug)]
struct Contested {
    shelf: Shelf,
    place: &'static str,
    rival: &'static str,
    is_met: AtomicBool,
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

#[derive(Debug)]
struct Denying {
    shelf: Shelf,
    is_denied: fn(&Request<Bytes>) -> bool,
}

#[async_trait]
impl Cloud for Denying {
    async fn answer(&self, request: Request<Bytes>) -> Reply { if (self.is_denied)(&request) { reply(StatusCode::FORBIDDEN, "{}") } else { self.shelf.answer(request).await } }

    async fn reset(&self) -> Outcome { self.shelf.reset().await }
}

fn europe_west(key: &str) -> Outcome<google::Project> {
    let client = google::Client::connect(google::Credential::ServiceAccount(key))?;
    Ok(google::Project { client, id: "shop".to_owned(), location: Location { region: None, zone: Some("europe-west1-b".to_owned()) } })
}

fn addressed_instance() -> Shelf {
    Shelf::google(|objects| {
        let ephemeral = json!({ "name": "External IPv6", "type": "DIRECT_IPV6", "externalIpv6": "2600:1900:4000:7:0:9:0:0", "externalIpv6PrefixLength": 96 });
        let subnet = "https://www.googleapis.com/compute/v1/projects/shop/regions/europe-west1/subnetworks/web";
        let interface = json!({ "name": "nic0", "fingerprint": "AAAA", "stackType": "IPV4_IPV6", "ipv6AccessConfigs": [ephemeral], "subnetwork": subnet });
        objects.stock("instances", "compute/v1/projects/shop/zones/europe-west1-b/instances/web", &json!({ "name": "web", "id": "7000", "networkInterfaces": [interface] }));
    })
}

async fn reserved_range(project: &google::Project) -> Outcome<(Observation<Machine>, ObjectReference)> {
    let machine = Supplier::<Machine>::find(project, Lookup::Id("web")).await?.ok_or("the machine is gone")?;
    let owner = Uuid::new_v4();
    let range = bought::<Address>(project, addresses::Request { family: AddressFamily::Ipv6(None), machine: Some(&machine) }, owner).await?;
    Ok((machine, ObjectReference { identity: range.identity, owner: Some(owner), account: None, scope: None }))
}

const HARBOR: Provider = Provider::Other(&Company { name: "Harbor", ignores_case: true });

#[derive(Debug, derive_more::Display)]
enum HarborError {
    Missing,
    Invalid,
    #[display("busy for {_0} seconds")]
    Busy(u64),
    Disconnected,
    LostReply,
}

impl core::error::Error for HarborError {}

impl HarborError {
    fn report(self) -> ProviderError {
        use zirbana_accounts::Answer;

        let answer = match self {
            Self::Missing => Answer { status: Some(StatusCode::NOT_FOUND), .. },
            Self::Invalid => Answer { status: Some(StatusCode::BAD_REQUEST), .. },
            Self::Busy(seconds) => Answer { status: Some(StatusCode::TOO_MANY_REQUESTS), after: Some(Duration::from_secs(seconds)), .. },
            Self::Disconnected => Answer { is_unsent: true, .. },
            Self::LostReply => Answer::default(),
        };
        answer.error(HARBOR, "reserve a berth", self)
    }
}

#[derive(Debug)]
struct Harbor(http::Client);

#[derive(Debug, PartialEq, Eq)]
struct Berth {
    pier: u32,
}

#[derive(Debug, Deserialize)]
struct Moored {
    name: String,
    uid: u64,
    owner: Option<Owner>,
    size: Option<String>,
    power: Option<PowerState>,
    bytes: Option<u64>,
    ip: Option<IpAddr>,
    machine: Option<String>,
}

impl Moored {
    fn observed<T>(self, observed: T) -> Observation<T> { Observation::new(self.name, self.uid.to_string(), self.owner, true, observed) }

    fn attached(&self) -> Vec<Attachment> { self.machine.iter().map(|machine| Attachment { machine: machine.clone(), .. }).collect() }
}

impl Harbor {
    async fn order(&self, kind: &str, owner: Uuid, stated: Value) -> Result<Submission, ProviderError> {
        let name = Owner::name("harbor", owner);
        self.0.submit(Method::PUT, [kind, &name], Some(&stated)).await.map(|()| Submission::new(name, None))
    }

    async fn change(&self, kind: &str, name: &str, stated: Value) -> Result<Option<Operation>, ProviderError> {
        self.0.submit(Method::PATCH, [kind, name], Some(&stated)).await.map(|()| Some(Operation::new(HARBOR, name.into())))
    }
}

#[async_trait]
impl Scope for Harbor {
    fn provider(&self) -> Provider { HARBOR }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some("quay".to_owned())) }

    async fn progress(&self, receipt: &zirbana_accounts::OperationReceipt) -> Result<Progress, ProviderError> { receipt.decode::<String>(HARBOR).map(|_| Progress::Finished) }
}

#[async_trait]
impl Natives<Moored> for Harbor {
    type Endpoint = &'static str;

    fn rows(&self, kind: &'static str, _: Option<Lookup<'_>>) -> BoxStream<'_, Result<Moored, ProviderError>> {
        stream::once(self.0.get::<Vec<Moored>>([kind], &[])).map_ok(|rows| stream::iter(rows).map(Ok)).try_flatten().boxed()
    }

    async fn fetch(&self, kind: &'static str, id: &str) -> Result<Option<Moored>, ProviderError> { self.0.find([kind, id]).await }

    async fn tag<T: Sync>(&self, kind: &'static str, found: &Observation<T>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.change(kind, &found.identity.id, json!({ "owner": owner })).await
    }

    async fn erase<T: Sync>(&self, kind: &'static str, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.0.delete([kind, &found.identity.id]).await.map(|()| None) }
}

#[async_trait]
impl Kind<Harbor> for Machine {
    type Native = Moored;

    const ENDPOINT: &'static str = "machines";

    async fn observe(_: &Harbor, native: Moored) -> Result<Observation<Self>, ProviderError> {
        let (power, size) = (native.power.unwrap_or(PowerState::Unknown), native.size.clone());
        Ok(native.observed(Self { state: power.to_string(), power, size, hardware: Hardware::default(), .. }))
    }

    async fn create(harbor: &Harbor, request: machines::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let Berth { pier } = request.launch::<Berth>(HARBOR)?;
        harbor.order("machines", owner, json!({ "owner": owner, "size": request.size.name(HARBOR)?, "pier": pier, "setup": request.user_data("deploy") })).await
    }

    async fn apply(harbor: &Harbor, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let stated = match change {
            Change::Power(Power::On) => json!({ "power": PowerState::Running }),
            Change::Power(Power::Off | Power::Cut) => json!({ "power": PowerState::Stopped }),
            Change::Resize(size) => json!({ "size": size.name(HARBOR)? }),
            Change::Retain(_) => return Err(HARBOR.refuse(&found.identity.id, "it keeps every disk")),
        };
        harbor.change("machines", &found.identity.id, stated).await
    }
}

#[async_trait]
impl Kind<Harbor> for Disk {
    type Native = Moored;

    const ENDPOINT: &'static str = "disks";

    async fn observe(_: &Harbor, native: Moored) -> Result<Observation<Self>, ProviderError> {
        let device = GuestDevice { links: vec![Path::new("/dev/disk/by-id").join(&native.name)], .. };
        let attached = native.attached().into_iter().map(|held| Attachment { device: Some(device.clone()), ..held }).collect();
        let observed = Self { bytes: native.bytes, kind: None, attached, .. };
        Ok(native.observed(observed))
    }

    async fn create(harbor: &Harbor, request: disks::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        harbor.order("disks", owner, json!({ "owner": owner, "bytes": request.bytes })).await
    }

    async fn apply(harbor: &Harbor, found: &Observation<Self>, change: &disks::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let stated = match change {
            disks::Change::Grow(bytes) => json!({ "bytes": bytes }),
            disks::Change::Attach(place) => json!({ "machine": place.machine.identity.id }),
            disks::Change::Detach(_) => json!({ "machine": null }),
        };
        harbor.change("disks", &found.identity.id, stated).await
    }
}

#[async_trait]
impl Kind<Harbor> for Address {
    type Native = Moored;

    const ENDPOINT: &'static str = "addresses";
    const MARKS: bool = false;

    fn id(_: &Harbor, _: &addresses::Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(Owner::name("harbor", owner))) }

    fn capabilities() -> addresses::Capabilities { addresses::Capabilities { moves_directly: true } }

    async fn observe(_: &Harbor, native: Moored) -> Result<Observation<Self>, ProviderError> {
        let observed = Self { ip: native.ip, assigned: native.attached(), .. };
        Ok(native.observed(observed))
    }

    async fn create(harbor: &Harbor, _: addresses::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { harbor.order("addresses", owner, json!({})).await }

    async fn apply(harbor: &Harbor, found: &Observation<Self>, change: &addresses::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let stated = match change {
            addresses::Change::Assign(place) | addresses::Change::Move { to: place, .. } => json!({ "machine": place.machine.identity.id }),
            addresses::Change::Unassign(_) => json!({ "machine": null }),
        };
        harbor.change("addresses", &found.identity.id, stated).await
    }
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
        assert_configures_ssh_port(ordered(&team, &server).await?.pointer("/user_data").and_then(Value::as_str));
        keep_the_contract(internet, &team, &server).await
    })
}

#[test]
fn an_object_has_one_owner_and_leaves_the_marks_of_all_others_alone() -> Outcome {
    const FORMER: Uuid = Uuid::from_u128(7);
    const NEXT: Uuid = Uuid::from_u128(8);
    let shelf = Shelf::digitalocean(|objects| {
        let marked = [("data", vec![FORMER]), ("logs", vec![FORMER]), ("archive", vec![NEXT, FORMER])];
        marked.into_iter().for_each(|(id, owners)| {
            let tags = owners.into_iter().map(digitalocean::owner_tag).collect::<Vec<_>>();
            objects.stock("volumes", &format!("volumes/{id}"), &json!({ "id": id, "region": { "slug": "fra1" }, "tags": tags }));
        });
    });
    online(shelf, async |_| {
        let team = digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned()));
        let disks: &dyn Supplier<Disk> = &team;
        let volume = async |id: &str| Outcome::Ok(disks.read(Lookup::Id(id)).await?.ok_or("the volume is gone")?);
        let held = async |id: &str| Outcome::Ok(ObjectReference { identity: volume(id).await?.identity, owner: Some(NEXT), account: None, scope: None });
        disks.adopt(&held("data").await?, Some(FORMER)).await?;
        disks.release(&held("archive").await?).await?;
        let owners = [volume("data").await?, volume("logs").await?, volume("archive").await?].map(|volume| volume.owning_request());
        assert_eq!(owners, [Some(NEXT), Some(FORMER), None], "one taken over, one of the former owner, and one given up after its takeover was interrupted");
        Ok(())
    })
}

#[test]
fn a_volume_copied_from_a_snapshot_gets_the_ordered_size_after_any_lost_reply() -> Outcome {
    const ORDERED: NonZero<u64> = const { NonZero::new(20 << 30).unwrap() };
    let shelf = Shelf::digitalocean(|objects| {
        objects.stock("snapshots", "snapshots/daily", &json!({ "id": "daily", "resource_type": "volume", "regions": ["fra1"], "min_disk_size": 10 }));
    });
    online(shelf, async |internet| {
        let team = digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned()));
        let (disks, snapshots): (&dyn Supplier<Disk>, &dyn Supplier<Snapshot>) = (&team, &team);
        let stage = async || {
            let snapshot = snapshots.read(Lookup::Id("daily")).await?.ok_or("the snapshot is gone")?;
            Outcome::Ok((ObjectReference { identity: snapshot.identity, owner: None, account: None, scope: None }, Uuid::new_v4()))
        };
        let run = async |(snapshot, owner): &(ObjectReference, Uuid)| {
            let request = disks::Request { bytes: ORDERED, snapshot: Some(snapshot), ..DISK };
            let ordered = OptionFuture::from(disks.recover(&request, *owner).await?.is_none().then(|| disks.create(request, *owner))).await;
            ordered.transpose()?;
            Outcome::Ok(())
        };
        converges(internet, stage, run, async |_| Ok(census(disks).await?.into_iter().map(|disk| disk.observed.bytes).collect::<Vec<_>>())).await?;
        assert_eq!(census(disks).await?.into_iter().map(|disk| disk.observed.bytes).collect::<Vec<_>>(), [Some(ORDERED.get())]);
        Ok(())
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
        let declared = Declaration::new("/subscriptions/prod/resourcegroups/SHOP/providers/microsoft.compute/disks/OTHER", []);
        let survey = disks.survey(&Records::default(), &[declared]).await;
        assert_eq!((survey.resources.len(), survey.absent.len(), survey.failures.len()), (1, 0, 0), "{survey:?}");
        let image = machines::azure::Image::Marketplace { publisher: "Debian".to_owned(), offer: "debian-13".to_owned(), sku: "13-gen2".to_owned(), version: "latest".to_owned() };
        let launch = machines::azure::Launch { image, network_interface: None, private: false, security: None, user: "deploy".to_owned() };
        let network = NetworkAttachment { provider: Provider::Azure, network: "shop".to_owned(), subnet: "web".to_owned(), ip_forwarding: false };
        let server = Server { network: Some(network), ..Server::new("Standard_DS3_v2", launch) };
        let settings = ordered(&subscription, &server).await?.properties.and_then(|settings| Some(base64::decode(settings.pointer("/osProfile/customData")?.as_str()?))).transpose()?;
        assert_configures_ssh_port(settings.as_deref().map(str::from_utf8).transpose()?);
        keep_the_contract(internet, &subscription, &server).await
    })
}

#[test]
fn google_keeps_the_contract() -> Outcome {
    let shelf = Shelf::google(|objects| {
        objects.stock("projects", "compute/v1/projects/shop", &json!({ "name": "shop" }));
        for (scope, kind) in [("zones/europe-west1-b", "instances"), ("zones/europe-west1-b", "disks"), ("global", "snapshots"), ("global", "images"), ("regions/europe-west1", "addresses")] {
            objects.stock(kind, &format!("compute/v1/projects/shop/{scope}/{kind}/other"), &json!({ "name": "other", "id": "7000" }));
        }
    });
    online(shelf, async |internet| {
        let project = europe_west(&google_key("shop")?)?;
        let network = Some("global/networks/default".to_owned());
        let launch = machines::google::Launch { image: "projects/debian-cloud/global/images/family/debian-13".to_owned(), network, subnetwork: None, external_ip: true, user: "deploy".to_owned() };
        let server = Server::new("e2-small", launch);
        let made = ordered(&project, &server).await?;
        let script = made.metadata.iter().flat_map(|metadata| &metadata.items).find(|item| item.key.as_deref() == Some("startup-script"));
        assert_configures_ssh_port(script.and_then(|script| script.value.as_deref()));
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
        let ((account, server), (_, unset)) = (&vps(NonZero::new(1))?, vps(None)?);
        assert!((account as &dyn Supplier<Machine>).create(unset.request(), Uuid::new_v4()).await.is_err_and(|refused| refused.is_rejected()), "no script sets the port");
        keeps_the_contract::<Machine, _>(internet, account, async || Ok(server), |server| server.request()).await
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
        assert_configures_ssh_port(ordered(&project, &server).await?.native.pointer("/config/cloud-init.user-data").and_then(Value::as_str));
        keep_the_contract(internet, &project, &server).await?;
        let machine = async || bought::<Machine>(&project, server.request(), Uuid::new_v4()).await;
        keeps_the_contract::<InstanceSnapshot, _>(internet, &project, machine, |machine| SnapshotRequest { machine, stateful: false, expires_at: None }).await
    })
}

#[tokio::test]
async fn an_external_sdk_reports_missing_objects_refusals_and_lost_replies() -> Outcome {
    assert_eq!(zirbana_accounts::present::<()>(Err(HarborError::Missing.report()))?, None);
    assert!(HarborError::Invalid.report().mutation().is_rejected());
    assert!(HarborError::Disconnected.report().mutation().is_rejected());
    assert!(!HarborError::LostReply.report().mutation().is_rejected());
    let busy = HarborError::Busy(7).report().mutation();
    assert_eq!((busy.status(), busy.retry_after()), (Some(StatusCode::TOO_MANY_REQUESTS), Some(Duration::from_secs(7))));
    let host = "api.harbor.example";
    zirbana_accounts::fail_fast(async {
        assert!(http::reachability(host).is_none());
        let failure = http::record_unreachable(HARBOR, host, HarborError::Disconnected.report());
        assert!(failure.is_rejected());
        assert!(matches!(http::reachability(host), Some(Err(ProviderError::Unreachable { provider, .. })) if provider == HARBOR));
        http::record_reachable(host);
        assert!(matches!(http::reachability(host), Some(Ok(()))));
    })
    .await;
    Ok(())
}

#[test]
fn a_company_these_packages_do_not_name_keeps_the_contract_and_takes_every_change() -> Outcome {
    let shelf = Shelf::harbor(|objects| ["machines", "disks", "addresses"].into_iter().for_each(|kind| objects.stock(kind, &format!("{kind}/other"), &json!({ "name": "other" }))));
    online(shelf, async |internet| {
        let harbor = &Harbor(http::Client::new(HARBOR, reqwest::Client::new(), Url::parse(&internet.address)?)?);
        let (machines, disks, addresses): (&dyn Supplier<Machine>, &dyn Supplier<Disk>, &dyn Supplier<Address>) = (harbor, harbor, harbor);
        let server = &Server::new("small", Berth { pier: 4 });
        keeps_the_contract(internet, machines, async || Ok(server), |server| server.request()).await?;
        keeps_the_contract(internet, disks, async || Ok(()), |()| DISK).await?;
        keeps_the_contract(internet, addresses, async || Ok(()), |()| ADDRESS).await?;
        internet.reset().await?;
        let refused = machines.create(Server::new("small", "pier 4").request(), Uuid::new_v4()).await;
        assert!(refused.as_ref().is_err_and(ProviderError::is_rejected) && internet.written() == 0, "launch settings of another company answered {refused:?}");
        let (owner, large) = (Uuid::new_v4(), Size::Named("large".to_owned()));
        let (web, next) = (bought(machines, server.request(), owner).await?, bought(machines, server.request(), Uuid::new_v4()).await?);
        assert_eq!(machines.adoption(&web, owner, Some(owner)), SyncStatus::Synced, "recovering a lost record must not mark the same machine twice");
        let [at_web, at_next] = [&web, &next].map(|machine| Placement { machine, interface: None });
        let ordered = [web.identity.clone(), bought(disks, DISK, owner).await?.identity, bought(addresses, ADDRESS, owner).await?.identity];
        let [machine, disk, address] = ordered.map(|identity| ObjectReference { identity, owner: Some(owner), account: None, scope: None });
        for change in [Change::Resize(&large), Change::Power(Power::On)] {
            machines.change(&machine, &change, owner).await?;
        }
        disks.change(&disk, &disks::Change::Attach(at_web), owner).await?;
        for change in [addresses::Change::Assign(at_web), addresses::Change::Move { from: &web.identity.id.to_uppercase(), to: at_next }] {
            addresses.change(&address, &change, owner).await?;
        }
        let device = GuestDevice { links: vec![Path::new("/dev/disk/by-id").join(&disk.identity.id)], .. };
        let (machine, disk, address) = (machines.require(&machine).await?.observed, disks.require(&disk).await?.observed, addresses.require(&address).await?.observed);
        let at = |held: &[Attachment]| held.iter().map(|held| held.machine.clone()).collect::<Vec<_>>();
        assert_eq!((machine.size.as_deref(), machine.power), (Some("large"), PowerState::Running));
        assert_eq!([at(&disk.attached), at(&address.assigned)], [[web.identity.id.clone()], [next.identity.id.clone()]]);
        assert_eq!(disk.attached.first().and_then(|held| held.device.as_ref()), Some(&device), "a guest finds a disk of a company these packages do not name");
        let survey = disks.survey(&Records::default(), &[Declaration::new("OTHER", [])]).await;
        assert_eq!((survey.resources.len(), survey.absent.len(), survey.failures.len()), (2, 0, 0), "{survey:?}");
        Ok(())
    })
}

#[test]
fn pending_disk_retention_has_no_difference_when_no_disks_are_attached() {
    let machine = Machine { state: "stopped".to_owned(), power: PowerState::Stopped, size: Some("small".to_owned()), hardware: Hardware::default(), .. };
    let found = Observation::new("web", "1", None, false, machine);
    let keep = machines::DiskRetention::Retain;
    let change = Change::Retain(machines::DiskDisposition { boot: keep, data: keep });
    let plan = Machine::compare(&found, &change, HARBOR, machines::Capabilities::default());
    assert_eq!((plan.status(), plan.differences), (SyncStatus::Progressing, Vec::new()), "no disks are attached");
}

#[test]
fn a_paid_machine_whose_setup_failed_waits_for_a_person_and_is_no_new_order() -> Outcome {
    let shelf = Shelf::hostinger(|objects| objects.publish("virtual-machines", &json!({ "state": "error" })));
    online(shelf, async |_| {
        let ((account, server), owner) = (&vps(NonZero::new(1))?, Uuid::new_v4());
        let machines: &dyn Supplier<Machine> = account;
        let operation = machines.create(server.request(), owner).await?.operation.ok_or("the purchase names no order")?;
        let progress = machines.status(&operation).await?;
        assert!(matches!(progress, Progress::Awaiting(_)), "{progress:?}");
        let bought = machines.read(Lookup::Owner(owner)).await?.ok_or("the purchase left nothing")?;
        assert_eq!((bought.failure.is_some(), Machine::removal(&bought)), (true, SyncStatus::OutOfSync));
        Ok(())
    })
}

#[rstest]
#[case::by_itself(Power::Off)]
#[case::without_waiting_for_the_guest(Power::Cut)]
fn an_azure_machine_that_is_turned_off_is_given_back_in_one_change(#[case] power: Power) -> Outcome {
    const PLACE: &str = "subscriptions/prod/resourcegroups/shop/providers/microsoft.compute/virtualmachines/web";
    let shelf = Shelf::azure(|objects| {
        let owned = json!({ "id": format!("/{PLACE}"), "name": "web", "location": "westus", "tags": { "owning-request": Uuid::from_u128(7) }, "properties": { "vmId": "web" } });
        objects.stock("virtualMachines", PLACE, &owned);
    });
    online(shelf, async |_| {
        let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        let subscription = &azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location { region: Some("westus".to_owned()), zone: None } };
        let machines: &dyn Supplier<Machine> = subscription;
        let found = machines.read(Lookup::Id("web")).await?.ok_or("the machine is gone")?;
        let held = ObjectReference { identity: found.identity, owner: Some(Uuid::from_u128(7)), account: None, scope: None };
        let settled = machines.settle(&held, &Change::Power(power), Uuid::new_v4(), Duration::from_mins(10)).await?;
        assert_eq!((found.observed.power, settled.observed.power), (PowerState::Running, PowerState::Stopped));
        Ok(())
    })
}

#[test]
fn a_vps_is_listed_and_removed_while_the_catalog_of_its_supplier_does_not_answer() -> Outcome {
    let shelf = Shelf::hostinger(|objects| objects.stock("virtual-machines", "api/vps/v1/virtual-machines/7000", &json!({ "id": 7000 })));
    online(Denying { shelf, is_denied: |request| request.uri().path().ends_with("/catalog") }, async |_| {
        let account = &vps(None)?.0;
        let listed = <Machine as Kind<machines::hostinger::Account>>::discover(account, None).filter_map(async |row| row.ok()).map(|machine| machine.identity).collect::<Vec<_>>().await;
        let machines: &dyn Supplier<Machine> = account;
        let found = machines.read(Lookup::Id("7000")).await?.ok_or("the VPS is gone")?;
        assert_eq!(listed, core::slice::from_ref(&found.identity), "the listing holds the VPS");
        let ending = machines.remove(&ObjectReference { identity: found.identity, owner: Some(Uuid::new_v4()), account: None, scope: None }, Uuid::new_v4()).await?;
        assert_eq!(machines.status(&ending.operation.ok_or("the removal names no subscription")?).await?, Progress::Finished);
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
        assert_eq!((found.observed.power, machines.compare(&found, &Change::Power(Power::On)).status()), (PowerState::Suspended, SyncStatus::OutOfSync));
        Ok(())
    })
}

#[test]
fn only_a_local_nvme_disk_of_azure_holds_data_that_a_stop_erases() -> Outcome {
    const SIZES: [(&str, &str, &str, bool); 3] = [("plain", "0", "0", false), ("temporary", "102400", "0", false), ("nvme", "0", "1831420", true)];
    let shelf = Shelf::azure(|objects| {
        for (size, temporary, nvme, _) in SIZES {
            let place = format!("subscriptions/prod/resourcegroups/shop/providers/microsoft.compute/virtualmachines/{size}");
            let properties = json!({ "vmId": size, "hardwareProfile": { "vmSize": size }, "storageProfile": { "osDisk": {} } });
            objects.stock("virtualMachines", &place, &json!({ "id": format!("/{place}"), "name": size, "location": "westus", "properties": properties }));
            let capabilities = [("MaxResourceVolumeMB", temporary), ("NvmeDiskSizeInMiB", nvme)].map(|(name, value)| json!({ "name": name, "value": value }));
            let sku = json!({ "name": size, "resourceType": "virtualMachines", "capabilities": capabilities });
            objects.stock("skus", &format!("subscriptions/prod/providers/microsoft.compute/skus/{size}"), &sku);
        }
    });
    online(shelf, async |_| {
        let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        let subscription = &azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location { region: Some("westus".to_owned()), zone: None } };
        let machines: &dyn Supplier<Machine> = subscription;
        for (size, _, _, want) in SIZES {
            let found = machines.read(Lookup::Id(size)).await?.ok_or("the machine is gone")?;
            assert_eq!(found.observed.ephemeral_data, want, "{size}: {}", found.observed);
        }
        Ok(())
    })
}

#[rstest]
#[case::adds_a_tag(r#"{ "etag": "2", "tags": { "team": "billing" } }"#, true)]
#[case::takes_it_over(r#"{ "etag": "2", "tags": { "owning-request": "00000000-0000-0000-0000-000000000008" } }"#, false)]
fn an_address_is_assigned_unless_another_writer_takes_the_interface_over_meanwhile(#[case] rival: &'static str, #[case] is_ours: bool) -> Outcome {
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
    online(Contested { shelf, place: INTERFACE, rival, is_met: AtomicBool::new(false) }, async |_| {
        let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        let subscription = &azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location { region: Some("westus".to_owned()), zone: None } };
        let (machines, addresses): (&dyn Supplier<Machine>, &dyn Supplier<Address>) = (subscription, subscription);
        let machine = &machines.read(Lookup::Id("web")).await?.ok_or("the machine is gone")?;
        let held = addresses.read(Lookup::Id("web")).await?.ok_or("the address is gone")?;
        let place = Placement { machine, interface: None };
        let sent = addresses.change(&ObjectReference { identity: held.identity, owner: Some(OWNER), account: None, scope: None }, &addresses::Change::Assign(place), Uuid::new_v4()).await;
        let interface = subscription.client.find::<azure::Resource<azure::NetworkInterface>>(&subscription.url(azure::NETWORK_INTERFACES, "web")?).await?.ok_or("the interface is gone")?;
        let assigned = interface.properties.as_ref().and_then(|card| card.ip_configurations.first()?.properties.as_ref()?.public_ip_address.as_ref()?.id.as_deref());
        let want = is_ours.then(|| (format!("/{ADDRESS}"), "billing"));
        assert_eq!(assigned.map(str::to_ascii_lowercase).zip(interface.tag("team")), want, "the address and what the other writer stated: {sent:?}");
        assert_eq!(sent.err().is_some_and(|error| error.is_rejected()), !is_ours, "nothing was sent to an interface of another owner");
        Ok(())
    })
}

#[test]
fn an_address_change_at_azure_removes_the_address_of_the_launch_after_any_lost_reply() -> Outcome {
    const OWNER: Uuid = Uuid::from_u128(7);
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
    online(shelf, async |internet| {
        let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        let subscription = &azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location { region: Some("westus".to_owned()), zone: None } };
        let (machines, addresses): (&dyn Supplier<Machine>, &dyn Supplier<Address>) = (subscription, subscription);
        let assign = async |(): &()| {
            let machine = &machines.read(Lookup::Id("web")).await?.ok_or("the machine is gone")?;
            let front = addresses.read(Lookup::Id("front")).await?.ok_or("the address is gone")?;
            let held = ObjectReference { identity: front.identity, owner: Some(OWNER), account: None, scope: None };
            addresses.change(&held, &addresses::Change::Assign(Placement { machine, interface: None }), Uuid::new_v4()).await?;
            Outcome::Ok(())
        };
        let left = async |(): &()| Outcome::Ok(census(addresses).await?.into_iter().map(|found| (found.name, found.observed.assigned.len())).collect::<Vec<_>>());
        converges(internet, async || Outcome::Ok(()), assign, left).await?;
        assert_eq!(left(&()).await?, [(Some("front".to_owned()), 1)], "the address of the launch is gone and billed no longer");
        Ok(())
    })
}

#[test]
fn a_google_machine_takes_a_reserved_ipv6_range_for_its_ephemeral_one_and_gives_it_back() -> Outcome {
    online(addressed_instance(), async |_| {
        let project = &europe_west(&google_key("shop")?)?;
        let addresses: &dyn Supplier<Address> = project;
        let (machine, recorded) = reserved_range(project).await?;
        let place = Placement { machine: &machine, interface: None };
        for (change, want) in [(addresses::Change::Assign(place), vec![Some("nic0".to_owned())]), (addresses::Change::Unassign(place), Vec::new())] {
            addresses.change(&recorded, &change, Uuid::new_v4()).await?;
            let held = addresses.require(&recorded).await?.observed.assigned.into_iter().map(|held| held.interface).collect::<Vec<_>>();
            assert_eq!(held, want, "{change:?}");
        }
        Ok(())
    })
}

#[test]
fn an_assignment_refused_after_the_former_address_went_leaves_an_unknown_outcome() -> Outcome {
    let assigns = |request: &Request<Bytes>| request.method() == Method::PATCH && str::from_utf8(request.body()).is_ok_and(|body| body.contains("IPV4_IPV6"));
    online(Denying { shelf: addressed_instance(), is_denied: assigns }, async |_| {
        let project = &europe_west(&google_key("shop")?)?;
        let addresses: &dyn Supplier<Address> = project;
        let (machine, recorded) = reserved_range(project).await?;
        let place = Placement { machine: &machine, interface: None };
        let refused = addresses.change(&recorded, &addresses::Change::Assign(place), Uuid::new_v4()).await;
        assert!(refused.as_ref().is_err_and(|error| !error.is_rejected()), "the machine has lost its former address: {refused:?}");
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
