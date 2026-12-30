use core::sync::atomic::{AtomicUsize, Ordering};
use core::{mem::discriminant, net::IpAddr, num::NonZero, time::Duration};
use std::path::Path;

use async_trait::async_trait;
use azure_core::base64;
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream, stream::BoxStream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::{Method, StatusCode, Url};
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{
    Company, Declaration, Guarantees, Idempotency, Identity, Kind, Location, Lookup, Natives, ObjectReference, Observation, Operation, Owner, Ownership, Progress, Provider, ProviderError, Records,
    Refusal, Resource, Scope, Submission, Supplier, SyncStatus, digitalocean, google, hostinger, http, incus,
};
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Outcome, Reply, Request, Shelf, bought, census, converges, google_key, keeps_the_contract, online, reply};
use zirbana_compute::addresses::{self, Address, AddressFamily, Endpoint, SubnetRange};
use zirbana_compute::attachments::{Attachment, GuestDevice, Placement};
use zirbana_compute::disks::{self, Disk, Image, Snapshot, incus::VolumeMount};
use zirbana_compute::fencing::{Ending, Evidence, FenceError, Halted, fence};
use zirbana_compute::hardware::Hardware;
use zirbana_compute::health::{EventKind, Health, Monitor};
use zirbana_compute::inventory::{Compute, Suppliers};
use zirbana_compute::machines::incus::{InstanceSnapshot, SnapshotRequest};
use zirbana_compute::machines::{self, BootDisk, Change, Launch, Machine, NetworkAttachment, Power, PowerState, Size};
use zirbana_compute::orders::Orders;

use crate::azure::subscription;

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
struct Denying {
    shelf: Shelf,
    status: StatusCode = StatusCode::FORBIDDEN,
    body: &'static str = "{}",
    is_denied: fn(&Request<Bytes>) -> bool,
}

#[async_trait]
impl Cloud for Denying {
    async fn answer(&self, request: Request<Bytes>) -> Reply { if (self.is_denied)(&request) { reply(self.status, self.body) } else { self.shelf.answer(request).await } }

    async fn reset(&self) -> Outcome { self.shelf.reset().await }
}

#[derive(Debug)]
struct Overtaken {
    shelf: Shelf,
    writes: AtomicUsize = AtomicUsize::new(0),
}

#[async_trait]
impl Cloud for Overtaken {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let is_first = request.method() == Method::PUT && self.writes.fetch_add(1, Ordering::Relaxed) == 0;
        let edit = Request::builder().method(Method::PATCH).uri(request.uri().clone()).body(json!({ "description": "theirs" }).to_string().into());
        OptionFuture::from(edit.ok().filter(|_| is_first).map(|edit| self.shelf.answer(edit))).await;
        self.shelf.answer(request).await
    }

    async fn reset(&self) -> Outcome { self.shelf.reset().await }
}

#[derive(Debug)]
struct Locked {
    shelf: Shelf,
    reads: AtomicUsize = AtomicUsize::new(0),
    released_at: Option<usize>,
}

#[async_trait]
impl Cloud for Locked {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let is_read = request.method() == Method::GET && request.uri().path().ends_with("/droplets/7");
        if is_read && Some(self.reads.fetch_add(1, Ordering::Relaxed)) == self.released_at {
            let mut released = Request::new(Bytes::from_static(br#"{ "locked": false }"#));
            (*released.method_mut(), *released.uri_mut(), *released.headers_mut()) = (Method::PATCH, request.uri().clone(), request.headers().clone());
            self.shelf.answer(released).await;
        }
        self.shelf.answer(request).await
    }

    async fn reset(&self) -> Outcome { self.shelf.reset().await }
}

#[derive(Debug)]
struct Acting(&'static str);

#[async_trait]
impl Cloud for Acting {
    async fn answer(&self, _: Request<Bytes>) -> Reply { reply(StatusCode::OK, json!({ "id": 5, "state": self.0 }).to_string()) }
}

#[derive(Debug)]
struct Unpaid {
    shelf: Shelf,
    undelivered: AtomicUsize = AtomicUsize::new(0),
}

#[async_trait]
impl Cloud for Unpaid {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        match (request.method(), request.uri().path().ends_with("/virtual-machines")) {
            (&Method::POST, true) => (),
            (&Method::GET, true) if self.undelivered.try_update(Ordering::Relaxed, Ordering::Relaxed, |reads| reads.checked_sub(1)).is_ok() => return reply(StatusCode::OK, "[]"),
            _ => return self.shelf.answer(request).await,
        }
        let (head, body) = request.into_parts();
        let order = http::parse::<Value>(&body).unwrap_or_default();
        let unnamed = json!({ "item_id": order.get("item_id"), "setup": { "hostname": "srv1.hstgr.cloud" } });
        let delivered = self.shelf.answer(Request::from_parts(head, unnamed.to_string().into())).await;
        let delivered = http::parse::<Value>(delivered.body()).unwrap_or_default();
        reply(StatusCode::ACCEPTED, json!({ "id": 2_957_086, "subscription_id": delivered.pointer("/order/subscription_id"), "status": "payment_initiated" }).to_string())
    }

    async fn reset(&self) -> Outcome { self.shelf.reset().await }
}

fn incus_project(internet: &Internet) -> Outcome<incus::Project> {
    let client = incus::Client::new(reqwest::Client::new(), Url::parse(&internet.address)?, "default")?;
    Ok(incus::Project::new(client, Some("default".to_owned())))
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
    Ok((machine, ObjectReference::new::<Address>(range.identity, Some(owner))))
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
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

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
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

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
            disks::Change::Attach(place) | disks::Change::ForceAttach(place) => json!({ "machine": place.machine.identity.id }),
            disks::Change::Detach(_) | disks::Change::ForceDetach(_) => json!({ "machine": null }),
        };
        harbor.change("disks", &found.identity.id, stated).await
    }
}

#[async_trait]
impl Kind<Harbor> for Address {
    type Native = Moored;

    const ENDPOINT: &'static str = "addresses";
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name };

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
        let held = async |id: &str| Outcome::Ok(ObjectReference::new::<Disk>(volume(id).await?.identity, Some(NEXT)));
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
            Outcome::Ok((ObjectReference::new::<Snapshot>(snapshot.identity, None), Uuid::new_v4()))
        };
        let run = async |(snapshot, owner): &(ObjectReference, Uuid)| {
            let request = disks::Request { bytes: ORDERED, snapshot: Some(snapshot), ..DISK };
            let ordered = OptionFuture::from(disks.recover(&request, *owner).await?.object(disks.provider())?.is_none().then(|| disks.create(request, *owner))).await;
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
    subscription(shelf, async |internet, subscription| {
        let disks: &dyn Supplier<Disk> = subscription;
        let declared = Declaration::new("/subscriptions/prod/resourcegroups/SHOP/providers/microsoft.compute/disks/OTHER", []);
        let survey = disks.survey(&Records::default(), &[declared]).await;
        assert_eq!((survey.resources.len(), survey.absent.len(), survey.failures.len()), (1, 0, 0), "{survey:?}");
        let image = machines::azure::Image::Marketplace { publisher: "Debian".to_owned(), offer: "debian-13".to_owned(), sku: "13-gen2".to_owned(), version: "latest".to_owned() };
        let launch = machines::azure::Launch { image, network_interface: None, private: false, security: None, user: "deploy".to_owned() };
        let network = NetworkAttachment { provider: Provider::Azure, network: "shop".to_owned(), subnet: "web".to_owned(), ip_forwarding: false, .. };
        let server = Server { network: Some(network), ..Server::new("Standard_DS3_v2", launch) };
        let settings = ordered(subscription, &server).await?.properties.and_then(|settings| Some(base64::decode(settings.pointer("/osProfile/customData")?.as_str()?))).transpose()?;
        assert_configures_ssh_port(settings.as_deref().map(str::from_utf8).transpose()?);
        keep_the_contract(internet, subscription, &server).await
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
        let project = incus_project(internet)?;
        let launch = machines::incus::Launch { image: "debian".to_owned(), remote: None, network: None, profiles: None, user: "deploy".to_owned() };
        let server = Server { size: Size::Limits { cpus: NonZero::new(2), memory_bytes: None }, ..Server::new("", launch) };
        assert_configures_ssh_port(ordered(&project, &server).await?.native.pointer("/config/cloud-init.user-data").and_then(Value::as_str));
        keep_the_contract(internet, &project, &server).await?;
        let machine = async || bought::<Machine>(&project, server.request(), Uuid::new_v4()).await;
        keeps_the_contract::<InstanceSnapshot, _>(internet, &project, machine, |machine| SnapshotRequest { machine, stateful: false, expires_at: None }).await
    })
}

#[test]
fn an_instance_that_its_cluster_moved_is_still_the_recorded_one() -> Outcome {
    const OWNER: Uuid = Uuid::from_u128(7);
    let shelf = Shelf::incus(|objects| objects.stock("instances", "instances/web", &json!({ "name": "web", "location": "alpha", "config": { "user.owning-request": OWNER } })));
    online(shelf, async |internet| {
        let project = &incus::Project { member: Some("alpha".to_owned()), ..incus_project(internet)? };
        let machines: &dyn Supplier<Machine> = project;
        let web = machines.read(Lookup::Id("web")).await?.ok_or("the instance is gone")?;
        let recorded = machines.record(&web, Some(OWNER)).await?;
        project.client.submit(Method::PATCH, &["instances", "web"], None, Some(json!({ "location": "beta" }))).await?;
        let moved = machines.require(&recorded).await?;
        assert_eq!((moved.identity, moved.location.region.as_deref()), (web.identity, Some("beta")), "an evacuation moves an instance and makes no other of it");
        Ok(())
    })
}

#[test]
fn a_change_of_an_instance_keeps_what_somebody_edited_meanwhile() -> Outcome {
    const OWNER: Uuid = Uuid::from_u128(7);
    let shelf = Shelf::incus(|objects| objects.stock("instances", "instances/web", &json!({ "name": "web", "config": { "user.owning-request": OWNER } })));
    online(Overtaken { shelf, .. }, async |internet| {
        let machines: &dyn Supplier<Machine> = &incus_project(internet)?;
        let web = machines.read(Lookup::Id("web")).await?.ok_or("the instance is gone")?;
        let (recorded, size) = (ObjectReference::new::<Machine>(web.identity, Some(OWNER)), Size::Limits { cpus: NonZero::new(2), memory_bytes: None });
        let resize = async || machines.settle(&recorded, &Change::Resize(&size), Uuid::new_v4(), Duration::from_mins(5)).await;
        let resized = match resize().await {
            Err(_) => resize().await,
            settled => settled,
        }?;
        assert_eq!((resized.observed.hardware.vcpus, resized.name.as_deref()), (Some(2), Some("theirs")), "a stale write takes the edit back");
        Ok(())
    })
}

#[rstest]
#[case::stopped(102, None, "Online", Some(Evidence::Off))]
#[case::frozen_for_a_snapshot_or_by_its_guest(110, None, "Online", None)]
#[case::whose_former_member_restarted(102, Some("alpha"), "Online", Some(Evidence::Off))]
#[case::whose_former_member_ran_all_the_time(102, Some("beta"), "Online", None)]
#[case::whose_former_member_is_silent(102, Some("gamma"), "Offline", None)]
#[case::with_a_silent_member_it_can_have_been_on_since(102, Some("alpha"), "Offline", None)]
#[case::on_its_way_from_its_member(102, Some("delta"), "Online", None)]
fn an_instance_is_off_only_where_no_copy_of_it_can_go_on(#[case] status_code: u16, #[case] origin: Option<&'static str>, #[case] gamma: &'static str, #[case] want: Option<Evidence>) -> Outcome {
    const CENTURY: i64 = 100 * 365 * 24 * 3_600;
    let shelf = Shelf::incus(move |objects| {
        let config = json!({ "volatile.evacuate.origin": origin.unwrap_or_default() });
        let web = json!({ "name": "web", "status_code": status_code, "location": "delta", "last_used_at": "2026-12-01T00:00:00Z", "config": config });
        objects.stock("instances", "instances/web", &web);
        objects.publish("members", &json!({ "status": "Online", "message": "Fully operational" }));
        for (member, status) in [("alpha", "Online"), ("beta", "Online"), ("gamma", gamma), ("delta", "Online")] {
            objects.stock("members", &format!("cluster/members/{member}"), &json!({ "server_name": member, "status": status }));
        }
        for (member, uptime) in [("alpha", 60), ("beta", CENTURY), ("delta", CENTURY)] {
            objects.stock("sysinfo", &format!("cluster/members/{member}/state"), &json!({ "sysinfo": { "uptime": uptime } }));
        }
    });
    online(shelf, async |internet| {
        let machines: &dyn Supplier<Machine> = &incus_project(internet)?;
        let machine = machines.read(Lookup::Id("web")).await?.ok_or("the instance is gone")?;
        assert_eq!(Halted::of(&machine, Timestamp::UNIX_EPOCH).map(|halted| halted.evidence()), want, "{machine:?}");
        Ok(())
    })
}

#[test]
fn an_instance_that_restarts_is_not_off_between_its_stop_and_its_start() -> Outcome {
    let shelf = Shelf::incus(|objects| {
        objects.stock("instances", "instances/web", &json!({ "name": "web" }));
        let restart = json!({ "id": "restart", "class": "task", "status_code": 103, "created_at": "2026-12-29T10:00:00Z", "resources": { "instances": ["/1.0/instances/web"] } });
        objects.stock("operations", "operations/restart", &restart);
    });
    online(shelf, async |internet| {
        let machines: &dyn Supplier<Machine> = &incus_project(internet)?;
        let machine = machines.read(Lookup::Id("web")).await?.ok_or("the instance is gone")?;
        assert_eq!((machine.observed.power, machine.is_pending()), (PowerState::Stopped, true), "Incus reports a stopped instance until its start has ended");
        Ok(())
    })
}

#[rstest]
#[case::frozen_until_its_next_snapshot_thaws_it(json!({ "status_code": 110 }), (Evidence::Off, 1))]
#[case::stopped_with_its_memory_which_its_next_start_brings_back(json!({ "stateful": true }), (Evidence::Suspended, 0))]
fn a_fence_tells_an_instance_that_is_off_from_one_that_goes_on_where_it_was(#[case] state: Value, #[case] want: (Evidence, usize)) -> Outcome {
    const OWNER: Uuid = Uuid::from_u128(7);
    let shelf = Shelf::incus(move |objects| {
        objects.publish("instances", &state);
        objects.stock("instances", "instances/web", &json!({ "name": "web", "config": { "user.owning-request": OWNER } }));
    });
    online(shelf, async |internet| {
        let machines: &dyn Supplier<Machine> = &incus_project(internet)?;
        let web = machines.read(Lookup::Id("web")).await?.ok_or("the instance is gone")?;
        let halted = fence(machines, &ObjectReference::new::<Machine>(web.identity, Some(OWNER)), Ending::Cut, Uuid::new_v4(), Duration::from_mins(5)).await?;
        assert_eq!((halted.evidence(), internet.written()), want);
        Ok(())
    })
}

#[test]
fn an_instance_on_a_silent_member_is_neither_gone_nor_off() -> Outcome {
    const OWNER: Uuid = Uuid::from_u128(7);
    let shelf = Shelf::incus(|objects| {
        objects.stock("instances", "instances/web", &json!({ "name": "web", "location": "alpha", "status_code": 112, "config": null }));
        objects.stock("members", "cluster/members/alpha", &json!({ "server_name": "alpha", "status": "Offline", "message": "No heartbeat for 3m0s" }));
    });
    let is_forwarded = |request: &Request<Bytes>| request.uri().path().contains("/instances/web");
    online(Denying { shelf, status: StatusCode::INTERNAL_SERVER_ERROR, is_denied: is_forwarded, .. }, async |internet| {
        let project = &incus_project(internet)?;
        let identity = Identity { id: "web".to_owned(), immutable: "6916c8a6-9b7d-4abd-90b3-aedfec7ec7da".to_owned() };
        let recorded = ObjectReference::new::<Machine>(identity.clone(), Some(OWNER));
        let fenced = fence(project, &recorded, Ending::Cut, Uuid::new_v4(), Duration::from_mins(1)).await;
        assert!(matches!(&fenced, Err(FenceError::Unproven(reason)) if matches!(reason.refusal(), Some(Refusal::State(_)))), "the member can still run it: {fenced:?}");
        let last = Observation::new(identity.id, identity.immutable, None, true, Machine { state: "Running".to_owned(), power: PowerState::Running, size: None, hardware: Hardware::default(), .. });
        let report = project.health(&last).await?;
        assert_eq!((report.host, report.guest), (Health::Impaired { since: None, reason: Some("No heartbeat for 3m0s".to_owned()) }, Health::Undetermined));
        Ok(())
    })
}

#[rstest]
#[case::short_label("data", &["incus_data"])]
#[case::label_past_both_limits("archive", &["incus_7x_Rafu3Hxs-T9", "incus_7x_Rafu3Hxs-T9Xe9q8kNW4Xqua9Ky"])]
fn a_guest_finds_a_volume_by_the_serials_qemu_gets_for_its_device(#[case] volume: &str, #[case] serials: &[&str]) -> Outcome {
    let shelf = Shelf::incus(|objects| {
        let devices = [("data", "data"), ("volume-3f2504e04f8911d39a0c0305e82c3301", "archive")];
        let expanded = devices.map(|(label, volume)| (label.to_owned(), json!({ "type": "disk", "pool": "default", "source": volume })));
        objects.stock("instances", "instances/web", &json!({ "name": "web", "expanded_devices": serde_json::Map::from_iter(expanded) }));
        devices.into_iter().for_each(|(_, volume)| objects.stock("custom", &format!("storage-pools/default/volumes/custom/{volume}"), &json!({ "name": volume, "used_by": ["/1.0/instances/web"] })));
    });
    online(shelf, async |internet| {
        let disks: &dyn Supplier<Disk> = &incus_project(internet)?;
        let disk = disks.read(Lookup::Id(&format!("default/{volume}"))).await?.ok_or("the volume is gone")?;
        let attached = disk.observed.attached.into_iter().map(|attachment| (attachment.machine, attachment.device.map(|device| device.serials))).collect::<Vec<_>>();
        let serials = serials.iter().map(|serial| (*serial).to_owned()).collect::<Vec<_>>();
        assert_eq!(attached, [("web".to_owned(), Some(serials))]);
        Ok(())
    })
}

#[test]
fn a_volume_keeps_its_snapshots_and_the_size_a_running_instance_uses() -> Outcome {
    const OWNER: Uuid = Uuid::from_u128(7);
    let shelf = Shelf::incus(|objects| {
        objects.stock("custom", "storage-pools/default/volumes/custom/data", &json!({ "name": "data", "config": { "size": "1GiB", "user.owning-request": OWNER } }));
        objects.stock("snapshots", "storage-pools/default/volumes/custom/data/snapshots/snap0", &json!({ "name": "snap0" }));
    });
    let is_resized = |request: &Request<Bytes>| request.method() == Method::PUT;
    let body = r#"{ "type": "error", "error": "In use", "error_code": 500 }"#;
    online(Denying { shelf, status: StatusCode::INTERNAL_SERVER_ERROR, body, is_denied: is_resized }, async |internet| {
        let disks: &dyn Supplier<Disk> = &incus_project(internet)?;
        let identity = disks.read(Lookup::Id("default/data")).await?.ok_or("the volume is gone")?.identity;
        let recorded = ObjectReference::new::<Disk>(identity, Some(OWNER));
        let grown = disks.change(&recorded, &disks::Change::Grow(const { NonZero::new(2 << 30).unwrap() }), Uuid::new_v4()).await;
        let sent = internet.written();
        let removed = disks.remove(&recorded, Uuid::new_v4()).await;
        let refusals = [grown, removed].map(|answer| answer.err().and_then(|error| error.refusal()));
        assert!(matches!(refusals, [Some(Refusal::State(_)), Some(Refusal::State(_))]), "{refusals:?}");
        assert_eq!((sent, internet.written()), (1, 0), "Incus alone knows that the volume is in use, and its removal would take the snapshots along");
        Ok(())
    })
}

#[rstest]
#[case::filesystem_at_a_path("shared", "/srv/data", true)]
#[case::filesystem_over_the_root("shared", "/", false)]
#[case::filesystem_at_a_relative_path("shared", "srv/data", false)]
#[case::block_device("raw", "/srv/data", false)]
fn a_guest_mounts_a_filesystem_volume_below_its_root(#[case] volume: &str, #[case] path: &str, #[case] is_mounted: bool) -> Outcome {
    let shelf = Shelf::incus(|objects| {
        objects.stock("instances", "instances/web", &json!({ "name": "web" }));
        [("shared", "filesystem"), ("raw", "block")].into_iter().for_each(|(volume, content)| {
            objects.stock("custom", &format!("storage-pools/default/volumes/custom/{volume}"), &json!({ "name": volume, "content_type": content }));
        });
    });
    online(shelf, async |internet| {
        let project = &incus_project(internet)?;
        let (machines, disks): (&dyn Supplier<Machine>, &dyn Supplier<Disk>) = (project, project);
        let machine = machines.read(Lookup::Id("web")).await?.ok_or("the instance is gone")?;
        let disk = disks.read(Lookup::Id(&format!("default/{volume}"))).await?.ok_or("the volume is gone")?;
        let mounted = disks::incus::mount(project, &disk, &machine, VolumeMount { device: "data", path, read_only: true }).await;
        let device = project.client.find::<Value>(&["instances", "web"], &[]).await?.and_then(|instance| instance.pointer("/devices/data").cloned());
        let want = is_mounted.then(|| json!({ "type": "disk", "pool": "default", "source": volume, "path": path, "readonly": "true" }));
        assert_eq!((mounted.is_ok(), device), (is_mounted, want), "{mounted:?}");
        Ok(())
    })
}

#[rstest]
#[case::snapshot_that_ends(Some(3), Some(Evidence::Off))]
#[case::snapshot_that_outlasts_the_fence(None, None)]
fn a_fence_waits_for_the_action_that_locks_a_droplet(#[case] released_at: Option<usize>, #[case] evidence: Option<Evidence>) -> Outcome {
    const OWNER: Uuid = Uuid::from_u128(7);
    let shelf = Shelf::digitalocean(|objects| {
        objects.stock("droplets", "droplets/7", &json!({ "id": 7, "locked": true, "tags": [digitalocean::owner_tag(OWNER)] }));
        objects.stock("actions", "droplets/7/actions/1", &json!({ "id": 1, "status": "in-progress", "type": "snapshot" }));
    });
    online(Locked { shelf, released_at, .. }, async |_| {
        let team = &digitalocean::Team::new(digitalocean::Client::connect("token")?, None);
        let recorded = ObjectReference::new::<Machine>(Identity { id: "7".to_owned(), immutable: "7".to_owned() }, Some(OWNER));
        let fenced = fence(team, &recorded, Ending::Cut, Uuid::new_v4(), Duration::from_mins(5)).await;
        let is_explained = matches!(&fenced, Err(FenceError::Unproven(reason)) if matches!(reason.refusal(), Some(Refusal::State(_))));
        assert_eq!((fenced.as_ref().ok().map(zirbana_compute::fencing::Halted::evidence), is_explained), (evidence, evidence.is_none()), "{fenced:?}");
        Ok(())
    })
}

#[test]
fn a_spot_droplet_announces_when_it_is_taken_back() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        ["7", "8"].into_iter().for_each(|id| objects.stock("droplets", &format!("droplets/{id}"), &json!({ "id": id.parse::<u64>().unwrap_or_default() })));
        objects.stock("reclaims", "reports/droplet_pending_reclaim", &json!([{ "droplet_id": 7, "estimated_reclaim_at": "2026-12-29T10:00:00Z" }]));
    });
    online(shelf, async |_| {
        let team = &digitalocean::Team::new(digitalocean::Client::connect("token")?, None);
        let machines: &dyn Supplier<Machine> = team;
        let announced = async |id: &str| {
            let droplet = machines.read(Lookup::Id(id)).await?.ok_or("the Droplet is gone")?;
            Outcome::Ok(team.health(&droplet).await?.events.map(|events| events.into_iter().map(|event| (event.kind, event.starts)).collect::<Vec<_>>()))
        };
        assert_eq!(announced("7").await?, Some(vec![(EventKind::Retirement, Some("2026-12-29T10:00:00Z".parse()?))]));
        assert_eq!(announced("8").await?, None, "DigitalOcean announces nothing else here");
        Ok(())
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
        let machine = ObjectReference::new::<Machine>(web.identity.clone(), Some(owner));
        let disk = ObjectReference::new::<Disk>(bought(disks, DISK, owner).await?.identity, Some(owner));
        let address = ObjectReference::new::<Address>(bought(addresses, ADDRESS, owner).await?.identity, Some(owner));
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

#[rstest]
#[case::whose_setup_failed("error")]
#[case::that_the_abuse_team_suspended("suspended")]
fn a_paid_vps_that_only_a_person_can_bring_up_is_neither_a_new_order_nor_off(#[case] state: &'static str) -> Outcome {
    let shelf = Shelf::hostinger(move |objects| objects.publish("virtual-machines", &json!({ "state": state })));
    online(shelf, async |_| {
        let ((account, server), owner) = (&vps(NonZero::new(1))?, Uuid::new_v4());
        let machines: &dyn Supplier<Machine> = account;
        let operation = machines.create(server.request(), owner).await?.operation.ok_or("the purchase names no order")?;
        let progress = machines.status(&operation).await?;
        assert!(matches!(progress, Progress::Awaiting(_)), "{progress:?}");
        let bought = machines.read(Lookup::Owner(owner)).await?.ok_or("the purchase left nothing")?;
        assert_eq!((bought.failure.is_some(), Machine::removal(&bought), Halted::of(&bought, Timestamp::UNIX_EPOCH)), (true, SyncStatus::OutOfSync, None));
        Ok(())
    })
}

#[test]
fn a_vps_that_arrives_after_its_payment_is_set_up_by_its_order() -> Outcome {
    let shelf = Shelf::hostinger(|objects| objects.publish("virtual-machines", &json!({ "state": "initial" })));
    online(Unpaid { shelf, undelivered: AtomicUsize::new(2) }, async |internet| {
        let ((account, server), owner) = (&vps(NonZero::new(1))?, Uuid::new_v4());
        let machines: &dyn Supplier<Machine> = account;
        let ordered = machines.create(server.request(), owner).await?;
        let operation = ordered.operation.ok_or("the purchase names no order")?;
        assert_eq!((ordered.id, machines.recover(&server.request(), owner).await?.object(machines.provider())?), (None, None), "nothing has the mark of the order while it is paid");
        let unpaid = machines.status(&operation).await?;
        assert!(matches!(unpaid, Progress::Awaiting(_)), "{unpaid:?}");
        let progress = [machines.status(&operation).await?, machines.status(&operation).await?];
        assert_eq!(progress, [Progress::Pending { after: None }, Progress::Finished]);
        let delivered = machines.recover(&server.request(), owner).await?.object(machines.provider())?.ok_or("the VPS has no mark of its order")?;
        assert_eq!((delivered.observed.power, internet.written()), (PowerState::Running, 2), "one purchase and one setup");
        Ok(())
    })
}

#[rstest]
#[case::created("created", Progress::Pending { after: None })]
#[case::done("success", Progress::Finished)]
#[case::ended_with_an_error("error", Progress::Failed { reason: String::new() })]
#[case::unknown("paused", Progress::Awaiting(String::new()))]
fn hostinger_maps_action_state_to_progress(#[case] state: &'static str, #[case] want: Progress) -> Outcome {
    online(Acting(state), async |_| {
        let account = &vps(None)?.0;
        let machine = Observation::new("7", "7", None, true, Machine { state: "running".to_owned(), power: PowerState::Running, size: None, hardware: Hardware::default(), .. });
        let followed = account.status(&account.restore_snapshot(&machine).await?).await?;
        assert_eq!(discriminant(&followed), discriminant(&want), "{followed:?}");
        Ok(())
    })
}

#[test]
fn a_rebuilt_vps_gets_the_mark_of_its_order_back() -> Outcome {
    let shelf = Shelf::hostinger(|_| ());
    online(shelf, async |_| {
        let ((account, server), owner) = (&vps(NonZero::new(1))?, Uuid::new_v4());
        let machines: &dyn Supplier<Machine> = account;
        let bought = bought(machines, server.request(), owner).await?;
        let rebuild = account.rebuild(&bought, const { NonZero::new(6523).unwrap() }, None, "ssh-ed25519 AAAA web").await?;
        assert_eq!(machines.read(Lookup::Owner(owner)).await?, None, "Hostinger gives a rebuilt VPS its own host name");
        let progress = [machines.status(&rebuild).await?, machines.status(&rebuild).await?];
        assert_eq!(progress, [Progress::Pending { after: None }, Progress::Finished]);
        assert_eq!(machines.read(Lookup::Owner(owner)).await?.map(|marked| marked.identity), Some(bought.identity));
        Ok(())
    })
}

#[test]
fn a_vps_that_another_order_took_keeps_the_mark_of_that_order() -> Outcome {
    let shelf = Shelf::hostinger(|objects| objects.publish("virtual-machines", &json!({ "state": "initial" })));
    online(Unpaid { shelf, .. }, async |internet| {
        let ((account, server), [first, second]) = (&vps(NonZero::new(1))?, [Uuid::new_v4(), Uuid::new_v4()]);
        let machines: &dyn Supplier<Machine> = account;
        let paying = machines.create(server.request(), first).await?.operation.ok_or("the purchase names no order")?;
        let delivered = census(machines).await?.pop().ok_or("the purchase left nothing")?;
        account.complete(&delivered, &server.request(), second).await?;
        internet.written();
        let refused = machines.status(&paying).await.err().and_then(|error| error.refusal());
        assert_eq!((refused, internet.written()), (Some(Refusal::Foreign), 0), "the first order must not rename it back");
        Ok(())
    })
}

#[test]
fn a_purchase_without_an_answer_is_set_up_or_cancelled_by_the_owner_of_the_account() -> Outcome {
    const OTHER: Uuid = Uuid::from_u128(9);
    let shelf = Shelf::hostinger(|objects| {
        let purchases = [
            ("lost", "KVM 2", "2026-12-29T10:00:03Z", Some((7002, "srv7002.hstgr.cloud".to_owned(), "initial"))),
            ("other", "KVM 2", "2026-12-29T10:00:04Z", Some((7003, format!("{}.internal", Owner::name("vm", OTHER)), "running"))),
            ("installed", "KVM 2", "2026-12-29T10:00:05Z", Some((7004, "shop.example.com".to_owned(), "running"))),
            ("undelivered", "KVM 2", "2026-12-28T23:59:59Z", None),
            ("website", "Business", "2026-12-29T10:00:06Z", None),
        ];
        for (id, plan, bought_at, server) in purchases {
            objects.stock("subscriptions", &format!("api/billing/v1/subscriptions/{id}"), &json!({ "id": id, "name": plan, "created_at": bought_at }));
            if let Some((number, hostname, state)) = server {
                let machine = json!({ "id": number, "subscription_id": id, "hostname": hostname, "state": state, "data_center_id": null });
                objects.stock("virtual-machines", &format!("api/vps/v1/virtual-machines/{number}"), &machine);
            }
        }
    });
    online(shelf, async |internet| {
        let ((account, server), owner) = (&vps(NonZero::new(1))?, Uuid::new_v4());
        let (machines, request): (&dyn Supplier<Machine>, _) = (account, server.request());
        assert_eq!(machines.recover(&request, owner).await?.object(machines.provider())?, None, "no VPS has the mark of the order");
        let orphans = account.orphans(&request).await?;
        let purchases = orphans.iter().map(|orphan| (orphan.subscription.as_str(), orphan.object.as_ref().map(|server| server.identity.id.as_str()))).collect::<Vec<_>>();
        assert_eq!(purchases, [("lost", Some("7002")), ("undelivered", None)], "purchases of its plan that nobody set up, whatever the clocks say, the last one first");
        let [lost, undelivered] = orphans.as_array::<2>().ok_or("two purchases have no order")?;
        let delivered = lost.object.as_ref().ok_or("the lost purchase has a VPS")?;
        let setup = account.complete(delivered, &request, owner).await?.operation.ok_or("the setup names no operation")?;
        assert_eq!(machines.status(&setup).await?, Progress::Finished);
        let recovered = machines.recover(&request, owner).await?.object(machines.provider())?.ok_or("the VPS has no mark of its order")?;
        assert_eq!((recovered.identity.id.as_str(), recovered.observed.power), ("7002", PowerState::Running));
        internet.written();
        account.complete(&recovered, &request, owner).await?;
        assert_eq!(internet.written(), 0, "a repeated setup sends nothing");
        let refused = account.complete(&recovered, &request, OTHER).await.err().and_then(|error| error.refusal());
        assert_eq!((refused, internet.written()), (Some(Refusal::Foreign), 0), "the VPS belongs to its order");
        account.cancel(undelivered).await?;
        assert_eq!(account.orphans(&request).await?, Vec::new(), "one purchase has its order and the other no renewal");
        Ok(())
    })
}

#[test]
fn a_vps_is_listed_and_removed_while_the_catalog_of_its_supplier_does_not_answer() -> Outcome {
    let shelf = Shelf::hostinger(|objects| objects.stock("virtual-machines", "api/vps/v1/virtual-machines/7000", &json!({ "id": 7000 })));
    online(Denying { shelf, is_denied: |request| request.uri().path().ends_with("/catalog"), .. }, async |_| {
        let account = &vps(None)?.0;
        let rows = <Machine as Kind<machines::hostinger::Account>>::discover(account, None).collect::<Vec<_>>().await;
        let (listed, unread): (Vec<_>, Vec<_>) = rows.into_iter().map(|row| row.map(|machine| machine.identity)).partition_result();
        let machines: &dyn Supplier<Machine> = account;
        let found = machines.read(Lookup::Id("7000")).await?.ok_or("the VPS is gone")?;
        assert_eq!((listed.as_slice(), unread.len()), (core::slice::from_ref(&found.identity), 1), "the listing holds the VPS and names the unread catalog: {unread:?}");
        let ending = machines.remove(&ObjectReference::new::<Machine>(found.identity, Some(Uuid::new_v4())), Uuid::new_v4()).await?;
        assert_eq!(machines.status(&ending.operation.ok_or("the removal names no subscription")?).await?, Progress::Finished);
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
    online(Denying { shelf: addressed_instance(), is_denied: assigns, .. }, async |_| {
        let project = &europe_west(&google_key("shop")?)?;
        let addresses: &dyn Supplier<Address> = project;
        let (machine, recorded) = reserved_range(project).await?;
        let place = Placement { machine: &machine, interface: None };
        let refused = addresses.change(&recorded, &addresses::Change::Assign(place), Uuid::new_v4()).await;
        assert!(refused.as_ref().is_err_and(|error| !error.is_rejected()), "the machine has lost its former address: {refused:?}");
        Ok(())
    })
}
