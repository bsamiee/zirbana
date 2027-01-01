use core::{iter, num::NonZero, time::Duration};
use std::sync::Arc;

use async_trait::async_trait;
use azure_core::base64;
use futures::{future::OptionFuture, stream::BoxStream};
use itertools::Itertools;
use reqwest::{Method, Url};
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{
    Condition, Guarantees, Idempotency, Kind, Lookup, Natives, ObjectReference, Observation, Operation, Owner, Provider, ProviderError, Scope, Submission, Supplier, digitalocean, http,
};
use zirbana_accounts_tests::{Internet, Outcome, Shelf, accounts, bought, census, converges, keeps_the_contract, online};
use zirbana_compute::addresses::{self, Address, AddressFamily, Endpoint, SubnetRange};
use zirbana_compute::attachments::{self, Attachment, Placement};
use zirbana_compute::disks::{self, Disk, Image, ImageRequest, Snapshot};
use zirbana_compute::hardware::Hardware;
use zirbana_compute::machines::{self, Change, Machine, MachineOrder, Power, PowerState, Size};
use zirbana_compute::{Compute, Suppliers};

use crate::accounts::{OWNER, account, found, order, owned, request};
use crate::machines::powered;

// --- [VALUES] --------------------------------------------------------------------------

const DISK: disks::Request<'static> = disks::Request { bytes: NonZero::<u64>::MIN, kind: None, snapshot: None };
const HARBOR: Provider = Provider::Other("Harbor");
const WITHIN: Duration = Duration::from_mins(10);

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Sold {
    pub(crate) shelf: Shelf,
    pub(crate) order: MachineOrder,
    larger: Size,
    first_boot: [&'static str; 2],
    range: Option<SubnetRange<'static>> = None,
}

#[derive(Debug)]
struct Bought {
    web: Observation<Machine>,
    data: ObjectReference,
    front: Option<ObjectReference>,
}

#[derive(Debug)]
struct Harbor(http::Client);

#[async_trait]
impl Scope for Harbor {
    fn provider(&self) -> Provider { HARBOR }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some("quay".to_owned())) }
}

impl Natives<Moored> for Harbor {
    type Order = Value;

    fn guarantees((): ()) -> Guarantees { Guarantees { idempotency: Idempotency::Name, .. } }

    fn rows(&self, (): (), _: Option<Lookup<'_>>) -> BoxStream<'_, Result<Moored, ProviderError>> { self.0.rows(["machines"], []) }

    async fn fetch(&self, (): (), id: &str) -> Result<Option<Moored>, ProviderError> { self.0.find(["machines", id]).await }

    async fn submit(&self, (): (), _: Option<String>, owner: Uuid, stated: Value) -> Result<Submission, ProviderError> {
        let name = Owner::name("harbor", owner);
        self.0.submit(Method::PUT, ["machines", &name], Some(&stated)).await.map(|operation| Submission::new(name, operation))
    }

    async fn tag<T: Sync>(&self, (): (), found: &Observation<T>, owner: Uuid) -> Result<Operation, ProviderError> {
        self.0.submit(Method::PATCH, ["machines", &found.identity.id], Some(&json!({ "owner": owner }))).await
    }

    async fn erase<T: Sync>(&self, (): (), found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> { self.0.delete(["machines", &found.identity.id]).await }
}

#[derive(Debug, Clone, Deserialize)]
struct Moored {
    name: String,
    uid: u64,
    owner: Option<Owner>,
    size: String,
    power: PowerState,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Kind<Harbor> for Machine {
    type Native = Moored;

    fn observe(_: &Harbor, Moored { name, uid, owner, size, power }: Moored, (): &()) -> Result<Observation<Self>, ProviderError> {
        Ok(Observation::new(name, uid.to_string(), owner, Condition::Ready, Self { state: power.to_string(), power, size: Some(size), hardware: Hardware::default(), .. }))
    }

    fn order(_: &Harbor, request: &Self::Request<'_>, owner: Uuid) -> Result<Option<Value>, ProviderError> {
        let pier = request.launch::<u32>(HARBOR)?;
        Ok(Some(json!({ "owner": owner, "size": request.order.size.name(HARBOR)?, "pier": pier, "setup": request.login.user_data(request.port) })))
    }

    async fn apply(harbor: &Harbor, found: &Observation<Self>, change: &Self::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let stated = match change {
            Change::Power(power) => json!({ "power": if *power == Power::On { PowerState::Running } else { PowerState::Stopped } }),
            Change::Resize(size) => json!({ "size": size.name(HARBOR)? }),
            Change::Retain(_) => return Err(HARBOR.refuse(&found.identity.id, "it keeps every disk")),
        };
        harbor.0.submit(Method::PATCH, ["machines", &found.identity.id], Some(&stated)).await
    }
}

async fn gives_back_what_it_attached(internet: &Internet, account: &dyn Compute, order: &MachineOrder, larger: &Size) -> Outcome {
    let (machines, Suppliers { disks, addresses, .. }): (&dyn Supplier<Machine>, _) = (account, account.suppliers());
    let disks = disks.ok_or("the account supplies no disks")?;
    let change = async |Bought { web, data, front }: &Bought, is_attached: bool| {
        let place = Placement { machine: web, interface: None };
        let from = place.into();
        let change = if is_attached { attachments::Change::Attach { to: place, .. } } else { attachments::Change::Detach { from: &from, .. } };
        for change in [Change::Resize(larger), Change::Power(if is_attached { Power::On } else { Power::Off })] {
            machines.change(&owned(web), &change, Uuid::new_v4(), WITHIN).await?;
        }
        disks.change(data, &disks::Change::Attachment(change), Uuid::new_v4(), WITHIN).await?;
        if let Some((addresses, front)) = addresses.zip(front.as_ref()) {
            addresses.change(front, &change, Uuid::new_v4(), WITHIN).await?;
        }
        Outcome::Ok(())
    };
    for is_attached in [true, false] {
        let stage = async || {
            let front = addresses.map(|addresses| bought(addresses, addresses::Request { family: AddressFamily::Ipv4, machine: None }, OWNER));
            let (web, data, front) = (bought(machines, request(order), OWNER).await?, bought(disks, DISK, OWNER).await?, OptionFuture::from(front).await.transpose()?);
            let bought = Bought { web, data: owned(&data), front: front.as_ref().map(owned) };
            if !is_attached {
                change(&bought, true).await?;
            }
            Outcome::Ok(bought)
        };
        let observe = async |Bought { web, data, front }: &Bought| {
            let (server, place) = (machines.require(&owned(web)).await?.observed, Attachment::from(Placement { machine: web, interface: None }));
            let is_there = |attached: &[Attachment]| attached.iter().any(|held| held.is_at(&place));
            let has_slot = server.disks.iter().any(|slot| slot.id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(&data.identity.id)));
            let paid = match addresses.zip(front.as_ref()) {
                Some((addresses, front)) => Some((is_there(&addresses.require(front).await?.observed.attached), census(addresses).await?.len())),
                None => None,
            };
            let state = (larger.fits(&server), server.power, [has_slot, is_there(&disks.require(data).await?.observed.attached)], paid);
            let power = if is_attached { PowerState::Running } else { PowerState::Stopped };
            assert_eq!(state, (Ok(true), power, [is_attached; 2], addresses.map(|_| (is_attached, 2))), "the server and its disk, the address, and how many addresses are paid for");
            Outcome::Ok(state)
        };
        converges(internet, stage, async |bought: &Bought| change(bought, is_attached).await, observe).await?;
    }
    Ok(())
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn sold(provider: Provider) -> Sold {
    match provider {
        Provider::Azure => {
            let image = machines::azure::Image::Marketplace { publisher: "Debian".to_owned(), offer: "debian-13".to_owned(), sku: "13-gen2".to_owned(), version: "latest".to_owned() };
            let launch = machines::azure::Launch { image, interface: machines::azure::Interface::New { public_ip: true }, subnet: Some("web".to_owned()), .. };
            Sold {
                shelf: Shelf::azure(|objects| {
                    objects.publish("instanceView", &json!({ "statuses": [{ "code": "OSState/generalized" }, { "code": "PowerState/deallocated" }] }));
                    for kind in ["Compute/virtualMachines", "Compute/disks", "Compute/snapshots", "Compute/images", "Network/publicIPAddresses"] {
                        let other = json!({ "location": "westeurope", "properties": { "uniqueId": "other", "resourceGuid": "other", "vmId": "other" } });
                        objects.stock(&format!("subscriptions/prod/resourceGroups/shop/providers/Microsoft.{kind}/other"), &other);
                    }
                }),
                order: order("Standard_DS3_v2", launch),
                larger: Size::Named("Standard_DS4_v2".to_owned()),
                first_boot: ["subscriptions/prod/resourcegroups/shop/providers/microsoft.compute/virtualmachines", "/properties/osProfile/customData"],
                ..
            }
        }
        Provider::Google => Sold {
            shelf: Shelf::google(|objects| {
                objects.stock("compute/v1/projects/shop", &json!({ "name": "shop" }));
                for collection in ["zones/us-central1-a/instances", "zones/us-central1-a/disks", "global/snapshots", "global/images", "regions/us-central1/addresses"] {
                    objects.stock(&format!("compute/v1/projects/shop/{collection}/other"), &json!({ "id": "7000" }));
                }
            }),
            order: order("e2-small", machines::google::Launch {
                image: "projects/debian-cloud/global/images/family/debian-13".to_owned(),
                network: Some("global/networks/default".to_owned()),
                external_ip: true,
                ..
            }),
            larger: Size::Named("e2-medium".to_owned()),
            first_boot: ["compute/v1/projects/shop/zones/us-central1-a/instances", "/metadata"],
            range: Some(SubnetRange { subnet: "projects/shop/regions/us-central1/subnetworks/web", endpoint: Endpoint::LoadBalancer }),
        },
        Provider::Incus => Sold {
            shelf: Shelf::incus(|objects| {
                ["instances/other", "storage-pools/default/volumes/custom/other", "images/other", "images/debian"].into_iter().for_each(|place| objects.stock(place, &json!({})));
            }),
            order: MachineOrder { size: Size::Limits { cpus: NonZero::new(2), memory_bytes: None }, ..order("", machines::incus::Launch { image: "debian".to_owned(), .. }) },
            larger: Size::Limits { cpus: NonZero::new(4), memory_bytes: None },
            first_boot: ["instances", "/config/cloud-init.user-data"],
            ..
        },
        _ => Sold {
            shelf: Shelf::digitalocean(|objects| {
                ["droplets", "volumes", "reserved_ips"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "status": "off", "region": { "slug": "fra1" } })));
                objects.publish("snapshots", &json!({ "regions": ["fra1"] }));
                ["droplets/7", "volumes/logs", "snapshots/logs", "reserved_ips/203.0.113.200"].into_iter().for_each(|place| objects.stock(place, &json!({})));
                objects.stock("snapshots/web", &json!({ "resource_type": "droplet" }));
            }),
            order: order("s-1vcpu-1gb", machines::digitalocean::Launch { image: "debian-13-x64".to_owned(), .. }),
            larger: Size::Named("s-2vcpu-4gb".to_owned()),
            first_boot: ["droplets", "/user_data"],
            ..
        },
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
fn a_supplier_keeps_the_contract(#[values(Provider::Azure, Provider::Digitalocean, Provider::Google, Provider::Incus)] provider: Provider) -> Outcome {
    let Sold { shelf, order, larger, first_boot: [servers, script], range } = sold(provider);
    let shelf = Arc::new(shelf);
    online(Arc::clone(&shelf), async |internet| {
        let account = account(provider, internet).await?;
        let (machines, Suppliers { disks, snapshots, images, addresses }): (&dyn Supplier<Machine>, _) = (&*account, account.suppliers());
        let ((disks, snapshots), images) = disks.zip(snapshots).zip(images).ok_or("the account supplies machines alone")?;
        assert_eq!(addresses.is_none(), provider == Provider::Incus, "every other supplier has addresses");
        let web = bought(machines, request(&order), OWNER).await?;
        let running = Observation { observed: powered(PowerState::Running), ..web };
        let captured = [None, Some("daily")].map(|snapshot| images.review(&ImageRequest { machine: &running, snapshot }).is_ok());
        assert_eq!(captured, [false, provider == Provider::Incus], "a running machine is captured through its snapshot alone, where its supplier takes one");
        let script = shelf.change(|objects| objects.rows(servers).find_map(|(_, server)| server.pointer(script)).map(ToString::to_string));
        let script = script.map(|script| base64::decode(script.trim_matches('"')).map_or(script, |decoded| String::from_utf8_lossy(&decoded).into_owned()));
        assert!(script.as_ref().is_some_and(|script| script.contains("2222")), "the first boot reads the port of the order: {script:?}");

        keeps_the_contract::<Machine, _>(internet, machines, async || Ok(&order), |order| request(order)).await?;
        keeps_the_contract::<Disk, _>(internet, disks, async || Ok(()), |()| DISK).await?;
        keeps_the_contract::<Snapshot, _>(internet, snapshots, async || bought(disks, DISK, Uuid::new_v4()).await, |disk| disk).await?;
        keeps_the_contract::<Image, _>(internet, images, async || bought(machines, request(&order), Uuid::new_v4()).await, |machine| ImageRequest { machine, .. }).await?;
        for (addresses, family) in addresses.into_iter().cartesian_product(iter::once(AddressFamily::Ipv4).chain(range.map(|range| AddressFamily::Ipv6(Some(range))))) {
            keeps_the_contract::<Address, _>(internet, addresses, async || Ok(()), |()| addresses::Request { family, machine: None }).await?;
        }
        gives_back_what_it_attached(internet, &*account, &order, &larger).await
    })
}

#[test]
fn a_company_these_packages_do_not_name_keeps_the_contract_and_takes_every_change() -> Outcome {
    let shelf = Shelf::harbor(|objects| objects.stock("machines/other", &json!({ "name": "other" })));
    online(shelf, async |internet| {
        let machines: &dyn Supplier<Machine> = &Harbor(http::Client::new(HARBOR, reqwest::Client::new(), Url::parse(&internet.address)?)?);
        let (foreign, order, large) = (order("small", "pier 4"), &order("small", 4_u32), Size::Named("large".to_owned()));
        keeps_the_contract(internet, machines, async || Ok(order), |order| request(order)).await?;
        internet.reset().await?;
        let refused = machines.create(request(&foreign), OWNER).await;
        assert!(refused.as_ref().is_err_and(ProviderError::is_rejected) && internet.written() == 0, "launch settings of another company answered {refused:?}");
        let web = owned(&bought(machines, request(order), OWNER).await?);
        for change in [Change::Resize(&large), Change::Power(Power::On)] {
            machines.change(&web, &change, Uuid::new_v4(), WITHIN).await?;
        }
        let changed = machines.require(&web).await?.observed;
        assert_eq!((changed.size.as_deref(), changed.power), (Some("large"), PowerState::Running));
        Ok(())
    })
}

#[test]
fn a_takeover_and_a_release_take_every_mark_off_their_volume_and_none_off_another() -> Outcome {
    const FORMER: Uuid = Uuid::from_u128(8);
    let shelf = Shelf::digitalocean(|objects| {
        for (place, owners) in [("volumes/data", vec![FORMER]), ("volumes/logs", vec![FORMER]), ("volumes/archive", vec![OWNER, FORMER])] {
            objects.stock(place, &json!({ "region": { "slug": "fra1" }, "tags": owners.into_iter().map(digitalocean::owner_tag).collect::<Vec<_>>() }));
        }
    });
    online(shelf, async |_| {
        let disks: &dyn Supplier<Disk> = &accounts::digitalocean(Some("fra1"))?;
        disks.adopt(&found(disks, "data").await?, OWNER, Some(FORMER), WITHIN).await?;
        disks.release(&owned(&found(disks, "archive").await?), WITHIN).await?;
        let owners = [found(disks, "data").await?, found(disks, "logs").await?, found(disks, "archive").await?].map(|volume| volume.owning_request());
        assert_eq!(owners, [Some(OWNER), Some(FORMER), None], "one taken over, one of the former owner, and one given up after its takeover was interrupted");
        Ok(())
    })
}

#[test]
fn a_volume_copied_from_a_snapshot_gets_the_ordered_size_after_any_lost_reply() -> Outcome {
    const ORDERED: NonZero<u64> = const { NonZero::new(20 << 30).unwrap() };
    let shelf = Shelf::digitalocean(|objects| {
        objects.stock("snapshots/daily", &json!({ "id": "daily", "resource_type": "volume", "regions": ["fra1"], "min_disk_size": 10 }));
    });
    online(shelf, async |internet| {
        let team = &accounts::digitalocean(Some("fra1"))?;
        let disks: &dyn Supplier<Disk> = team;
        let stage = async || Outcome::Ok((found::<Snapshot>(team, "daily").await?, Uuid::new_v4()));
        let run = async |(snapshot, owner): &(Observation<Snapshot>, Uuid)| {
            let request = disks::Request { bytes: ORDERED, snapshot: Some(snapshot), ..DISK };
            Outcome::Ok(disks.order(&request, *owner, None, WITHIN).await.map(drop)?)
        };
        let sizes = async || Outcome::Ok(census(disks).await?.into_iter().map(|disk| disk.observed.bytes).collect::<Vec<_>>());
        converges(internet, stage, run, async |_| sizes().await).await?;
        assert_eq!(sizes().await?, [Some(ORDERED.get())]);
        Ok(())
    })
}
