use core::num::NonZero;
use std::sync::Arc;

use async_trait::async_trait;
use azure_core::base64;
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream, stream::BoxStream};
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{
    Condition, Guarantees, Idempotency, Kind, Lookup, Natives, ObjectReference, Observation, Operation, Owner, Ownership, Progress, Provider, ProviderError, Scope, Submission, Supplier, digitalocean,
    http,
};
use zirbana_accounts_tests::{Internet, Outcome, Shelf, accounts, bought, census, converges, keeps_the_contract, online};
use zirbana_compute::addresses::{self, Address, AddressFamily, Endpoint, SubnetRange};
use zirbana_compute::disks::{self, Disk, Image, Snapshot};
use zirbana_compute::hardware::Hardware;
use zirbana_compute::machines::incus::snapshots::{InstanceSnapshot, SnapshotRequest};
use zirbana_compute::machines::{self, Change, Machine, NetworkAttachment, Power, PowerState, Size};
use zirbana_compute::{Compute, Suppliers};

use crate::accounts::{OWNER, OwnedRequest, azure, found, google, owned};

// --- [FIXTURES] ------------------------------------------------------------------------

const DISK: disks::Request<'static> = disks::Request { bytes: NonZero::<u64>::MIN, kind: None, snapshot: None };

async fn keep_the_contract(internet: &Internet, shelf: &Shelf, compute: &dyn Compute, order: &OwnedRequest, servers: &str, first_boot: fn(&Value) -> Option<String>) -> Outcome {
    let (machines, Suppliers { disks, snapshots, images, addresses }): (&dyn Supplier<Machine>, _) = (compute, compute.suppliers());
    bought(machines, order.request(), OWNER).await?;
    let settings = shelf.change(|objects| objects.rows(servers).find_map(|(_, held)| first_boot(held)));
    assert!(settings.as_ref().is_some_and(|settings| settings.contains("2222")), "the first boot reads the port of the order: {settings:?}");
    let ((disks, snapshots), images) = disks.zip(snapshots).zip(images).ok_or("the account supplies machines alone")?;
    keeps_the_contract::<Machine, _>(internet, machines, async || Ok(order), |order| order.request()).await?;
    keeps_the_contract::<Disk, _>(internet, disks, async || Ok(()), |()| DISK).await?;
    keeps_the_contract::<Snapshot, _>(internet, snapshots, async || bought(disks, DISK, Uuid::new_v4()).await, |disk| disk).await?;
    keeps_the_contract::<Image, _>(internet, images, async || bought(machines, order.request(), Uuid::new_v4()).await, |machine| machine).await?;
    assert_eq!(addresses.is_none(), compute.provider() == Provider::Incus, "every other supplier has addresses");
    let addresses = addresses.map(|addresses| keeps_the_contract::<Address, _>(internet, addresses, async || Ok(()), |()| addresses::Request { family: AddressFamily::Ipv4, machine: None }));
    OptionFuture::from(addresses).await.unwrap_or(Ok(()))
}

const HARBOR: Provider = Provider::Other("Harbor");

#[derive(Debug)]
struct Harbor(http::Client);

#[derive(Debug, PartialEq, Eq)]
struct Berth {
    pier: u32,
}

#[derive(Debug, Clone, Deserialize)]
struct Moored {
    name: String,
    uid: u64,
    owner: Option<Owner>,
    size: String,
    power: PowerState,
}

impl Harbor {
    async fn change(&self, name: &str, stated: Value) -> Result<Operation, ProviderError> { self.0.submit(Method::PATCH, ["machines", name], Some(&stated)).await.map(|_| Operation::new(name)) }
}

#[async_trait]
impl Scope for Harbor {
    fn provider(&self) -> Provider { HARBOR }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some("quay".to_owned())) }

    async fn progress(&self, receipt: &Value) -> Result<Progress, ProviderError> { HARBOR.decode::<String>(receipt).map(|_| Progress::Finished) }
}

#[async_trait]
impl Natives<Moored> for Harbor {
    type Endpoint = ();

    fn rows(&self, (): (), _: Option<Lookup<'_>>) -> BoxStream<'_, Result<Moored, ProviderError>> {
        stream::once(self.0.get::<Vec<Moored>>(["machines"], &[])).map_ok(|rows| stream::iter(rows).map(Ok)).try_flatten().boxed()
    }

    async fn fetch(&self, (): (), id: &str) -> Result<Option<Moored>, ProviderError> { self.0.find(["machines", id]).await }

    async fn tag<T: Sync>(&self, (): (), found: &Observation<T>, owner: Uuid) -> Result<Operation, ProviderError> { self.change(&found.identity.id, json!({ "owner": owner })).await }

    async fn erase<T: Sync>(&self, (): (), found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> { self.0.delete(["machines", &found.identity.id]).await }
}

#[async_trait]
impl Kind<Harbor> for Machine {
    type Native = Moored;

    const ENDPOINT: () = ();
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn observe(_: &Harbor, Moored { name, uid, owner, size, power }: Moored, (): &()) -> Result<Observation<Self>, ProviderError> {
        Ok(Observation::new(name, uid.to_string(), owner, Condition::Ready, Self { state: power.to_string(), power, size: Some(size), hardware: Hardware::default(), .. }))
    }

    async fn create(harbor: &Harbor, request: machines::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (Berth { pier }, name) = (request.launch::<Berth>(HARBOR)?, Owner::name("harbor", owner));
        let stated = json!({ "owner": owner, "size": request.size.name(HARBOR)?, "pier": pier, "setup": request.user_data() });
        harbor.0.submit(Method::PUT, ["machines", &name], Some(&stated)).await.map(|operation| Submission::new(name, operation))
    }

    async fn apply(harbor: &Harbor, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let stated = match change {
            Change::Power(Power::On) => json!({ "power": PowerState::Running }),
            Change::Power(Power::Off | Power::Cut) => json!({ "power": PowerState::Stopped }),
            Change::Resize(size) => json!({ "size": size.name(HARBOR)? }),
            Change::Retain(_) => return Err(HARBOR.refuse(&found.identity.id, "it keeps every disk")),
        };
        harbor.change(&found.identity.id, stated).await
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn digitalocean_keeps_the_contract() -> Outcome {
    let shelf = Arc::new(Shelf::digitalocean(|objects| {
        ["droplets", "volumes", "reserved_ips"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "status": "off", "region": { "slug": "fra1" } })));
        objects.publish("snapshots", &json!({ "regions": ["fra1"] }));
        objects.stock("droplets", "droplets/7", &json!({ "id": 7 }));
        objects.stock("volumes", "volumes/logs", &json!({ "id": "logs" }));
        objects.stock("snapshots", "snapshots/logs", &json!({ "id": "logs" }));
        objects.stock("snapshots", "snapshots/web", &json!({ "id": "web", "resource_type": "droplet" }));
        objects.stock("reserved_ips", "reserved_ips/203.0.113.200", &json!({ "ip": "203.0.113.200" }));
    }));
    online(Arc::clone(&shelf), async |internet| {
        let order = OwnedRequest::new("s-1vcpu-1gb", machines::digitalocean::Launch { image: "debian-13-x64".to_owned(), vpc: None, subnet: None, ipv6: false });
        keep_the_contract(internet, &shelf, &accounts::digitalocean(Some("fra1"))?, &order, "droplets", |held| Some(held.get("user_data")?.to_string())).await
    })
}

#[test]
fn azure_keeps_the_contract() -> Outcome {
    let shelf = Arc::new(Shelf::azure(|objects| {
        objects.publish("instanceView", &json!({ "statuses": [{ "code": "OSState/generalized" }, { "code": "PowerState/deallocated" }] }));
        for (namespace, kind) in [("Compute", "virtualMachines"), ("Compute", "disks"), ("Compute", "snapshots"), ("Compute", "images"), ("Network", "publicIPAddresses")] {
            let place = format!("subscriptions/prod/resourceGroups/shop/providers/Microsoft.{namespace}/{kind}/other");
            let other = json!({ "id": format!("/{place}"), "name": "other", "location": "westeurope", "properties": { "uniqueId": "other", "resourceGuid": "other", "vmId": "other" } });
            objects.stock(kind, &place.to_ascii_lowercase(), &other);
        }
    }));
    online(Arc::clone(&shelf), async |internet| {
        let image = machines::azure::Image::Marketplace { publisher: "Debian".to_owned(), offer: "debian-13".to_owned(), sku: "13-gen2".to_owned(), version: "latest".to_owned() };
        let launch = machines::azure::Launch { image, network_interface: None, private: false, security: None };
        let network = NetworkAttachment { provider: Provider::Azure, network: "shop".to_owned(), subnet: "web".to_owned(), ip_forwarding: false, .. };
        let order = OwnedRequest { network: Some(network), ..OwnedRequest::new("Standard_DS3_v2", launch) };
        let servers = "subscriptions/prod/resourcegroups/shop/providers/microsoft.compute/virtualmachines";
        keep_the_contract(internet, &shelf, &azure()?, &order, servers, |held| String::from_utf8(base64::decode(held.pointer("/properties/osProfile/customData")?.as_str()?).ok()?).ok()).await
    })
}

#[test]
fn google_keeps_the_contract() -> Outcome {
    let shelf = Arc::new(Shelf::google(|objects| {
        objects.stock("projects", "compute/v1/projects/shop", &json!({ "name": "shop" }));
        for (scope, kind) in [("zones/us-central1-a", "instances"), ("zones/us-central1-a", "disks"), ("global", "snapshots"), ("global", "images"), ("regions/us-central1", "addresses")] {
            objects.stock(kind, &format!("compute/v1/projects/shop/{scope}/{kind}/other"), &json!({ "name": "other", "id": "7000" }));
        }
    }));
    online(Arc::clone(&shelf), async |internet| {
        let (project, network) = (&google()?, Some("global/networks/default".to_owned()));
        let launch = machines::google::Launch { image: "projects/debian-cloud/global/images/family/debian-13".to_owned(), network, subnetwork: None, external_ip: true };
        let servers = "compute/v1/projects/shop/zones/us-central1-a/instances";
        keep_the_contract(internet, &shelf, project, &OwnedRequest::new("e2-small", launch), servers, |held| Some(held.get("metadata")?.to_string())).await?;
        let range = SubnetRange { subnet: "projects/shop/regions/us-central1/subnetworks/web", endpoint: Endpoint::LoadBalancer };
        keeps_the_contract::<Address, _>(internet, project, async || Ok(()), |()| addresses::Request { family: AddressFamily::Ipv6(Some(range)), machine: None }).await
    })
}

#[test]
fn incus_keeps_the_contract() -> Outcome {
    let shelf = Arc::new(Shelf::incus(|objects| {
        objects.stock("instances", "instances/other", &json!({ "name": "other" }));
        objects.stock("custom", "storage-pools/default/volumes/custom/other", &json!({ "name": "other" }));
        ["other", "debian"].into_iter().for_each(|image| objects.stock("images", &format!("images/{image}"), &json!({ "fingerprint": image })));
    }));
    online(Arc::clone(&shelf), async |internet| {
        let project = &accounts::incus(internet)?;
        let launch = machines::incus::Launch { image: "debian".to_owned(), remote: None, network: None, profiles: None };
        let order = &OwnedRequest { size: Size::Limits { cpus: NonZero::new(2), memory_bytes: None }, ..OwnedRequest::new("", launch) };
        keep_the_contract(internet, &shelf, project, order, "instances", |held| Some(held.pointer("/config/cloud-init.user-data")?.to_string())).await?;
        let machine = async || bought::<Machine>(project, order.request(), Uuid::new_v4()).await;
        keeps_the_contract::<InstanceSnapshot, _>(internet, project, machine, |machine| SnapshotRequest { machine, stateful: false, expires_at: None }).await
    })
}

#[test]
fn a_company_these_packages_do_not_name_keeps_the_contract_and_takes_every_change() -> Outcome {
    let shelf = Shelf::harbor(|objects| objects.stock("machines", "machines/other", &json!({ "name": "other" })));
    online(shelf, async |internet| {
        let machines: &dyn Supplier<Machine> = &Harbor(http::Client::new(HARBOR, reqwest::Client::new(), Url::parse(&internet.address)?)?);
        let (order, large) = (&OwnedRequest::new("small", Berth { pier: 4 }), Size::Named("large".to_owned()));
        keeps_the_contract(internet, machines, async || Ok(order), |order| order.request()).await?;
        internet.reset().await?;
        let refused = machines.create(OwnedRequest::new("small", "pier 4").request(), OWNER).await;
        assert!(refused.as_ref().is_err_and(ProviderError::is_rejected) && internet.written() == 0, "launch settings of another company answered {refused:?}");
        let web = owned(&bought(machines, order.request(), OWNER).await?);
        for change in [Change::Resize(&large), Change::Power(Power::On)] {
            machines.change(&web, &change, Uuid::new_v4()).await?;
        }
        let changed = machines.require(&web).await?.observed;
        assert_eq!((changed.size.as_deref(), changed.power), (Some("large"), PowerState::Running));
        Ok(())
    })
}

#[test]
fn an_object_has_one_owner_and_leaves_the_marks_of_all_others_alone() -> Outcome {
    const FORMER: Uuid = Uuid::from_u128(8);
    let shelf = Shelf::digitalocean(|objects| {
        for (id, owners) in [("data", vec![FORMER]), ("logs", vec![FORMER]), ("archive", vec![OWNER, FORMER])] {
            let tags = owners.into_iter().map(digitalocean::owner_tag).collect::<Vec<_>>();
            objects.stock("volumes", &format!("volumes/{id}"), &json!({ "id": id, "region": { "slug": "fra1" }, "tags": tags }));
        }
    });
    online(shelf, async |_| {
        let disks: &dyn Supplier<Disk> = &accounts::digitalocean(Some("fra1"))?;
        disks.adopt(&owned(&found(disks, "data").await?), Some(FORMER)).await?;
        disks.release(&owned(&found(disks, "archive").await?)).await?;
        let owners = [found(disks, "data").await?, found(disks, "logs").await?, found(disks, "archive").await?].map(|volume| volume.owning_request());
        assert_eq!(owners, [Some(OWNER), Some(FORMER), None], "one taken over, one of the former owner, and one given up after its takeover was interrupted");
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
        let team = &accounts::digitalocean(Some("fra1"))?;
        let disks: &dyn Supplier<Disk> = team;
        let stage = async || Outcome::Ok((ObjectReference::new::<Snapshot>(found::<Snapshot>(team, "daily").await?.identity, None), Uuid::new_v4()));
        let run = async |(snapshot, owner): &(ObjectReference, Uuid)| {
            let request = disks::Request { bytes: ORDERED, snapshot: Some(snapshot), ..DISK };
            let ordered = OptionFuture::from(disks.recover(&request, *owner).await?.is_none().then(|| disks.create(request, *owner))).await;
            ordered.transpose()?;
            Outcome::Ok(())
        };
        let sizes = async || Outcome::Ok(census(disks).await?.into_iter().map(|disk| disk.observed.bytes).collect::<Vec<_>>());
        converges(internet, stage, run, async |_| sizes().await).await?;
        assert_eq!(sizes().await?, [Some(ORDERED.get())]);
        Ok(())
    })
}
