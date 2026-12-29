use core::{iter, net::IpAddr};
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use azure_core::{base64, http::Url, http::poller::PollerStatus};
use futures::TryStreamExt;
use futures::future::{OptionFuture, join, join3};
use itertools::Itertools;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{
    COMPUTE_API, DeleteOption, InterfaceAddress, InterfaceSettings, NETWORK_INTERFACES, NetworkInterface, NetworkProfile, PUBLIC_ADDRESSES, Reference, Resource, ResourceId, ResourceIndex,
    ResourceType, Subscription, VIRTUAL_MACHINES,
};
use zirbana_accounts::{Discovery, Kind, Lookup, MutationBatch, Observation, Operation, Owner, Provider, ProviderError, Refusal, STEP_LIMIT, Scope, Submission, is_same, observed_with};

use super::{Change, DiskRetention, Machine, MachineDisk, NetworkAttachment, Power, PowerState, Removal, Request};
use crate::addresses::azure::PublicIp;
use crate::disks::azure::DISKS;
use crate::disks::{DiskKind, check_exclusive, owned_disks};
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Image {
    Id(String),
    Marketplace { publisher: String, offer: String, sku: String, version: String },
}

impl Image {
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
    #[serde(default)]
    pub(crate) security_profile: Value,
    #[serde(default)]
    hardware_profile: HardwareProfile,
    #[serde(default)]
    network_profile: NetworkProfile,
    storage_profile: StorageProfile,
    pub(crate) instance_view: Option<InstanceView>,
}

impl VirtualMachine {
    pub(crate) fn disks(&self) -> impl Iterator<Item = MachineDisk> {
        iter::once(&self.storage_profile.os_disk).chain(&self.storage_profile.data_disks).map(|disk| {
            let is_ephemeral = disk.diff_disk_settings.is_some();
            MachineDisk {
                id: disk.managed_disk.as_ref().filter(|_| !is_ephemeral).and_then(|managed| managed.id.clone()),
                interface: disk.lun.map(|lun| lun.to_string()),
                retention: if is_ephemeral || disk.delete_option == Some(DeleteOption::Delete) { DiskRetention::Delete } else { DiskRetention::Retain },
                boot: disk.lun.is_none(),
            }
        })
    }

    fn interfaces(&self) -> Vec<super::NetworkInterface> {
        let is_primary = |held: &Resource<InterfaceSettings>| held.properties.as_ref().is_some_and(|settings| settings.primary == Some(true));
        self.network_profile.network_interfaces.iter().filter_map(|held| Some(super::NetworkInterface { id: held.id.clone()?, primary: is_primary(held) })).collect()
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

#[derive(Deserialize)]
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
}

#[derive(Deserialize)]
struct InstanceStatus {
    code: String,
    message: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    instance_view: Option<InstanceView>,
}

pub(crate) struct Interfaces {
    cards: ResourceIndex<NetworkInterface>,
    addresses: ResourceIndex<PublicIp>,
}

struct MarkedResource<'index> {
    card: &'index str,
    kind: ResourceType,
    id: &'index str,
    mark: Owner,
}

impl Interfaces {
    pub(crate) async fn read(subscription: &Subscription, ids: BTreeSet<String>) -> Result<Self, ProviderError> {
        let cards = subscription.related::<NetworkInterface>(NETWORK_INTERFACES, ids).await?;
        let public = cards.values().flat_map(configurations).filter_map(|configuration| configuration.public_ip_address.as_ref()?.id.clone()).collect();
        Ok(Self { cards, addresses: subscription.related(PUBLIC_ADDRESSES, public).await? })
    }

    async fn of(subscription: &Subscription, machine: &Observation<Machine>) -> Result<Self, ProviderError> {
        Self::read(subscription, machine.observed.interfaces.iter().map(|interface| interface.id.clone()).collect()).await
    }

    pub(crate) fn card(&self, id: &str) -> Option<&NetworkInterface> { self.cards.properties(id) }

    pub(crate) fn tag(&self, id: &str, tag: &str) -> Option<&str> { self.cards.get(id)?.tag(tag) }

    pub(crate) fn public_address(&self, configuration: &InterfaceAddress) -> Option<&Resource<PublicIp>> { self.addresses.get(configuration.public_ip_address.as_ref()?.id.as_deref()?) }

    fn addresses(&self, attached: &[super::NetworkInterface]) -> Result<(Vec<IpAddr>, Vec<IpAddr>), ProviderError> {
        let cards = attached.iter().sorted_by_key(|interface| !interface.primary).filter_map(|interface| self.cards.get(&interface.id));
        let configurations = cards.flat_map(configurations).sorted_by_key(|configuration| configuration.primary != Some(true)).collect::<Vec<_>>();
        let public = configurations.iter().filter_map(|configuration| self.public_address(configuration)?.properties.as_ref()?.ip_address).collect();
        let private = configurations.iter().filter_map(|configuration| configuration.private_ip_address.as_deref()).filter(|address| !address.contains('/')).unique().map(str::parse::<IpAddr>);
        Ok((public, private.collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "read an assigned IP address"))?))
    }

    fn marked(&self) -> impl Iterator<Item = MarkedResource<'_>> {
        self.cards.values().flat_map(move |card| {
            let public = configurations(card).filter_map(move |configuration| self.public_address(configuration));
            let deleted = public.filter(|address| address.properties.as_ref().is_some_and(PublicIp::is_deleted));
            let parts = iter::once((NETWORK_INTERFACES, card.id.as_deref(), card.owner())).chain(deleted.map(|address| (PUBLIC_ADDRESSES, address.id.as_deref(), address.owner())));
            parts.filter_map(move |(kind, id, mark)| Some(MarkedResource { card: card.id.as_deref()?, kind, id: id?, mark: mark? }))
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Machine {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = VIRTUAL_MACHINES;

    async fn fetch(subscription: &Subscription, id: &str) -> Result<Option<Resource<Value>>, ProviderError> {
        let url = queried(subscription.url(VIRTUAL_MACHINES, id)?, [("$expand", "instanceView")]);
        Ok(subscription.client.resource(&url).await?.map(|found| Resource { id: Some(url.path().to_owned()), ..found }))
    }

    async fn observe(subscription: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let status = native.decode::<Status>()?;
        let interfaces = Interfaces::read(subscription, interface_ids(&native)).await?;
        observed(subscription, native, status.instance_view.as_ref(), &interfaces).await
    }

    fn discover<'scope>(subscription: &'scope Subscription, lookup: Option<Lookup<'_>>) -> Discovery<'scope, Self> {
        observed_with(
            Self::rows(subscription, lookup),
            |machines| related(subscription, machines.iter().flatten().flat_map(interface_ids).collect()),
            |native, related| listed(subscription, native, related),
        )
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        (!request.boot.kind.is_some_and(DiskKind::has_rates))
            .ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("Azure creates a boot disk without IOPS or throughput of its own. Leave both out")))?;
        let image = match &launch.image {
            Image::Id(id) => match id.split('/').nth(1).unwrap_or_default().to_ascii_lowercase().as_str() {
                "communitygalleries" => json!({ "communityGalleryImageId": id }),
                "sharedgalleries" => json!({ "sharedGalleryImageId": id }),
                _ => json!({ "id": id }),
            },
            Image::Marketplace { publisher, offer, sku, version } => json!({ "publisher": publisher, "offer": offer, "sku": sku, "version": version }),
        };
        let security = launch.security.map(|security| match security {
            Security::Standard => json!({ "securityType": "Standard" }),
            Security::TrustedLaunch { secure_boot } => json!({ "securityType": "TrustedLaunch", "uefiSettings": { "secureBootEnabled": secure_boot, "vTpmEnabled": true } }),
        });
        let (network, plan) = join(network(subscription, launch, &request, owner), launch.image.plan(subscription)).await;
        let body = json!({
            "tags": { (Owner::KEY): owner, "Name": request.name },
            "zones": subscription.zones(),
            "plan": plan?,
            "properties": {
                "hardwareProfile": { "vmSize": request.size.name(PROVIDER)? },
                "networkProfile": network?,
                "securityProfile": security,
                "storageProfile": {
                    "imageReference": image,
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
                    "customData": request.ssh_port_script().map(|script| base64::encode(format!("#!/bin/sh\n{script}\n"))),
                    "linuxConfiguration": {
                        "disablePasswordAuthentication": true,
                        "ssh": { "publicKeys": [{ "path": format!("/home/{}/.ssh/authorized_keys", launch.user), "keyData": request.public_key }] }
                    }
                }
            }
        });
        subscription.put::<Self>(&request, owner, body).await
    }

    async fn mark(subscription: &Subscription, found: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (disks, interfaces) = join(owned_disks(subscription, found), Interfaces::of(subscription, found)).await;
        let disks = disks?;
        let interfaces = interfaces?;
        let connected = interfaces.marked().filter(|part| found.owner.as_ref() == Some(&part.mark)).map(|part| (part.kind, part.id));
        let parts = disks.iter().map(|disk| (DISKS, disk.identity.id.as_str())).chain(connected).chain([(VIRTUAL_MACHINES, found.identity.id.as_str())]);
        let marks = parts.map(|(kind, id)| mark(subscription, kind, id, owner)).collect::<Vec<_>>();
        MutationBatch::default().then_each(marks).await.map(|sent| sent.operation)
    }

    async fn apply(subscription: &Subscription, found: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        match change {
            Change::Power(Power::On) => subscription.act::<Self>(id, "start", &[], request, None).await,
            Change::Power(stop) => {
                (found.observed.removal == Removal::Stopped).ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("Azure stops no machine with an ephemeral boot disk")))?;
                let is_running = !matches!(found.observed.power, PowerState::Halted | PowerState::Suspended);
                let halted = MutationBatch::default().then(is_running.then(|| halt(subscription, id, *stop, request))).await?;
                halted.then([subscription.act::<Self>(id, "deallocate", &[], request, None)]).await.map(|sent| sent.operation)
            }
            Change::Resize(size) => subscription.patch(found, request, json!({ "properties": { "hardwareProfile": { "vmSize": size.name(PROVIDER)? } } })).await,
            Change::Retain(disposition) => {
                let (machine, exclusive) = join(with_disks(subscription, found), check_exclusive(subscription, found, Some(*disposition))).await;
                exclusive?;
                let mut storage = machine?.storage_profile;
                let kept = |retention| Some(if retention == DiskRetention::Delete { DeleteOption::Delete } else { DeleteOption::Detach });
                storage.os_disk.delete_option = kept(disposition.boot);
                storage.data_disks.iter_mut().for_each(|disk| disk.delete_option = kept(disposition.data));
                subscription.patch(found, request, json!({ "properties": { "storageProfile": storage } })).await
            }
        }
    }

    async fn check_removal(subscription: &Subscription, found: &Observation<Self>) -> Result<(), ProviderError> {
        let (exclusive, interfaces, machine) = join3(check_exclusive(subscription, found, None), Interfaces::of(subscription, found), with_disks(subscription, found)).await;
        exclusive?;
        let interfaces = interfaces?;
        let NetworkProfile { network_interfaces } = machine?.network_profile;
        let is_deleted = |card: &Resource<InterfaceSettings>| card.properties.as_ref().is_some_and(|settings| settings.delete_option == Some(DeleteOption::Delete));
        let deleted = network_interfaces.iter().filter(|card| is_deleted(card)).filter_map(|card| card.id.as_deref()).collect::<Vec<_>>();
        let foreign = interfaces.marked().find(|part| found.owner.as_ref() != Some(&part.mark) && deleted.iter().any(|id| is_same(PROVIDER, id, part.card)));
        foreign.map_or(Ok(()), |part| Err(PROVIDER.refuse(part.id, Refusal::Foreign)))
    }
}

// --- [READS]

fn interface_ids(native: &Resource<Value>) -> BTreeSet<String> { native.decode::<VirtualMachine>().map_or_default(|machine| machine.interfaces().into_iter().map(|interface| interface.id).collect()) }

async fn related(subscription: &Subscription, interfaces: BTreeSet<String>) -> Result<(ResourceIndex<Status>, Interfaces), ProviderError> {
    let url = queried(subscription.resource_url(["providers", VIRTUAL_MACHINES.namespace, VIRTUAL_MACHINES.name], VIRTUAL_MACHINES.version)?, [("statusOnly", "true")]);
    let statuses = subscription.client.list::<Resource<Status>>(url).try_collect::<ResourceIndex<_>>();
    let (statuses, interfaces) = join(statuses, Interfaces::read(subscription, interfaces)).await;
    Ok((statuses?, interfaces?))
}

async fn listed(subscription: &Subscription, native: Resource<Value>, related: Option<Arc<(ResourceIndex<Status>, Interfaces)>>) -> Result<Observation<Machine>, ProviderError> {
    let (statuses, interfaces) = related.as_deref().ok_or_else(|| native.incomplete())?;
    let view = statuses.properties(native.path()?).and_then(|status| status.instance_view.as_ref());
    observed(subscription, native, view, interfaces).await
}

async fn observed(subscription: &Subscription, native: Resource<Value>, view: Option<&InstanceView>, interfaces: &Interfaces) -> Result<Observation<Machine>, ProviderError> {
    let machine = native.decode::<VirtualMachine>()?;
    let disks = machine.disks().collect();
    let attached = machine.interfaces();
    let removal = if machine.storage_profile.os_disk.diff_disk_settings.is_some() { Removal::Running } else { Removal::Stopped };
    let HardwareProfile { size, details } = machine.hardware_profile;
    let size = size.ok_or_else(|| native.incomplete())?;
    let sku = sku(subscription, native.location.as_deref().unwrap_or_default(), &size).await;
    let (public, private) = interfaces.addresses(&attached)?;
    let state = view.map_or("", InstanceView::power);
    let power = match (native.provisioning(), state) {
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
    let vcpus = details.get("vCPUsAvailable").and_then(|count| u32::try_from(count.as_u64()?).ok()).filter(|&count| count > 0).or(hardware.vcpus);
    let label = native.tag("Name").filter(|name| !name.is_empty()).map(str::to_owned);
    let ephemeral_data = removal == Removal::Running || sku.as_ref().ok().and_then(ResourceSku::nvme_disks) != Some(0);
    let temporary_disk = sku.as_ref().ok().and_then(ResourceSku::temporary_disk).is_some_and(|bytes| bytes > 0);
    let observed =
        Machine { state: state.to_owned(), power, size: Some(size), hardware: Hardware { vcpus, ..hardware }, disks, ephemeral_data, temporary_disk, interfaces: attached, public, private, removal };
    let found = native.observe(machine.vm_id, observed)?;
    let mut reasons = view.into_iter().flat_map(|view| &view.statuses).filter(|status| status.code.starts_with("ProvisioningState/failed")).filter_map(|status| status.message.as_ref());
    let failure = found.failure.map(|ended| reasons.find(|reason| !reason.is_empty()).cloned().unwrap_or(ended));
    Ok(Observation { name: label.or(found.name), ready: found.ready && power.is_settled(), failure, ..found })
}

async fn with_disks(subscription: &Subscription, machine: &Observation<Machine>) -> Result<VirtualMachine, ProviderError> {
    let live = current(subscription, machine).await?;
    live.disks().eq(machine.observed.disks.iter().cloned()).ok_or_else(|| PROVIDER.refuse(&machine.identity.id, Refusal::State("the machine's disks changed")))?;
    Ok(live)
}

pub(crate) async fn current(subscription: &Subscription, machine: &Observation<Machine>) -> Result<VirtualMachine, ProviderError> {
    let native = <Machine as Kind<Subscription>>::fetch(subscription, &machine.identity.id).await?;
    let current = native.map(|native| {
        let live = native.decode::<VirtualMachine>()?;
        native.observe(live.vm_id.clone(), live)
    });
    machine.confirm(PROVIDER, current.transpose()?).map(|current| current.observed)
}

fn queried<'text>(mut url: Url, query: impl IntoIterator<Item = (&'text str, &'text str)>) -> Url {
    url.query_pairs_mut().extend_pairs(query);
    url
}

async fn find<P: DeserializeOwned>(subscription: &Subscription, kind: ResourceType, id: &str) -> Result<P, ProviderError> {
    let found = subscription.client.find::<Resource<P>>(&subscription.url(kind, id)?).await?;
    found.and_then(|native| native.properties).ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))
}

fn configurations(card: &Resource<NetworkInterface>) -> impl Iterator<Item = &InterfaceAddress> {
    card.properties.iter().flat_map(|settings| &settings.ip_configurations).filter_map(|held| held.properties.as_ref())
}

// --- [REQUESTS]

async fn halt(subscription: &Subscription, id: &str, stop: Power, request: Uuid) -> Result<Option<Operation>, ProviderError> {
    let is_cut = stop == Power::Cut;
    let sent = subscription.act::<Machine>(id, "powerOff", &[("skipShutdown", &is_cut.to_string())], request, None).await;
    let sent = sent.map_err(|error| match error.status() {
        Some(StatusCode::CONFLICT) if is_cut => PROVIDER.refuse(id, Refusal::Unsupported("Azure cuts no machine while another operation runs on it. Wait for that one to end")),
        _ => error,
    })?;
    subscription.finish(sent.as_ref(), "stop the machine", STEP_LIMIT).await.map(|()| None)
}

async fn mark(subscription: &Subscription, kind: ResourceType, id: &str, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
    subscription.client.tag(&subscription.url(kind, id)?, "Merge", &json!({ (Owner::KEY): owner }), owner).await.map(|()| None)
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
    let held = find::<NetworkInterface>(subscription, NETWORK_INTERFACES, id).await?;
    let is_joined = held.ip_configurations.iter().filter_map(|part| part.properties.as_ref()?.subnet.as_ref()?.id.as_deref()).any(|subnet| is_same(PROVIDER, subnet, &wanted.subnet));
    let is_usable = is_joined && (!wanted.ip_forwarding || held.enable_ip_forwarding == Some(true));
    is_usable.ok_or_else(|| PROVIDER.refuse(id, "the network interface is in another subnet, or forwards no traffic"))
}
