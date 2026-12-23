use core::net::IpAddr;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Request, Url};
use futures::future::{join, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{COMPUTE_API, Client, DISK_API, NETWORK_API, NetworkInterface, Reference, Resource, Revision, identified_url, resource_url};
use zirbana_accounts::http::parse;
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use super::{CreateRequest, DiskDisposition, DiskRetention, Instance, Machine, MachineDisk, MachineProvider, NetworkAttachment, PowerState, Receipt};
use crate::addresses::azure::PublicIp;
use crate::disks::Disk;
use crate::hardware::Hardware;
use crate::offers::{self, Offer};
use crate::resource::{Lookup, Observation, Scope, Submission, is_same};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Azure;

const OWNER_TAG: &str = "owner";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RESOURCE_GROUPS]

#[derive(Debug, Clone, Copy)]
pub(crate) struct ResourceType {
    namespace: &'static str,
    pub(crate) name: &'static str,
    version: &'static str,
}

impl ResourceType {
    pub(crate) const DISKS: Self = Self { namespace: "Microsoft.Compute", name: "disks", version: DISK_API };
    pub(crate) const IMAGES: Self = Self { namespace: "Microsoft.Compute", name: "images", version: COMPUTE_API };
    pub(crate) const NETWORK_INTERFACES: Self = Self { namespace: "Microsoft.Network", name: "networkInterfaces", version: NETWORK_API };
    pub(crate) const PUBLIC_ADDRESSES: Self = Self { namespace: "Microsoft.Network", name: "publicIPAddresses", version: NETWORK_API };
    pub(crate) const SNAPSHOTS: Self = Self { namespace: "Microsoft.Compute", name: "snapshots", version: DISK_API };
    pub(crate) const VIRTUAL_MACHINES: Self = Self { namespace: "Microsoft.Compute", name: "virtualMachines", version: COMPUTE_API };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub subscription: String,
    pub region: String,
    pub zone: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResourceGroup {
    pub client: Client,
    pub location: Location,
    pub name: Option<String>,
}

impl ResourceGroup {
    pub(crate) fn url(&self, kind: ResourceType, lookup: Lookup<'_>) -> Result<Url, ProviderError> {
        match lookup {
            Lookup::Id(id) => identified_url(&self.location.subscription, id, kind.namespace, kind.name, kind.version),
            Lookup::Owner(owner) => {
                let group = self.name.as_deref().ok_or_else(|| refused(lookup, "creating it needs a resource group"))?;
                resource_url(&self.location.subscription, &["resourceGroups", group, "providers", kind.namespace, kind.name, &format!("resource-{}", owner.simple())], kind.version)
            }
        }
    }

    pub(crate) async fn find<P: DeserializeOwned>(&self, kind: ResourceType, lookup: Lookup<'_>) -> Result<Option<(String, Resource<P>)>, ProviderError> {
        let url = self.url(kind, lookup)?;
        let Some(found) = self.client.resource::<P>(&url).await? else { return Ok(None) };
        let is_expected = !matches!(lookup, Lookup::Owner(owner) if tagged_owner(&found) != Some(owner)) && is_same(PROVIDER, found.location.as_deref().unwrap_or_default(), &self.location.region);
        is_expected.then(|| Some((url.path().to_owned(), found))).ok_or_else(|| refused(url.path(), "the resource has another owner or region"))
    }

    pub(crate) async fn create_resource(&self, kind: ResourceType, owner: Uuid, body: &Value) -> Result<Submission, ProviderError> {
        let url = self.url(kind, Lookup::Owner(owner))?;
        let mut settings = json!({ "location": self.location.region, "tags": { (OWNER_TAG): owner } });
        if let (Some(fields), Some(stated)) = (settings.as_object_mut(), body.as_object()) {
            fields.extend(stated.iter().filter(|(_, value)| !value.as_array().is_some_and(Vec::is_empty)).map(|(field, value)| (field.clone(), value.clone())));
        }
        let operation = self.client.change("create the Azure resource", Method::Put, &url, Some(Revision::New), owner, Some(&settings)).await?;
        Ok(Submission::new(url.path(), operation))
    }

    pub(crate) async fn change<T>(&self, kind: ResourceType, method: Method, found: &Observation<T>, request: Uuid, body: Option<&Value>) -> Result<Option<Operation>, ProviderError> {
        let url = self.url(kind, Lookup::Id(&found.identity.id))?;
        self.client.change("change the Azure resource", method, &url, found.revision.as_deref().map(Revision::Match), request, body).await
    }

    pub(crate) async fn command(&self, machine: &str, command: &str, request: Uuid, body: Option<&Value>) -> Result<Option<Operation>, ProviderError> {
        let mut url = self.url(ResourceType::VIRTUAL_MACHINES, Lookup::Id(machine))?;
        url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, machine))?.push(command);
        self.client.change("change the virtual machine", Method::Post, &url, None, request, body).await
    }

    pub(crate) async fn mark(&self, kind: ResourceType, id: &str, owner: Uuid) -> Result<(), ProviderError> {
        self.client.tag(&self.url(kind, Lookup::Id(id))?, "Merge", &json!({ (OWNER_TAG): owner }), owner).await
    }

    pub(crate) fn zones(&self) -> Vec<&str> { self.location.zone.iter().map(String::as_str).collect() }

    pub(crate) async fn virtual_machine(&self, lookup: Lookup<'_>) -> Result<Option<Observation<(Instance, Resource<VirtualMachine>)>>, ProviderError> {
        let mut url = self.url(ResourceType::VIRTUAL_MACHINES, lookup)?;
        let id = url.path().to_owned();
        url.query_pairs_mut().append_pair("$expand", "instanceView");
        let Some(native) = self.client.resource::<VirtualMachine>(&url).await? else { return Ok(None) };
        let missing = || ProviderError::incomplete(PROVIDER, &id);
        let owner = tagged_owner(&native);
        let is_expected = !matches!(lookup, Lookup::Owner(expected) if owner != Some(expected))
            && is_same(PROVIDER, native.location.as_deref().unwrap_or_default(), &self.location.region)
            && self.location.zone.as_ref().is_none_or(|zone| native.zones.contains(zone));
        is_expected.ok_or_else(|| refused(&id, "the virtual machine has another owner, region or zone"))?;
        let machine = native.properties.as_ref().ok_or_else(missing)?;
        let observed = machine.describe().ok_or_else(missing)?;
        let ready = machine.provisioning_state == Some(PollerStatus::Succeeded);
        let (revision, immutable) = (native.etag.clone(), machine.vm_id.clone().ok_or_else(missing)?);
        Ok(Some(Observation { revision, ..Observation::new(&id, immutable, owner, ready, (observed, native)) }))
    }

    async fn native_interface(&self, id: &str) -> Result<Resource<NetworkInterface>, ProviderError> { self.client.get(self.url(ResourceType::NETWORK_INTERFACES, Lookup::Id(id))?).await }
}

#[async_trait(?Send)]
impl Scope for ResourceGroup {
    fn provider(&self) -> Provider { PROVIDER }

    async fn instance(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Instance>>, ProviderError> {
        self.virtual_machine(lookup).await.map(|found| found.map(|found| found.map(|(instance, _)| instance)))
    }

    async fn disk(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> { self.read_disk(lookup).await }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.client.status(operation).await }
}

// --- [MACHINES]

#[derive(Debug, Clone)]
pub struct Machines {
    pub group: ResourceGroup,
    pub size: String,
    pub launch: Option<Launch>,
}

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

#[async_trait(?Send)]
impl MachineProvider for Machines {
    fn create_is_idempotent(&self) -> bool { true }

    fn scope(&self) -> &dyn Scope { &self.group }

    fn matches_size(&self, size: &str, _: &Hardware) -> bool { self.size.eq_ignore_ascii_case(size) }

    async fn read(&self, id: &str) -> Result<Option<Machine>, ProviderError> {
        let Some(Observation { identity, observed: (instance, native), .. }) = self.group.virtual_machine(Lookup::Id(id)).await? else { return Ok(None) };
        let zone = native.zones.into_iter().next();
        let region = native.location.unwrap_or_default();
        let machine = native.properties.ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
        let state = machine.power_state().unwrap_or_default().to_owned();
        let interfaces = join_all(instance.interfaces.iter().sorted_by_key(|interface| !interface.primary).map(async |interface| self.group.native_interface(&interface.id).await));
        let (interfaces, sku) = join(interfaces, offers::azure::sku(&self.group.client, &self.group.location.subscription, &region, &instance.size)).await;
        let interfaces = interfaces.into_iter().collect::<Result<Vec<_>, _>>()?;
        let addresses = interfaces.iter().filter_map(|interface| interface.properties.as_ref()).flat_map(|properties| &properties.ip_configurations).filter_map(|held| held.properties.as_ref());
        let addresses = addresses.sorted_by_key(|held| held.primary != Some(true)).collect::<Vec<_>>();
        let undecoded = || ProviderError::sdk(PROVIDER, "read an assigned IP address");
        let private = addresses.iter().filter_map(|held| held.private_ip_address.as_deref()).filter(|address| !address.contains('/')).unique().map(str::parse::<IpAddr>);
        let public = join_all(addresses.iter().filter_map(|held| held.public_ip_address.as_ref()?.id.as_deref()).map(async |address| {
            let found = self.group.client.get::<Resource<PublicIp>>(self.group.url(ResourceType::PUBLIC_ADDRESSES, Lookup::Id(address))?).await?;
            found.properties.and_then(|properties| properties.ip_address).map(|ip| ip.parse::<IpAddr>()).transpose().map_err(undecoded())
        }))
        .await;
        let hardware = sku.as_ref().map_or_else(Hardware::unknown, |sku| offers::azure::hardware(sku, &region, zone.as_deref()).0);
        let vcpus = machine.hardware_profile.and_then(|profile| profile.details?.vcpus_available).map_or(hardware.vcpus, |count| (count > 0).then_some(count));
        Ok(Some(Machine {
            id: identity.immutable,
            state,
            power: instance.power,
            region,
            zone,
            size: instance.size,
            hardware: Hardware { vcpus, ..hardware },
            public: public.into_iter().filter_map(Result::transpose).collect::<Result<_, _>>()?,
            private: private.collect::<Result<_, _>>().map_err(undecoded())?,
        }))
    }

    async fn offer(&self, at: Timestamp) -> Result<Offer, ProviderError> { offers::azure::read(self, at).await }

    async fn create(&self, request: &CreateRequest<'_>) -> Result<Receipt, ProviderError> {
        let launch = self.launch.as_ref().ok_or_else(|| refused(request.name, "creating a virtual machine needs its launch settings"))?;
        let owner = request.owner;
        let interfaces = self.interfaces(launch, request).await?;
        let image = match &launch.image {
            Image::Id(id) => json!({ "id": id }),
            Image::Marketplace { publisher, offer, sku, version } => json!({ "publisher": publisher, "offer": offer, "sku": sku, "version": version }),
        };
        let body = json!({
            "tags": { (OWNER_TAG): owner, "Name": request.name },
            "zones": self.group.zones(),
            "properties": {
                "hardwareProfile": { "vmSize": self.size },
                "networkProfile": interfaces,
                "storageProfile": { "imageReference": image, "osDisk": { "name": format!("boot-{}", owner.simple()), "createOption": "FromImage", "deleteOption": "Detach" } },
                "osProfile": {
                    "computerName": format!("vm-{}", owner.simple()),
                    "adminUsername": launch.user,
                    "linuxConfiguration": {
                        "disablePasswordAuthentication": true,
                        "ssh": { "publicKeys": [{ "path": format!("/home/{}/.ssh/authorized_keys", launch.user), "keyData": request.public_key }] }
                    }
                }
            }
        });
        let Submission { id, operation } = self.group.create_resource(ResourceType::VIRTUAL_MACHINES, owner, &body).await?;
        Ok(Receipt { id, immutable: None, owner, operation, awaiting: None })
    }

    async fn adopt(&self, machine: &Observation<Instance>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.group.mark(ResourceType::VIRTUAL_MACHINES, &machine.identity.id, owner).await.map(|()| None)
    }

    async fn set_power(&self, machine: &Observation<Instance>, running: bool, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &machine.identity.id;
        (running || machine.observed.disks.iter().all(|disk| disk.id.is_some())).ok_or_else(|| refused(id, "stopping it would lose its ephemeral boot disk"))?;
        self.group.command(id, if running { "start" } else { "deallocate" }, request, None).await
    }

    async fn resize(&self, machine: &Observation<Instance>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let body = json!({ "properties": { "hardwareProfile": { "vmSize": self.size } } });
        self.group.change(ResourceType::VIRTUAL_MACHINES, Method::Patch, machine, request, Some(&body)).await
    }

    async fn retain_disks(&self, machine: &Observation<Instance>, retention: DiskDisposition, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &machine.identity.id;
        machine.observed.disks.iter().all(|disk| disk.id.is_some() || disk.retention == retention.for_disk(disk)).ok_or_else(|| refused(id, "deleting it deletes its ephemeral boot disk"))?;
        let response = self.group.client.send(Request::new(self.group.url(ResourceType::VIRTUAL_MACHINES, Lookup::Id(id))?, Method::Get)).await?;
        let mut body: Value = parse(response.body().as_ref()).map_err(ProviderError::sdk(PROVIDER, "read the virtual machine's disks"))?;
        let mut storage = body.pointer_mut("/properties/storageProfile").map(Value::take).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
        let state = |disk: &mut Value, wanted| {
            let option = match wanted {
                DiskRetention::Delete => "Delete",
                DiskRetention::Retain => "Detach",
            };
            disk.as_object_mut().map(|fields| fields.insert("deleteOption".to_owned(), option.into()))
        };
        storage.get_mut("osDisk").and_then(|disk| state(disk, retention.boot));
        storage.get_mut("dataDisks").and_then(Value::as_array_mut).into_iter().flatten().for_each(|disk| drop(state(disk, retention.data)));
        self.group.change(ResourceType::VIRTUAL_MACHINES, Method::Patch, machine, request, Some(&json!({ "properties": { "storageProfile": storage } }))).await
    }

    async fn delete(&self, machine: &Observation<Instance>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Some(Observation { owner, observed: (_, native), .. }) = self.group.virtual_machine(Lookup::Id(&machine.identity.id)).await? else { return Ok(None) };
        let attached = native.properties.and_then(|properties| properties.network_profile).map_or_default(|profile| profile.network_interfaces);
        let deleted =
            attached.into_iter().filter(|interface| interface.properties.as_ref().is_some_and(|settings| settings.delete_option.as_deref() == Some("Delete"))).filter_map(|interface| interface.id);
        join_all(deleted.map(async |id| {
            let held = self.group.native_interface(&id).await?;
            (tagged_owner(&held) == owner).ok_or_else(|| refused(&id, "deleting the virtual machine would delete a network interface of another owner"))
        }))
        .await
        .into_iter()
        .collect::<Result<(), _>>()?;
        self.group.change(ResourceType::VIRTUAL_MACHINES, Method::Delete, machine, request, None).await
    }
}

impl Machines {
    async fn interfaces(&self, launch: &Launch, request: &CreateRequest<'_>) -> Result<Value, ProviderError> {
        match (&launch.network_interface, request.network) {
            (Some(id), network) => {
                self.check_interface(id, network).await?;
                Ok(json!({ "networkInterfaces": [{ "id": id, "properties": { "primary": true, "deleteOption": "Detach" } }] }))
            }
            (None, Some(network)) => {
                let (owner, tags) = (request.owner.simple(), json!({ (OWNER_TAG): request.owner }));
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
            (None, None) => Err(refused(request.name, "a virtual machine needs a network, or the ID of a network interface")),
        }
    }

    async fn check_interface(&self, id: &str, network: Option<&NetworkAttachment>) -> Result<(), ProviderError> {
        let interface = self.group.native_interface(id).await?;
        let connects = |subnet: &str| {
            let configurations = interface.properties.iter().flat_map(|properties| &properties.ip_configurations);
            configurations.filter_map(|held| held.properties.as_ref()?.subnet.as_ref()?.id.as_deref()).any(|connected| connected.eq_ignore_ascii_case(subnet))
        };
        let forwards = || interface.properties.as_ref().is_some_and(|properties| properties.enable_ip_forwarding == Some(true));
        let is_usable = interface.location.as_deref().is_some_and(|region| region.eq_ignore_ascii_case(&self.group.location.region))
            && network.is_none_or(|network| connects(&network.subnet) && (!network.ip_forwarding || forwards()));
        is_usable.ok_or_else(|| refused(id, "the network interface is in another region or subnet, or forwards no traffic"))
    }
}

// --- [ANSWERS]

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VirtualMachine {
    vm_id: Option<String>,
    provisioning_state: Option<PollerStatus>,
    hardware_profile: Option<HardwareProfile>,
    network_profile: Option<NetworkProfile>,
    storage_profile: Option<StorageProfile>,
    pub instance_view: Option<InstanceView>,
}

impl VirtualMachine {
    fn power_state(&self) -> Option<&str> { self.instance_view.as_ref()?.power() }

    fn describe(&self) -> Option<Instance> {
        let storage = self.storage_profile.as_ref()?;
        let interfaces = self.network_profile.iter().flat_map(|profile| &profile.network_interfaces);
        let interfaces = interfaces
            .filter_map(|interface| Some(super::NetworkInterface { id: interface.id.clone()?, primary: interface.properties.as_ref().is_some_and(|settings| settings.primary == Some(true)) }));
        Some(Instance {
            size: self.hardware_profile.as_ref()?.size.clone()?,
            hardware: Hardware::default(),
            power: match self.power_state().unwrap_or_default() {
                "starting" => PowerState::Starting,
                "running" => PowerState::Running,
                "stopping" | "deallocating" => PowerState::Stopping,
                "stopped" => PowerState::Halted,
                "deallocated" => PowerState::Stopped,
                _ => PowerState::Unknown,
            },
            disks: core::iter::once(storage.os_disk.as_ref()?).chain(&storage.data_disks).map(AttachedDisk::describe).collect(),
            interfaces: interfaces.collect(),
        })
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

pub(crate) fn tagged_owner<P>(found: &Resource<P>) -> Option<Uuid> { found.tag(OWNER_TAG)?.parse().ok() }

pub(crate) fn refused(resource: impl core::fmt::Display, reason: &'static str) -> ProviderError { ProviderError::configuration(PROVIDER, resource, reason) }
