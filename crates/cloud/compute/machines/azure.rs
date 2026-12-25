use core::iter;
use core::net::IpAddr;
use std::collections::BTreeMap;

use async_trait::async_trait;
use azure_core::base64;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Url};
use futures::future::{OptionFuture, join, join_all, join3};
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use reqwest::StatusCode;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{
    COMPUTE_API, DeleteOption, InterfaceAddress, InterfaceSettings, NETWORK_INTERFACES, NetworkInterface, NetworkProfile, PUBLIC_ADDRESSES, Reference, Resource, ResourceId, ResourceType,
    Subscription, VIRTUAL_MACHINES,
};
use zirbana_accounts::{Kind, Lookup, Natives, Observation, Operation, Owner, Provider, ProviderError, Refusal, Scope, Submission, is_same};

use super::{Change, DiskDisposition, DiskRetention, Machine, MachineDisk, NetworkAttachment, Power, PowerState, Removal, Request};
use crate::addresses::azure::PublicIp;
use crate::disks::{Disk, DiskKind, check_exclusive, launched};
use crate::hardware::Hardware;
use crate::offers::azure::{ResourceSku, location_name, sku};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Azure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub image: Image,
    pub network_interface: Option<String>,
    pub private: bool,
    pub security: Option<Security> = None,
    pub user: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    Standard,
    TrustedLaunch { secure_boot: bool },
}

impl Security {
    fn profile(self) -> Value {
        match self {
            Self::Standard => json!({ "securityType": "Standard" }),
            Self::TrustedLaunch { secure_boot } => json!({ "securityType": "TrustedLaunch", "uefiSettings": { "secureBootEnabled": secure_boot, "vTpmEnabled": true } }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Image {
    Id(String),
    Marketplace { publisher: String, offer: String, sku: String, version: String },
}

impl Image {
    fn reference(&self) -> Value {
        match self {
            Self::Id(id) => {
                let field = match id.split('/').nth(1).unwrap_or_default().to_ascii_lowercase().as_str() {
                    "communitygalleries" => "communityGalleryImageId",
                    "sharedgalleries" => "sharedGalleryImageId",
                    _ => "id",
                };
                json!({ (field): id })
            }
            Self::Marketplace { publisher, offer, sku, version } => json!({ "publisher": publisher, "offer": offer, "sku": sku, "version": version }),
        }
    }

    async fn plan(&self, subscription: &Subscription) -> Result<Option<Value>, ProviderError> {
        let client = &subscription.client;
        let source = match self {
            Self::Id(id) => {
                let definition = ResourceId::parse(id).and_then(|version| version.parent("images", "versions")).unwrap_or(id);
                match ResourceId::parse(definition).and_then(|image| image.parent("galleries", "images")?.split('/').nth(2)) {
                    Some(holder) => {
                        let held = Subscription { id: holder.to_owned(), ..subscription.clone() };
                        client.find::<Resource<ImageSource>>(&held.url(ResourceType { name: "galleries/images", version: "2025-12-03", ..VIRTUAL_MACHINES }, definition)?).await?
                    }
                    None => None,
                }
            }
            Self::Marketplace { publisher, offer, sku, .. } => {
                let region = location_name(subscription.region()?);
                let path: [&str; _] = ["providers", VIRTUAL_MACHINES.namespace, "locations", &region, "publishers", publisher, "artifacttypes", "vmimage", "offers", offer, "skus", sku, "versions"];
                let newest = queried(subscription.resource_url(path, COMPUTE_API)?, [("$expand", "properties"), ("$top", "1"), ("$orderby", "name desc")]);
                client.find::<Vec<Resource<ImageSource>>>(&newest).await?.into_iter().flatten().next()
            }
        };
        Ok(source.and_then(|source| source.properties?.plan))
    }
}

#[derive(Deserialize)]
struct ImageSource {
    #[serde(alias = "purchasePlan")]
    plan: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VirtualMachine {
    vm_id: Option<String>,
    provisioning_state: Option<PollerStatus>,
    #[serde(default)]
    hardware_profile: HardwareProfile,
    #[serde(default)]
    network_profile: NetworkProfile,
    storage_profile: StorageProfile,
    instance_view: Option<InstanceView>,
    addresses: Option<(Vec<IpAddr>, Vec<IpAddr>)>,
}

impl VirtualMachine {
    pub(crate) fn disks(&self) -> impl Iterator<Item = MachineDisk> { iter::once(&self.storage_profile.os_disk).chain(&self.storage_profile.data_disks).map(MachineDisk::from) }

    fn interfaces(&self) -> Vec<super::NetworkInterface> {
        let is_primary = |held: &Resource<InterfaceSettings>| held.properties.as_ref().is_some_and(|settings| settings.primary == Some(true));
        self.network_profile.network_interfaces.iter().filter_map(|held| Some(super::NetworkInterface { id: held.id.clone()?, primary: is_primary(held) })).collect()
    }

    fn deletes(&self, interface: &str) -> bool {
        let mut deleted = self.network_profile.network_interfaces.iter().filter(|held| held.properties.as_ref().is_some_and(|settings| settings.delete_option == Some(DeleteOption::Delete)));
        deleted.any(|held| held.id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(interface)))
    }
}

#[derive(Default, Deserialize)]
struct HardwareProfile {
    #[serde(rename = "vmSize")]
    size: Option<String>,
    #[serde(rename = "vmSizeProperties", default)]
    details: Value,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StorageProfile {
    os_disk: AttachedDisk,
    #[serde(default)]
    data_disks: Vec<AttachedDisk>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

impl StorageProfile {
    fn retained(self, disposition: DiskDisposition) -> Self {
        let kept = |disk: AttachedDisk, retention| AttachedDisk { delete_option: Some(if retention == DiskRetention::Delete { DeleteOption::Delete } else { DeleteOption::Detach }), ..disk };
        Self { os_disk: kept(self.os_disk, disposition.boot), data_disks: self.data_disks.into_iter().map(|disk| kept(disk, disposition.data)).collect(), rest: self.rest }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AttachedDisk {
    lun: Option<u32>,
    managed_disk: Option<Reference>,
    delete_option: Option<DeleteOption>,
    diff_disk_settings: Option<Value>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

impl From<&AttachedDisk> for MachineDisk {
    fn from(disk: &AttachedDisk) -> Self {
        let is_ephemeral = disk.diff_disk_settings.is_some();
        Self {
            id: disk.managed_disk.as_ref().filter(|_| !is_ephemeral).and_then(|managed| managed.id.clone()),
            interface: disk.lun.map(|lun| lun.to_string()),
            retention: if is_ephemeral || disk.delete_option == Some(DeleteOption::Delete) { DiskRetention::Delete } else { DiskRetention::Retain },
            boot: disk.lun.is_none(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstanceView {
    pub hyper_v_generation: Option<String>,
    #[serde(default)]
    statuses: Vec<InstanceStatus>,
}

impl InstanceView {
    pub(crate) fn has(&self, code: &str) -> bool { self.statuses.iter().any(|status| status.code == code) }

    fn power(&self) -> &str {
        let reported = self.statuses.iter().find_map(|status| status.code.strip_prefix("PowerState/")).unwrap_or_default();
        if self.has("HibernationState/Hibernated") { "hibernated" } else { reported }
    }

    fn failure(&self) -> Option<&str> {
        let mut failed = self.statuses.iter().filter(|status| status.code.starts_with("ProvisioningState/failed")).filter_map(|status| status.message.as_deref());
        failed.find(|message| !message.is_empty())
    }
}

#[derive(Deserialize)]
struct InstanceStatus {
    code: String,
    message: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Machine {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = VIRTUAL_MACHINES;

    fn rows<'scope>(subscription: &'scope Subscription, lookup: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Resource<Value>, ProviderError>> {
        let parts = async move {
            let (views, cards) = (read::<Value>(subscription, VIRTUAL_MACHINES, None, Some(("statusOnly", "true"))), read::<NetworkInterface>(subscription, NETWORK_INTERFACES, None, None));
            let (views, cards, public) = join3(views, cards, read::<Value>(subscription, PUBLIC_ADDRESSES, None, None)).await;
            Ok::<_, ProviderError>((views?, cards?, public?))
        };
        joined(
            subscription.rows(VIRTUAL_MACHINES, lookup),
            |_| true,
            parts,
            |native, (views, cards, public)| {
                let view = native.id.as_ref().and_then(|id| views.get(&id.to_ascii_lowercase())?.properties.as_ref()?.get("instanceView"));
                Ok(json!({ "instanceView": view, "addresses": addresses(&native.decode::<VirtualMachine>()?.interfaces(), cards, public)? }))
            },
        )
    }

    async fn fetch(subscription: &Subscription, id: &str) -> Result<Option<Resource<Value>>, ProviderError> {
        let url = queried(subscription.url(VIRTUAL_MACHINES, id)?, [("$expand", "instanceView")]);
        Ok(subscription.client.resource(&url).await?.map(|found| Resource { id: Some(url.path().to_owned()), ..found }))
    }

    async fn observe(subscription: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let machine = native.decode::<VirtualMachine>()?;
        let (disks, interfaces) = (machine.disks().collect(), machine.interfaces());
        let removal = if machine.storage_profile.os_disk.diff_disk_settings.is_some() { Removal::Running } else { Removal::Stopped };
        let VirtualMachine { vm_id, provisioning_state, hardware_profile, instance_view, addresses: listed, .. } = machine;
        let (size, view) = (hardware_profile.size.ok_or_else(|| native.incomplete())?, instance_view.unwrap_or_default());
        let reached = async {
            match listed {
                Some(listed) => Ok(listed),
                None => addresses(&interfaces, &cards(subscription, interfaces.iter().map(|held| held.id.as_str()).collect()).await?, &BTreeMap::new()),
            }
        };
        let (reached, sku) = join(reached, sku(subscription, native.location.as_deref().unwrap_or_default(), &size)).await;
        let (public, private) = reached?;
        let power = match (&provisioning_state, view.power()) {
            (Some(PollerStatus::UnknownValue(step)), _) if step.eq_ignore_ascii_case("deleting") => PowerState::Deleting,
            (_, "creating" | "starting") => PowerState::Starting,
            (_, "running") => PowerState::Running,
            (_, "stopping" | "deallocating") => PowerState::Stopping,
            (_, "stopped") => PowerState::Halted,
            (_, "deallocated") => PowerState::Stopped,
            (_, "hibernated") => PowerState::Suspended,
            _ => PowerState::Unknown,
        };
        let hardware = sku.as_ref().map_or_else(Hardware::unknown, ResourceSku::hardware);
        let vcpus = hardware_profile.details.get("vCPUsAvailable").and_then(|count| u32::try_from(count.as_u64()?).ok()).filter(|&count| count > 0).or(hardware.vcpus);
        let label = native.tag("Name").filter(|name| !name.is_empty()).map(str::to_owned);
        let observed = Self { state: view.power().to_owned(), power, size, hardware: Hardware { vcpus, ..hardware }, disks, interfaces, public, private, removal };
        let found = native.observe(vm_id, provisioning_state.as_ref(), observed)?;
        let failure = found.failure.map(|ended| view.failure().map_or(ended, str::to_owned));
        Ok(Observation { name: label.or(found.name), ready: found.ready && power.is_settled(), failure, ..found })
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        let has_rates = request.boot.kind.is_some_and(DiskKind::has_rates);
        (!has_rates).ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("Azure creates a boot disk without IOPS or throughput of its own. Leave both out")))?;
        let (network, plan) = join(network(subscription, launch, &request, owner), launch.image.plan(subscription)).await;
        let body = json!({
            "tags": { (Owner::KEY): owner, "Name": request.name },
            "zones": subscription.zones(),
            "plan": plan?,
            "properties": {
                "hardwareProfile": { "vmSize": request.size.name(PROVIDER)? },
                "networkProfile": network?,
                "securityProfile": launch.security.map(Security::profile),
                "storageProfile": {
                    "imageReference": launch.image.reference(),
                    "osDisk": {
                        "name": Owner::name("boot", owner),
                        "createOption": "FromImage",
                        "deleteOption": "Detach",
                        "diskSizeGB": request.boot.bytes.map(|bytes| PROVIDER.gibibytes::<u32>(bytes)).transpose()?,
                        "managedDisk": request.boot.kind.map(|kind| json!({ "storageAccountType": kind.name })),
                    }
                },
                "osProfile": {
                    "computerName": Owner::name("vm", owner),
                    "adminUsername": launch.user,
                    "customData": request.listens().map(|script| base64::encode(format!("#!/bin/sh\n{script}\n"))),
                    "linuxConfiguration": {
                        "disablePasswordAuthentication": true,
                        "ssh": { "publicKeys": [{ "path": format!("/home/{}/.ssh/authorized_keys", launch.user), "keyData": request.public_key }] }
                    }
                }
            }
        });
        subscription.put::<Self>(&Owner::name("resource", owner), owner, body).await
    }

    async fn mark(subscription: &Subscription, found: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (disks, connected) = join(launched(subscription, found), connected(subscription, found)).await;
        let connected = connected?.into_iter().filter(|part| part.mark.is_some() && part.mark == found.owner).map(|part| (part.kind, part.id));
        let parts = disks?.into_iter().map(|disk| (<Disk as Kind<Subscription>>::ENDPOINT, disk.identity.id)).chain(connected);
        for (place, (kind, id)) in parts.chain([(<Self as Kind<Subscription>>::ENDPOINT, found.identity.id.clone())]).enumerate() {
            let marked = subscription.client.tag(&subscription.url(kind, &id)?, "Merge", &json!({ (Owner::KEY): owner }), owner).await;
            marked.map_err(|error| if place == 0 { error } else { error.unconfirmed() })?;
        }
        Ok(None)
    }

    async fn apply(subscription: &Subscription, found: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        match change {
            Change::Power(power) => {
                let is_possible = *power == Power::On || found.observed.removal == Removal::Stopped;
                is_possible.ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("Azure stops no machine with an ephemeral boot disk")))?;
                let (step, is_cut) = match (power, found.observed.power) {
                    (Power::On, _) => ("start", false),
                    (_, PowerState::Halted | PowerState::Suspended) => ("deallocate", false),
                    (stop, _) => ("powerOff", *stop == Power::Cut),
                };
                match command(subscription, id, step, is_cut.then_some(("skipShutdown", "true")), request, None).await {
                    Err(error) if is_cut && error.status() == Some(StatusCode::CONFLICT) =>
                        Err(PROVIDER.refuse(id, Refusal::Unsupported("Azure cuts no machine while another operation runs on it. Wait for that one to end"))),
                    sent => sent,
                }
            }
            Change::Resize(size) => subscription.patch(found, request, json!({ "properties": { "hardwareProfile": { "vmSize": size.name(PROVIDER)? } } })).await,
            Change::Retain(disposition) => {
                let (machine, exclusive) = join(find(subscription, id), check_exclusive(subscription, found, Some(*disposition))).await;
                exclusive?;
                let storage = machine?.storage_profile.retained(*disposition);
                subscription.patch(found, request, json!({ "properties": { "storageProfile": storage } })).await
            }
        }
    }

    async fn check_removal(subscription: &Subscription, found: &Observation<Self>) -> Result<(), ProviderError> {
        let attached = async {
            let foreign = connected(subscription, found).await?.into_iter().filter(|part| part.mark.is_some() && part.mark != found.owner).collect::<Vec<_>>();
            let machine = OptionFuture::from((!foreign.is_empty()).then(|| find(subscription, &found.identity.id))).await.transpose()?;
            let lost = foreign.into_iter().find(|part| machine.as_ref().is_some_and(|machine| machine.deletes(&part.card)));
            lost.map_or(Ok(()), |part| Err(PROVIDER.refuse(part.id, Refusal::Foreign)))
        };
        let (exclusive, attached) = join(check_exclusive(subscription, found, None), attached).await;
        exclusive.and(attached)
    }
}

// --- [REQUESTS]

pub(crate) async fn command(subscription: &Subscription, machine: &str, step: &str, query: Option<(&str, &str)>, request: Uuid, body: Option<&Value>) -> Result<Option<Operation>, ProviderError> {
    let mut url = queried(subscription.url(VIRTUAL_MACHINES, machine)?, query);
    url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, machine))?.push(step);
    subscription.client.change(Method::Post, &url, None, request, body).await
}

fn queried<'text>(mut url: Url, query: impl IntoIterator<Item = (&'text str, &'text str)>) -> Url {
    url.query_pairs_mut().extend_pairs(query);
    url
}

async fn find(subscription: &Subscription, id: &str) -> Result<VirtualMachine, ProviderError> {
    let found = subscription.client.find::<Resource<VirtualMachine>>(&subscription.url(VIRTUAL_MACHINES, id)?).await?;
    found.and_then(|native| native.properties).ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))
}

pub(crate) async fn read<P>(subscription: &Subscription, kind: ResourceType, ids: Option<Vec<&str>>, query: Option<(&str, &str)>) -> Result<BTreeMap<String, Resource<P>>, ProviderError>
where P: DeserializeOwned + Send + 'static {
    let found = match ids {
        Some(ids) => {
            let own = ids.into_iter().filter(|id| ResourceId::parse(id).is_some_and(|held| held.parent("providers", kind.name).is_some()));
            let read = join_all(own.map(async |id| subscription.client.find::<Resource<P>>(&queried(subscription.url(kind, id)?, query)).await)).await;
            read.into_iter().flatten_ok().collect::<Result<Vec<_>, _>>()?
        }
        None => subscription.client.list::<Resource<P>>(queried(subscription.resource_url(["providers", kind.namespace, kind.name], kind.version)?, query)).try_collect().await?,
    };
    Ok(found.into_iter().filter_map(|held| Some((held.id.as_deref()?.to_ascii_lowercase(), held))).collect())
}

pub(crate) fn joined<'scope, Parts: Send + 'scope>(
    found: BoxStream<'scope, Result<Resource<Value>, ProviderError>>,
    needs: fn(&Resource<Value>) -> bool,
    parts: impl Future<Output = Result<Parts, ProviderError>> + Send + 'scope,
    fields: impl Fn(&Resource<Value>, &Parts) -> Result<Value, ProviderError> + Send + 'scope,
) -> BoxStream<'scope, Result<Resource<Value>, ProviderError>> {
    let read = async move {
        let found = found.try_collect::<Vec<_>>().await?;
        let parts = OptionFuture::from(found.iter().any(needs).then_some(parts)).await.transpose()?;
        let whole = move |native: Resource<Value>| {
            let added = parts.as_ref().map(|parts| fields(&native, parts)).transpose()?;
            let settings = [native.properties, added].into_iter().flatten().filter_map(|part| if let Value::Object(held) = part { Some(held) } else { None });
            Ok::<_, ProviderError>(Resource { properties: Some(settings.flatten().collect()), ..native })
        };
        Ok::<_, ProviderError>(stream::iter(found.into_iter().map(whole)))
    };
    stream::once(read).try_flatten().boxed()
}

// --- [NETWORKS]

pub(crate) async fn cards(subscription: &Subscription, ids: Vec<&str>) -> Result<BTreeMap<String, Resource<NetworkInterface>>, ProviderError> {
    read(subscription, NETWORK_INTERFACES, Some(ids), Some(("$expand", "ipConfigurations/publicIPAddress"))).await
}

struct Connected {
    card: String,
    kind: ResourceType,
    id: String,
    mark: Option<Owner>,
}

async fn connected(subscription: &Subscription, machine: &Observation<Machine>) -> Result<Vec<Connected>, ProviderError> {
    let cards = cards(subscription, machine.observed.interfaces.iter().map(|held| held.id.as_str()).collect()).await?;
    let parts = cards.iter().flat_map(|(id, card)| {
        let deleted = configurations(card).filter_map(|part| public(part).transpose()).filter_ok(|address| address.properties.as_ref().is_some_and(PublicIp::is_deleted));
        let addresses = deleted.map(|address| address.and_then(|address| Ok(Connected { card: id.clone(), kind: PUBLIC_ADDRESSES, id: address.path()?.to_owned(), mark: address.owner() })));
        iter::once(Ok(Connected { card: id.clone(), kind: NETWORK_INTERFACES, id: id.clone(), mark: card.owner() })).chain(addresses)
    });
    parts.collect()
}

fn configurations(card: &Resource<NetworkInterface>) -> impl Iterator<Item = &InterfaceAddress> {
    card.properties.iter().flat_map(|settings| &settings.ip_configurations).filter_map(|held| held.properties.as_ref())
}

pub(crate) fn public(held: &InterfaceAddress) -> Result<Option<Resource<PublicIp>>, ProviderError> { held.public_ip_address.as_ref().map(|address| PROVIDER.decode(json!(address))).transpose() }

fn addresses(
    attached: &[super::NetworkInterface],
    cards: &BTreeMap<String, Resource<NetworkInterface>>,
    listed: &BTreeMap<String, Resource<Value>>,
) -> Result<(Vec<IpAddr>, Vec<IpAddr>), ProviderError> {
    let reached = attached.iter().sorted_by_key(|held| !held.primary).filter_map(|held| cards.get(&held.id.to_ascii_lowercase()));
    let configurations = reached.flat_map(configurations).sorted_by_key(|held| held.primary != Some(true)).collect::<Vec<_>>();
    let assigned = configurations.iter().filter_map(|held| {
        let listed = held.public_ip_address.as_ref().and_then(|address| listed.get(&address.id.as_ref()?.to_ascii_lowercase()));
        listed.map_or_else(|| public(held), |found| PROVIDER.decode(json!(found)).map(Some)).transpose()
    });
    let assigned = assigned.filter_map_ok(|address| address.properties?.ip_address).collect::<Result<_, _>>()?;
    let private = configurations.iter().filter_map(|held| held.private_ip_address.as_deref()).filter(|address| !address.contains('/')).unique().map(str::parse::<IpAddr>);
    Ok((assigned, private.collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "read an assigned IP address"))?))
}

async fn network(subscription: &Subscription, launch: &Launch, request: &Request<'_>, owner: Uuid) -> Result<Value, ProviderError> {
    match (&launch.network_interface, request.network) {
        (Some(id), wanted) => {
            OptionFuture::from(wanted.map(|wanted| check_interface(subscription, id, wanted))).await.transpose()?;
            Ok(json!({ "networkInterfaces": [{ "id": id, "properties": { "primary": true, "deleteOption": "Detach" } }] }))
        }
        (None, Some(wanted)) => {
            let tags = json!({ (Owner::KEY): owner });
            let address = json!({
                "name": Owner::name("address", owner),
                "tags": tags,
                "sku": { "name": "Standard", "tier": "Regional" },
                "properties": { "deleteOption": "Delete", "publicIPAllocationMethod": "Static" }
            });
            let settings = json!({
                "primary": true,
                "deleteOption": "Delete",
                "enableIPForwarding": wanted.ip_forwarding,
                "ipConfigurations": [{
                    "name": "primary",
                    "properties": { "primary": true, "subnet": { "id": wanted.subnet }, "publicIPAddressConfiguration": (!launch.private).then_some(address) }
                }]
            });
            Ok(json!({ "networkApiVersion": "2022-11-01", "networkInterfaceConfigurations": [{ "name": Owner::name("interface", owner), "tags": tags, "properties": settings }] }))
        }
        (None, None) => Err(PROVIDER.refuse(request.name, "a virtual machine needs a network, or the ID of a network interface")),
    }
}

async fn check_interface(subscription: &Subscription, id: &str, wanted: &NetworkAttachment) -> Result<(), ProviderError> {
    let found = subscription.client.find::<Resource<NetworkInterface>>(&subscription.url(NETWORK_INTERFACES, id)?).await?;
    let held = found.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
    let is_joined = configurations(&held).filter_map(|part| part.subnet.as_ref()?.id.as_deref()).any(|subnet| is_same(PROVIDER, subnet, &wanted.subnet));
    let is_usable = is_joined && (!wanted.ip_forwarding || held.properties.is_some_and(|settings| settings.enable_ip_forwarding == Some(true)));
    is_usable.ok_or_else(|| PROVIDER.refuse(id, "the network interface is in another subnet, or forwards no traffic"))
}
