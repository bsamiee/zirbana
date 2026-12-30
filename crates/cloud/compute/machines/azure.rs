use core::iter;
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use azure_core::{base64, http::Url, http::poller::PollerStatus};
use futures::TryStreamExt;
use futures::future::{join, join3};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{
    COMPUTE_API, DISK_API, DeleteOption, InterfaceSettings, NetworkProfile, Reference, Resource, ResourceId, ResourceIndex, ResourceType, Subscription, VIRTUAL_MACHINES, location_name,
};
use zirbana_accounts::{
    Discovery, Guarantees, Idempotency, Kind, Lookup, MutationBatch, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, is_same, observed_with,
};

use self::interfaces::{Interfaces, network};
use super::{AttachedDisks, Change, DiskRetention, Lifecycle, LocalStorage, Machine, MachineDisk, NetworkInterface, Power, PowerState, Request};
use crate::hardware::azure::{ResourceSku, sku};
use crate::hardware::{DiskKind, Hardware};
use crate::logins::Logins;
use crate::orders::Orders;

// --- [MODULES] -------------------------------------------------------------------------

mod health;
pub(crate) mod interfaces;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Azure;

pub(crate) const DISKS: ResourceType = ResourceType { name: "disks", version: DISK_API, ..VIRTUAL_MACHINES };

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
    pub(crate) async fn source(&self, subscription: &Subscription) -> Result<Option<ImageSource>, ProviderError> {
        let client = &subscription.client;
        let source = match self {
            Self::Id(id) => {
                let definition = ResourceId::parse(id).and_then(|version| version.parent("images", "versions")).unwrap_or(id);
                match ResourceId::parse(definition).and_then(|image| image.parent("galleries", "images")?.split('/').nth(2)) {
                    Some(id) => {
                        let gallery = Subscription { id: id.to_owned(), ..subscription.clone() };
                        client.find::<Resource<ImageSource>>(&gallery.url(ResourceType { name: "galleries/images", version: "2025-12-03", ..VIRTUAL_MACHINES }, definition)?).await?
                    }
                    None => None,
                }
            }
            Self::Marketplace { publisher, offer, sku, version } => {
                let region = location_name(subscription.region()?);
                let versions: [&str; _] =
                    ["providers", VIRTUAL_MACHINES.namespace, "locations", &region, "publishers", publisher, "artifacttypes", "vmimage", "offers", offer, "skus", sku, "versions"];
                if version == "latest" {
                    let newest = queried(subscription.resource_url(versions, COMPUTE_API)?, [("$expand", "properties"), ("$top", "1"), ("$orderby", "name desc")]);
                    client.find::<Vec<Resource<ImageSource>>>(&newest).await?.into_iter().flatten().next()
                } else {
                    client.find::<Resource<ImageSource>>(&subscription.resource_url(versions.into_iter().chain([version.as_str()]), COMPUTE_API)?).await?
                }
            }
        };
        Ok(source.and_then(|source| source.properties))
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ImageSource {
    #[serde(alias = "purchasePlan")]
    pub plan: Option<Value>,
    pub os_disk_image: Option<DiskImage>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DiskImage {
    pub size_in_bytes: Option<u64>,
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

    fn interfaces(&self) -> Vec<NetworkInterface> {
        let is_primary = |card: &Resource<InterfaceSettings>| card.properties.as_ref().is_some_and(|settings| settings.primary == Some(true));
        self.network_profile.network_interfaces.iter().filter_map(|card| Some(NetworkInterface { id: card.id.clone()?, primary: is_primary(card) })).collect()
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

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Machine {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = VIRTUAL_MACHINES;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    async fn fetch(subscription: &Subscription, id: &str) -> Result<Option<Resource<Value>>, ProviderError> {
        let url = queried(subscription.url(VIRTUAL_MACHINES, id)?, [("$expand", "instanceView")]);
        Ok(subscription.client.resource(&url).await?.map(|native| Resource { id: Some(url.path().to_owned()), ..native }))
    }

    async fn observe(subscription: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let status = native.decode::<Status>()?;
        let interfaces = Interfaces::read(subscription, interface_ids(&native)).await?;
        observed(subscription, native, status.instance_view.as_ref(), &interfaces).await
    }

    fn discover<'scope>(subscription: &'scope Subscription, lookup: Option<Lookup<'_>>) -> Discovery<'scope, Self> {
        observed_with(
            subscription.limits(),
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
        let (network, source) = join(network(subscription, launch, &request, owner), launch.image.source(subscription)).await;
        let body = json!({
            "tags": { (Owner::KEY): owner, "Name": request.name },
            "zones": subscription.zones(),
            "plan": source?.and_then(|source| source.plan),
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

    async fn mark(subscription: &Subscription, machine: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (disks, interfaces) = join(subscription.owned_disks(machine), Interfaces::of(subscription, machine)).await;
        let disks = disks?;
        let interfaces = interfaces?;
        let connected = interfaces.marked().filter(|part| machine.owner.as_ref() == Some(&part.mark)).map(|part| (part.kind, part.id));
        let parts = disks.iter().map(|disk| (DISKS, disk.identity.id.as_str())).chain(connected).chain([(VIRTUAL_MACHINES, machine.identity.id.as_str())]);
        let marks = parts.map(|(kind, id)| mark(subscription, kind, id, owner)).collect::<Vec<_>>();
        MutationBatch::default().then_each(marks).await.map(|sent| sent.operation)
    }

    async fn apply(subscription: &Subscription, machine: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &machine.identity.id;
        match change {
            Change::Power(Power::On) => subscription.act::<Self>(id, "start", &[], request, None).await,
            Change::Power(Power::Cut) => {
                let sent = subscription.act::<Self>(id, "deallocate", &[("forceDeallocate", "true")], request, None).await;
                sent.map_err(|error| match error.status() {
                    Some(StatusCode::CONFLICT) => PROVIDER.refuse(id, Refusal::State("Azure cuts no machine while another operation runs on it")),
                    _ => error,
                })
            }
            Change::Power(Power::Off) if matches!(machine.observed.power, PowerState::ShutDown | PowerState::Suspended) => subscription.act::<Self>(id, "deallocate", &[], request, None).await,
            Change::Power(Power::Off) => subscription.act::<Self>(id, "powerOff", &[], request, None).await,
            Change::Resize(size) => subscription.patch(machine, request, json!({ "properties": { "hardwareProfile": { "vmSize": size.name(PROVIDER)? } } })).await,
            Change::Retain(disposition) => {
                let (current, exclusive) = join(with_disks(subscription, machine), subscription.check_exclusive(machine, Some(*disposition))).await;
                exclusive?;
                let StorageProfile { os_disk, data_disks, rest } = current?.storage_profile;
                let retained =
                    |disk: AttachedDisk, retention| AttachedDisk { delete_option: Some(if retention == DiskRetention::Delete { DeleteOption::Delete } else { DeleteOption::Detach }), ..disk };
                let data_disks = data_disks.into_iter().map(|disk| retained(disk, disposition.data)).collect();
                let storage = StorageProfile { os_disk: retained(os_disk, disposition.boot), data_disks, rest };
                subscription.patch(machine, request, json!({ "properties": { "storageProfile": storage } })).await
            }
        }
    }

    async fn check_removal(subscription: &Subscription, machine: &Observation<Self>) -> Result<(), ProviderError> {
        let (exclusive, interfaces, current) = join3(subscription.check_exclusive(machine, None), Interfaces::of(subscription, machine), with_disks(subscription, machine)).await;
        exclusive?;
        let interfaces = interfaces?;
        let NetworkProfile { network_interfaces } = current?.network_profile;
        let is_deleted = |card: &Resource<InterfaceSettings>| card.properties.as_ref().is_some_and(|settings| settings.delete_option == Some(DeleteOption::Delete));
        let deleted = network_interfaces.iter().filter(|card| is_deleted(card)).filter_map(|card| card.id.as_deref()).collect::<Vec<_>>();
        let foreign = interfaces.marked().find(|part| machine.owner.as_ref() != Some(&part.mark) && deleted.iter().any(|id| is_same(PROVIDER, id, part.card)));
        foreign.map_or(Ok(()), |part| Err(PROVIDER.refuse(part.id, Refusal::Foreign)))
    }
}

impl Logins<Machine> for Subscription {}

impl Orders<Machine> for Subscription {}

async fn mark(subscription: &Subscription, kind: ResourceType, id: &str, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
    subscription.client.tag(&subscription.url(kind, id)?, "Merge", &json!({ (Owner::KEY): owner }), owner).await.map(|()| None)
}

// --- [READS]

fn interface_ids(native: &Resource<Value>) -> BTreeSet<String> { native.decode::<VirtualMachine>().map_or_default(|machine| machine.interfaces().into_iter().map(|interface| interface.id).collect()) }

async fn related(subscription: &Subscription, interfaces: BTreeSet<String>) -> Result<(ResourceIndex<Status>, Interfaces), ProviderError> {
    let url = queried(subscription.resource_url(["providers", VIRTUAL_MACHINES.namespace, VIRTUAL_MACHINES.name], VIRTUAL_MACHINES.version)?, [("statusOnly", "true")]);
    let statuses = subscription.client.rows::<Resource<Status>>(url).try_collect::<ResourceIndex<_>>();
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
    let is_ephemeral = machine.storage_profile.os_disk.diff_disk_settings.is_some();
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
        (_, "stopped") => PowerState::ShutDown,
        (_, "deallocated") => PowerState::Stopped,
        (_, "hibernated") => PowerState::Suspended,
        _ => PowerState::Unknown,
    };
    let hardware = sku.as_ref().map_or_else(Hardware::unknown, ResourceSku::hardware);
    let vcpus = details.get("vCPUsAvailable").and_then(|count| u32::try_from(count.as_u64()?).ok()).filter(|&count| count > 0).or(hardware.vcpus);
    let label = native.tag("Name").filter(|name| !name.is_empty()).map(str::to_owned);
    let local = match sku.as_ref().map(|sku| (sku.nvme_disks(), sku.temporary_disk())) {
        Ok((Some(0), Some(1..))) => LocalStorage::Temporary,
        Ok((Some(0), Some(0) | None)) => LocalStorage::None,
        Ok((Some(1..) | None, _)) | Err(_) => LocalStorage::Data,
    };
    let lifecycle = if is_ephemeral { Lifecycle::Ephemeral } else { Lifecycle::Persistent { local } };
    let observed = Machine { state: state.to_owned(), power, lifecycle, size: Some(size), hardware: Hardware { vcpus, ..hardware }, disks, interfaces: attached, public, private, .. };
    let observation = native.observe(machine.vm_id, observed)?;
    let mut reasons = view.into_iter().flat_map(|view| &view.statuses).filter(|status| status.code.starts_with("ProvisioningState/failed")).filter_map(|status| status.message.as_ref());
    let failure = observation.failure.map(|ended| reasons.find(|reason| !reason.is_empty()).cloned().unwrap_or(ended));
    Ok(Observation { name: label.or(observation.name), ready: observation.ready && power.is_settled(), failure, ..observation })
}

async fn with_disks(subscription: &Subscription, machine: &Observation<Machine>) -> Result<VirtualMachine, ProviderError> {
    let live = current(subscription, machine).await?;
    live.disks().eq(machine.observed.disks.iter().cloned()).ok_or_else(|| PROVIDER.refuse(&machine.identity.id, Refusal::State("the machine's disks changed")))?;
    Ok(live)
}

pub(crate) async fn virtual_machine(subscription: &Subscription, id: &str) -> Result<Option<Observation<VirtualMachine>>, ProviderError> {
    let native = <Machine as Kind<Subscription>>::fetch(subscription, id).await?;
    let decoded = native.map(|native| {
        let machine = native.decode::<VirtualMachine>()?;
        native.observe(machine.vm_id.clone(), machine)
    });
    decoded.transpose()
}

pub(crate) async fn current(subscription: &Subscription, machine: &Observation<Machine>) -> Result<VirtualMachine, ProviderError> {
    machine.confirm(PROVIDER, virtual_machine(subscription, &machine.identity.id).await?).map(|current| current.observed)
}

fn queried<'text>(mut url: Url, query: impl IntoIterator<Item = (&'text str, &'text str)>) -> Url {
    url.query_pairs_mut().extend_pairs(query);
    url
}
