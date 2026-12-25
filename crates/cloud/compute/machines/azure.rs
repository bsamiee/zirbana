use core::iter;
use core::net::IpAddr;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Url};
use futures::future::{join_all, join3};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{COMPUTE_API, NETWORK_API, NetworkInterface, Resource, ResourceType, Subscription};
use zirbana_accounts::rest::{Kind, Rest};
use zirbana_accounts::{Observation, Operation, Owner, Provider, ProviderError, Refusal, Scope, Submission};

use super::{Change, DiskDisposition, DiskRetention, Machine, MachineDisk, NetworkAttachment, Power, PowerState, Request};
use crate::addresses::azure::{PUBLIC_ADDRESSES, PublicIp};
use crate::disks::check_exclusive;
use crate::hardware::Hardware;
use crate::offers;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Azure;

const VIRTUAL_MACHINES: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "virtualMachines", version: COMPUTE_API };
pub(crate) const NETWORK_INTERFACES: ResourceType = ResourceType { namespace: "Microsoft.Network", name: "networkInterfaces", version: NETWORK_API };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub image: Image,
    pub network_interface: Option<String>,
    pub private: bool,
    pub user: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Image {
    Id(String),
    Marketplace { publisher: String, offer: String, sku: String, version: String },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VirtualMachine {
    vm_id: Option<String>,
    provisioning_state: Option<PollerStatus>,
    hardware_profile: Option<HardwareProfile>,
    #[serde(default)]
    network_profile: NetworkProfile,
    storage_profile: StorageProfile,
}

#[derive(Deserialize)]
struct HardwareProfile {
    #[serde(rename = "vmSize")]
    size: Option<String>,
    #[serde(rename = "vmSizeProperties")]
    details: Option<SizeDetails>,
}

#[derive(Deserialize)]
struct SizeDetails {
    #[serde(rename = "vCPUsAvailable")]
    vcpus_available: Option<u32>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct NetworkProfile {
    network_interfaces: Vec<Resource<InterfaceSettings>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InterfaceSettings {
    primary: Option<bool>,
    delete_option: Option<DeleteOption>,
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
    fn disks(self) -> impl Iterator<Item = MachineDisk> { iter::once(self.os_disk).chain(self.data_disks).map(MachineDisk::from) }

    fn retained(self, disposition: DiskDisposition) -> Self {
        let kept = |disk: AttachedDisk, retention| AttachedDisk { delete_option: Some(if retention == DiskRetention::Delete { DeleteOption::Delete } else { DeleteOption::Detach }), ..disk };
        Self { os_disk: kept(self.os_disk, disposition.boot), data_disks: self.data_disks.into_iter().map(|disk| kept(disk, disposition.data)).collect(), rest: self.rest }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AttachedDisk {
    lun: Option<u32>,
    managed_disk: Option<Resource<Value>>,
    delete_option: Option<DeleteOption>,
    diff_disk_settings: Option<Value>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

#[derive(PartialEq, Eq, Deserialize, Serialize)]
enum DeleteOption {
    Delete,
    #[serde(other)]
    Detach,
}

impl From<AttachedDisk> for MachineDisk {
    fn from(disk: AttachedDisk) -> Self {
        let is_ephemeral = disk.diff_disk_settings.is_some();
        Self {
            id: disk.managed_disk.filter(|_| !is_ephemeral).and_then(|managed| managed.id),
            interface: disk.lun.map(|lun| lun.to_string()),
            retention: if is_ephemeral || disk.delete_option == Some(DeleteOption::Delete) { DiskRetention::Delete } else { DiskRetention::Retain },
            boot: disk.lun.is_none(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstanceView {
    pub hyper_v_generation: Option<String>,
    #[serde(default)]
    statuses: Vec<InstanceStatus>,
}

impl InstanceView {
    pub(crate) fn is_generalized(&self) -> bool { self.codes().contains("OSState/generalized") }

    fn codes(&self) -> impl Iterator<Item = &str> { self.statuses.iter().filter_map(|status| status.code.as_deref()) }
}

#[derive(Deserialize)]
struct InstanceStatus {
    code: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Machine {
    const ENDPOINT: ResourceType = VIRTUAL_MACHINES;

    async fn observe(subscription: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let machine = native.decode::<VirtualMachine>()?;
        let (size, details) = machine.hardware_profile.and_then(|profile| Some((profile.size?, profile.details))).ok_or_else(|| native.incomplete())?;
        let attached = machine.network_profile.network_interfaces.into_iter();
        let attached = attached.filter_map(|held| Some(super::NetworkInterface { id: held.id?, primary: held.properties.is_some_and(|settings| settings.primary == Some(true)) }));
        let attached = attached.collect::<Vec<_>>();
        let region = native.location.as_deref().unwrap_or_default();
        let (view, addresses, sku) =
            join3(instance_view(subscription, native.path()?), addresses(subscription, &attached), offers::azure::sku(&subscription.client, &subscription.id, region, &size)).await;
        let ((public, private), view) = (addresses?, view?);
        let state = view.iter().flat_map(InstanceView::codes).find_map(|code| code.strip_prefix("PowerState/")).unwrap_or_default().to_owned();
        let power = match state.as_str() {
            "starting" => PowerState::Starting,
            "running" => PowerState::Running,
            "stopping" | "deallocating" => PowerState::Stopping,
            "stopped" => PowerState::Halted,
            "deallocated" => PowerState::Stopped,
            _ => PowerState::Unknown,
        };
        let hardware = sku.as_ref().map_or_else(Hardware::unknown, |sku| offers::azure::hardware(sku, region, native.zones.iter().flatten().next().map(String::as_str)).0);
        let vcpus = details.and_then(|details| details.vcpus_available).map_or(hardware.vcpus, |count| (count > 0).then_some(count));
        let observed = Self { state, power, size, hardware: Hardware { vcpus, ..hardware }, disks: machine.storage_profile.disks().collect(), interfaces: attached, public, private };
        let found = native.observe(machine.vm_id, machine.provisioning_state.as_ref(), observed)?;
        Ok(Observation { ready: found.ready && power.is_settled(), ..found })
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        let image = match &launch.image {
            Image::Id(id) => json!({ "id": id }),
            Image::Marketplace { publisher, offer, sku, version } => json!({ "publisher": publisher, "offer": offer, "sku": sku, "version": version }),
        };
        let body = json!({
            "tags": { (Owner::KEY): owner, "Name": request.name },
            "zones": subscription.zones(),
            "properties": {
                "hardwareProfile": { "vmSize": request.size.name(PROVIDER)? },
                "networkProfile": interfaces(subscription, launch, &request, owner).await?,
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
                    "linuxConfiguration": {
                        "disablePasswordAuthentication": true,
                        "ssh": { "publicKeys": [{ "path": format!("/home/{}/.ssh/authorized_keys", launch.user), "keyData": request.public_key }] }
                    }
                }
            }
        });
        subscription.put::<Self>(&Owner::name("resource", owner), owner, body).await
    }

    async fn apply(subscription: &Subscription, found: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        match change {
            Change::Power(Power::On) => command(subscription, id, "start", request, None).await,
            Change::Power(Power::Off) => {
                let keeps_boot = found.observed.disks.iter().all(|disk| disk.id.is_some());
                keeps_boot.ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("stopping it would lose its ephemeral boot disk")))?;
                command(subscription, id, "deallocate", request, None).await
            }
            Change::Power(Power::Cut) => Err(PROVIDER.refuse(id, Refusal::Unsupported("Azure releases a machine only after it shuts down"))),
            Change::Resize(size) => subscription.patch(found, request, json!({ "properties": { "hardwareProfile": { "vmSize": size.name(PROVIDER)? } } })).await,
            Change::Retain(disposition) => {
                check_exclusive(subscription, found, Some(*disposition)).await?;
                let is_kept = found.observed.disks.iter().all(|disk| disk.id.is_some() || disk.retention == disposition.for_disk(disk));
                is_kept.ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("deleting it deletes its ephemeral boot disk")))?;
                let storage = virtual_machine(subscription, id).await?.storage_profile.retained(*disposition);
                subscription.patch(found, request, json!({ "properties": { "storageProfile": storage } })).await
            }
        }
    }

    async fn delete(subscription: &Subscription, found: &Observation<Self>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        check_exclusive(subscription, found, None).await?;
        let attached = virtual_machine(subscription, &found.identity.id).await?.network_profile.network_interfaces.into_iter();
        let deleted = attached.filter(|held| held.properties.as_ref().is_some_and(|settings| settings.delete_option == Some(DeleteOption::Delete))).filter_map(|held| held.id);
        let checks = deleted.map(async |id| {
            let mark = native_interface(subscription, &id).await?.tag(Owner::KEY).map(|mark| Owner::from(mark.to_owned()));
            (mark == found.owner).ok_or_else(|| PROVIDER.refuse(&id, Refusal::Foreign))
        });
        join_all(checks).await.into_iter().collect::<Result<(), _>>()?;
        subscription.erase(<Self as Kind<Subscription>>::ENDPOINT, &found.identity.id, found.revision.as_deref(), request).await
    }
}

pub(crate) async fn command(subscription: &Subscription, machine: &str, command: &str, request: Uuid, body: Option<&Value>) -> Result<Option<Operation>, ProviderError> {
    subscription.client.change(Method::Post, &child(subscription, machine, command)?, None, request, body).await
}

pub(crate) async fn instance_view(subscription: &Subscription, id: &str) -> Result<Option<InstanceView>, ProviderError> { subscription.client.find(&child(subscription, id, "instanceView")?).await }

fn child(subscription: &Subscription, machine: &str, name: &str) -> Result<Url, ProviderError> {
    let mut url = subscription.url(VIRTUAL_MACHINES, machine)?;
    url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, machine))?.push(name);
    Ok(url)
}

pub(crate) async fn disks_of(subscription: &Subscription, id: &str) -> Result<Vec<MachineDisk>, ProviderError> {
    Ok(find(subscription, id).await?.into_iter().flat_map(|machine| machine.storage_profile.disks()).collect())
}

async fn virtual_machine(subscription: &Subscription, id: &str) -> Result<VirtualMachine, ProviderError> { find(subscription, id).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent)) }

async fn find(subscription: &Subscription, id: &str) -> Result<Option<VirtualMachine>, ProviderError> {
    Ok(subscription.client.find::<Resource<VirtualMachine>>(&subscription.url(VIRTUAL_MACHINES, id)?).await?.and_then(|native| native.properties))
}

async fn addresses(subscription: &Subscription, attached: &[super::NetworkInterface]) -> Result<(Vec<IpAddr>, Vec<IpAddr>), ProviderError> {
    let interfaces = join_all(attached.iter().sorted_by_key(|interface| !interface.primary).map(async |interface| native_interface(subscription, &interface.id).await));
    let interfaces = interfaces.await.into_iter().collect::<Result<Vec<_>, _>>()?;
    let configurations = interfaces.into_iter().filter_map(|interface| interface.properties).flat_map(|settings| settings.ip_configurations).filter_map(|held| held.properties);
    let configurations = configurations.sorted_by_key(|held| held.primary != Some(true)).collect::<Vec<_>>();
    let public = join_all(configurations.iter().filter_map(|held| held.public_ip_address.as_ref()?.id.as_deref()).map(async |address| {
        let found = subscription.client.get::<Resource<PublicIp>>(subscription.url(PUBLIC_ADDRESSES, address)?).await?;
        Ok::<_, ProviderError>(found.properties.and_then(|properties| properties.ip_address))
    }));
    let private = configurations.iter().filter_map(|held| held.private_ip_address.as_deref()).filter(|address| !address.contains('/')).unique().map(str::parse::<IpAddr>);
    let private = private.collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "read an assigned IP address"))?;
    Ok((public.await.into_iter().filter_map(Result::transpose).collect::<Result<_, _>>()?, private))
}

async fn native_interface(subscription: &Subscription, id: &str) -> Result<Resource<NetworkInterface>, ProviderError> { subscription.client.get(subscription.url(NETWORK_INTERFACES, id)?).await }

async fn interfaces(subscription: &Subscription, launch: &Launch, request: &Request<'_>, owner: Uuid) -> Result<Value, ProviderError> {
    match (&launch.network_interface, request.network) {
        (Some(id), network) => {
            check_interface(subscription, id, network).await?;
            Ok(json!({ "networkInterfaces": [{ "id": id, "properties": { "primary": true, "deleteOption": "Detach" } }] }))
        }
        (None, Some(network)) => {
            let tags = json!({ (Owner::KEY): owner });
            let public = (!launch.private).then(|| {
                json!({
                    "name": Owner::name("address", owner),
                    "tags": tags,
                    "sku": { "name": "Standard", "tier": "Regional" },
                    "properties": { "deleteOption": "Delete", "publicIPAllocationMethod": "Static" }
                })
            });
            let address = json!({ "primary": true, "subnet": { "id": network.subnet }, "publicIPAddressConfiguration": public });
            let settings = json!({
                "primary": true,
                "deleteOption": "Delete",
                "enableIPForwarding": network.ip_forwarding,
                "ipConfigurations": [{ "name": "primary", "properties": address }]
            });
            Ok(json!({ "networkApiVersion": "2022-11-01", "networkInterfaceConfigurations": [{ "name": Owner::name("interface", owner), "tags": tags, "properties": settings }] }))
        }
        (None, None) => Err(PROVIDER.refuse(request.name, "a virtual machine needs a network, or the ID of a network interface")),
    }
}

async fn check_interface(subscription: &Subscription, id: &str, network: Option<&NetworkAttachment>) -> Result<(), ProviderError> {
    let interface = native_interface(subscription, id).await?;
    let connects = |subnet: &str| {
        let configurations = interface.properties.iter().flat_map(|properties| &properties.ip_configurations);
        configurations.filter_map(|held| held.properties.as_ref()?.subnet.as_ref()?.id.as_deref()).any(|connected| connected.eq_ignore_ascii_case(subnet))
    };
    let forwards = || interface.properties.as_ref().is_some_and(|properties| properties.enable_ip_forwarding == Some(true));
    let is_usable = interface.location.as_deref().is_some_and(|region| subscription.location().region.as_ref().is_none_or(|selected| region.eq_ignore_ascii_case(selected)))
        && network.is_none_or(|network| connects(&network.subnet) && (!network.ip_forwarding || forwards()));
    is_usable.ok_or_else(|| PROVIDER.refuse(id, "the network interface is in another region or subnet, or forwards no traffic"))
}
