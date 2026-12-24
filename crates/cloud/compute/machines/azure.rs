use core::future::ready;
use core::net::IpAddr;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Request as Call};
use futures::future::{join, join_all};
use futures::{StreamExt, TryStreamExt};
use itertools::Itertools;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{COMPUTE_API, DISK_API, NETWORK_API, NetworkInterface, Reference, Resource, ResourceType, Subscription};
use zirbana_accounts::http::parse;
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Replay, Scope, Submission, Supplier};

use super::{Change, DiskRetention, Machine, MachineDisk, NetworkAttachment, Power, PowerState, Request};
use crate::addresses::azure::PublicIp;
use crate::disks::{check_exclusive, gibibytes};
use crate::hardware::Hardware;
use crate::offers;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Azure;

pub(crate) const DISKS: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "disks", version: DISK_API };
pub(crate) const IMAGES: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "images", version: COMPUTE_API };
pub(crate) const NETWORK_INTERFACES: ResourceType = ResourceType { namespace: "Microsoft.Network", name: "networkInterfaces", version: NETWORK_API };
pub(crate) const PUBLIC_ADDRESSES: ResourceType = ResourceType { namespace: "Microsoft.Network", name: "publicIPAddresses", version: NETWORK_API };
pub(crate) const SNAPSHOTS: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "snapshots", version: DISK_API };
const VIRTUAL_MACHINES: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "virtualMachines", version: COMPUTE_API };

pub(crate) const CONCURRENT_READS: usize = 16;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Launch {
    pub image: Image,
    pub network_interface: Option<String>,
    pub private: bool,
    pub user: String,
}

#[derive(Debug, Clone)]
pub enum Image {
    Id(String),
    Marketplace { publisher: String, offer: String, sku: String, version: String },
}

// --- [ANSWERS]

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VirtualMachine {
    vm_id: Option<String>,
    provisioning_state: Option<PollerStatus>,
    hardware_profile: Option<HardwareProfile>,
    network_profile: Option<NetworkProfile>,
    storage_profile: Option<StorageProfile>,
    instance_view: Option<InstanceView>,
}

impl VirtualMachine {
    fn power(&self) -> PowerState {
        match self.instance_view.as_ref().and_then(InstanceView::power).unwrap_or_default() {
            "starting" => PowerState::Starting,
            "running" => PowerState::Running,
            "stopping" | "deallocating" => PowerState::Stopping,
            "stopped" => PowerState::Halted,
            "deallocated" => PowerState::Stopped,
            _ => PowerState::Unknown,
        }
    }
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NetworkProfile {
    #[serde(default)]
    network_interfaces: Vec<Resource<InterfaceSettings>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InterfaceSettings {
    primary: Option<bool>,
    delete_option: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StorageProfile {
    os_disk: Option<AttachedDisk>,
    #[serde(default)]
    data_disks: Vec<AttachedDisk>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AttachedDisk {
    lun: Option<u32>,
    managed_disk: Option<Reference>,
    delete_option: Option<String>,
    diff_disk_settings: Option<Value>,
}

impl AttachedDisk {
    fn describe(&self) -> MachineDisk {
        let is_ephemeral = self.diff_disk_settings.is_some();
        MachineDisk {
            id: self.managed_disk.as_ref().filter(|_| !is_ephemeral).and_then(|managed| managed.id.clone()),
            interface: self.lun.map(|lun| lun.to_string()),
            retention: if is_ephemeral || self.delete_option.as_deref() == Some("Delete") { DiskRetention::Delete } else { DiskRetention::Retain },
            boot: self.lun.is_none(),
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
    fn power(&self) -> Option<&str> { self.codes().find_map(|code| code.strip_prefix("PowerState/")) }

    pub(crate) fn is_generalized(&self) -> bool { self.codes().contains("OSState/generalized") }

    fn codes(&self) -> impl Iterator<Item = &str> { self.statuses.iter().filter_map(|status| status.code.as_deref()) }
}

#[derive(Deserialize)]
struct InstanceStatus {
    code: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Machine> for Subscription {
    fn list(&self) -> Discovery<'_, Machine> {
        let read = async move |id: String| Supplier::<Machine>::find(self, Lookup::Id(&id)).await;
        let ids = self.list::<IgnoredAny>(VIRTUAL_MACHINES).try_filter_map(|machine| ready(Ok(machine.id)));
        ids.map_ok(read).try_buffered(CONCURRENT_READS).try_filter_map(|found| ready(Ok(found))).boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Machine>>, ProviderError> {
        match self.find::<VirtualMachine>(VIRTUAL_MACHINES, lookup, Some(("$expand", "instanceView"))).await? {
            Some(native) => observe(self, native).await.map(Some),
            None => Ok(None),
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        let interfaces = interfaces(self, launch, &request, owner).await?;
        let image = match &launch.image {
            Image::Id(id) => json!({ "id": id }),
            Image::Marketplace { publisher, offer, sku, version } => json!({ "publisher": publisher, "offer": offer, "sku": sku, "version": version }),
        };
        let boot = json!({
            "name": Lookup::Owner(owner).name("boot"),
            "createOption": "FromImage",
            "deleteOption": "Detach",
            "diskSizeGB": request.boot.bytes.map(|bytes| gibibytes::<u32>(PROVIDER, bytes)).transpose()?,
            "managedDisk": request.boot.kind.map(|kind| json!({ "storageAccountType": kind.name })),
        });
        let name = Lookup::Owner(owner).name("vm");
        let body = json!({
            "tags": { (Owner::KEY): owner, "Name": request.name },
            "zones": self.zones(),
            "properties": {
                "hardwareProfile": { "vmSize": request.size.name(PROVIDER)? },
                "networkProfile": interfaces,
                "storageProfile": { "imageReference": image, "osDisk": boot },
                "osProfile": {
                    "computerName": name,
                    "adminUsername": launch.user,
                    "linuxConfiguration": {
                        "disablePasswordAuthentication": true,
                        "ssh": { "publicKeys": [{ "path": format!("/home/{}/.ssh/authorized_keys", launch.user), "keyData": request.public_key }] }
                    }
                }
            }
        });
        self.create(VIRTUAL_MACHINES, &Lookup::Owner(owner).name("resource"), owner, body).await
    }

    async fn mark(&self, found: &Observation<Machine>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { self.mark(VIRTUAL_MACHINES, &found.identity.id, owner).await }

    async fn apply(&self, found: &Observation<Machine>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        match change {
            Change::Power(Power::On) => command(self, id, "start", request, None).await,
            Change::Power(Power::Off) => {
                let keeps_boot = found.observed.disks.iter().all(|disk| disk.id.is_some());
                keeps_boot.ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("stopping it would lose its ephemeral boot disk")))?;
                command(self, id, "deallocate", request, None).await
            }
            Change::Power(Power::Cut) => Err(PROVIDER.refuse(id, Refusal::Unsupported("Azure releases a machine only after it shuts down"))),
            Change::Resize(size) => {
                let body = json!({ "properties": { "hardwareProfile": { "vmSize": size.name(PROVIDER)? } } });
                self.change(VIRTUAL_MACHINES, Method::Patch, found, request, Some(&body)).await
            }
            Change::Retain(disposition) => {
                check_exclusive(self, found, Some(*disposition)).await?;
                let is_kept = found.observed.disks.iter().all(|disk| disk.id.is_some() || disk.retention == disposition.for_disk(disk));
                is_kept.ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("deleting it deletes its ephemeral boot disk")))?;
                let response = self.client.send(Call::new(self.url(VIRTUAL_MACHINES, id)?, Method::Get)).await?;
                let mut body: Value = parse(response.body().as_ref()).map_err(ProviderError::sdk(PROVIDER, "read the virtual machine's disks"))?;
                let mut storage = body.pointer_mut("/properties/storageProfile").map(Value::take).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
                let state = |disk: &mut Value, wanted| {
                    let option = match wanted {
                        DiskRetention::Delete => "Delete",
                        DiskRetention::Retain => "Detach",
                    };
                    disk.as_object_mut().map(|fields| fields.insert("deleteOption".to_owned(), option.into()))
                };
                storage.get_mut("osDisk").and_then(|disk| state(disk, disposition.boot));
                storage.get_mut("dataDisks").and_then(Value::as_array_mut).into_iter().flatten().for_each(|disk| drop(state(disk, disposition.data)));
                self.change(VIRTUAL_MACHINES, Method::Patch, found, request, Some(&json!({ "properties": { "storageProfile": storage } }))).await
            }
        }
    }

    async fn delete(&self, found: &Observation<Machine>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        check_exclusive(self, found, None).await?;
        let Some(native) = self.find::<VirtualMachine>(VIRTUAL_MACHINES, Lookup::Id(&found.identity.id), None).await? else { return Ok(None) };
        let attached = native.properties.and_then(|properties| properties.network_profile).map_or_default(|profile| profile.network_interfaces);
        let is_deleted = |interface: &Resource<InterfaceSettings>| interface.properties.as_ref().is_some_and(|settings| settings.delete_option.as_deref() == Some("Delete"));
        let deleted = attached.into_iter().filter(is_deleted).filter_map(|interface| interface.id);
        let checks = deleted.map(async |id| {
            let held = native_interface(self, &id).await?;
            (held.owner() == found.owner).ok_or_else(|| PROVIDER.refuse(&id, Refusal::Foreign))
        });
        join_all(checks).await.into_iter().collect::<Result<(), _>>()?;
        self.change(VIRTUAL_MACHINES, Method::Delete, found, request, None).await
    }
}

pub(crate) async fn command(subscription: &Subscription, machine: &str, command: &str, request: Uuid, body: Option<&Value>) -> Result<Option<Operation>, ProviderError> {
    let mut url = subscription.url(VIRTUAL_MACHINES, machine)?;
    url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, machine))?.push(command);
    subscription.client.change("change the virtual machine", Method::Post, &url, None, request, body).await
}

pub(crate) async fn instance_view(subscription: &Subscription, id: &str) -> Result<Option<InstanceView>, ProviderError> {
    let native = subscription.find::<VirtualMachine>(VIRTUAL_MACHINES, Lookup::Id(id), Some(("$expand", "instanceView"))).await?;
    Ok(native.and_then(|native| native.properties?.instance_view))
}

async fn native_interface(subscription: &Subscription, id: &str) -> Result<Resource<NetworkInterface>, ProviderError> { subscription.client.get(subscription.url(NETWORK_INTERFACES, id)?).await }

async fn observe(subscription: &Subscription, native: Resource<VirtualMachine>) -> Result<Observation<Machine>, ProviderError> {
    let missing = || ProviderError::incomplete(PROVIDER, native.id.as_deref().unwrap_or("a virtual machine"));
    let machine = native.properties.as_ref().ok_or_else(missing)?;
    let size = machine.hardware_profile.as_ref().and_then(|profile| profile.size.clone()).ok_or_else(missing)?;
    let storage = machine.storage_profile.as_ref().ok_or_else(missing)?;
    let region = native.location.as_deref().unwrap_or_default();
    let attached = machine.network_profile.iter().flat_map(|profile| &profile.network_interfaces);
    let attached = attached.filter_map(|held| Some(super::NetworkInterface { id: held.id.clone()?, primary: held.properties.as_ref().is_some_and(|settings| settings.primary == Some(true)) }));
    let attached = attached.collect::<Vec<_>>();
    let interfaces = join_all(attached.iter().sorted_by_key(|interface| !interface.primary).map(async |interface| native_interface(subscription, &interface.id).await));
    let (interfaces, sku) = join(interfaces, offers::azure::sku(&subscription.client, &subscription.id, region, &size)).await;
    let interfaces = interfaces.into_iter().collect::<Result<Vec<_>, _>>()?;
    let configurations = interfaces.iter().filter_map(|interface| interface.properties.as_ref()).flat_map(|properties| &properties.ip_configurations).filter_map(|held| held.properties.as_ref());
    let configurations = configurations.sorted_by_key(|held| held.primary != Some(true)).collect::<Vec<_>>();
    let undecoded = || ProviderError::sdk(PROVIDER, "read an assigned IP address");
    let public = join_all(configurations.iter().filter_map(|held| held.public_ip_address.as_ref()?.id.as_deref()).map(async |address| {
        let found = subscription.client.get::<Resource<PublicIp>>(subscription.url(PUBLIC_ADDRESSES, address)?).await?;
        found.properties.and_then(|properties| properties.ip_address).map(|ip| ip.parse::<IpAddr>()).transpose().map_err(undecoded())
    }));
    let public = public.await.into_iter().filter_map(Result::transpose).collect::<Result<_, _>>()?;
    let private = configurations.iter().filter_map(|held| held.private_ip_address.as_deref()).filter(|address| !address.contains('/')).unique().map(str::parse::<IpAddr>);
    let private = private.collect::<Result<_, _>>().map_err(undecoded())?;
    let hardware = sku.as_ref().map_or_else(Hardware::unknown, |sku| offers::azure::hardware(sku, region, native.zones.first().map(String::as_str)).0);
    let vcpus = machine.hardware_profile.as_ref().and_then(|profile| profile.details.as_ref()?.vcpus_available).map_or(hardware.vcpus, |count| (count > 0).then_some(count));
    let power = machine.power();
    let disks = core::iter::once(storage.os_disk.as_ref().ok_or_else(missing)?).chain(&storage.data_disks).map(AttachedDisk::describe).collect();
    let state = machine.instance_view.as_ref().and_then(InstanceView::power).unwrap_or_default().to_owned();
    let observed = Machine { state, power, size, hardware: Hardware { vcpus, ..hardware }, disks, interfaces: attached, public, private };
    let found = native.observe(|_, held| Some((held.vm_id.clone()?, held.provisioning_state.clone(), observed)))?;
    Ok(Observation { ready: found.ready && power.is_settled(), ..found })
}

async fn interfaces(subscription: &Subscription, launch: &Launch, request: &Request<'_>, owner: Uuid) -> Result<Value, ProviderError> {
    match (&launch.network_interface, request.network) {
        (Some(id), network) => {
            check_interface(subscription, id, network).await?;
            Ok(json!({ "networkInterfaces": [{ "id": id, "properties": { "primary": true, "deleteOption": "Detach" } }] }))
        }
        (None, Some(network)) => {
            let (owner, tags) = (owner.simple(), json!({ (Owner::KEY): owner }));
            let mut address = json!({ "primary": true, "subnet": { "id": network.subnet } });
            if let (false, Some(settings)) = (launch.private, address.as_object_mut()) {
                let public = json!({
                    "name": format!("address-{owner}"),
                    "tags": tags,
                    "sku": { "name": "Standard", "tier": "Regional" },
                    "properties": { "deleteOption": "Delete", "publicIPAllocationMethod": "Static" }
                });
                settings.insert("publicIPAddressConfiguration".to_owned(), public);
            }
            let settings = json!({
                "primary": true,
                "deleteOption": "Delete",
                "enableIPForwarding": network.ip_forwarding,
                "ipConfigurations": [{ "name": "primary", "properties": address }]
            });
            Ok(json!({ "networkApiVersion": "2022-11-01", "networkInterfaceConfigurations": [{ "name": format!("interface-{owner}"), "tags": tags, "properties": settings }] }))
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
