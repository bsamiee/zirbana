use core::net::IpAddr;

use azure_core::http::headers::ETAG;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, RawResponse, Request, StatusCode, Url};
use futures::future::{join, join_all};
use itertools::Itertools;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{COMPUTE_API, Client, DISK_API, NETWORK_API, NetworkInterface, Operation, Reference, Resource, Revision, identified_url, resource_url};
use zirbana_accounts::http::parse;
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{Change, CreateRequest, DiskRetention, Machine, MachineIdentity, NetworkAttachment, PowerState, Receipt};
use crate::hardware::Hardware;
use crate::offers::azure::{Skus, hardware};
use crate::resource::{self, Submitted};
use crate::{addresses, disks};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const OWNER_TAG: &str = "owner";

const INTERFACE_API: &str = "2022-11-01";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SCOPE]

#[derive(Debug, Clone, Copy)]
pub(crate) struct ResourceType {
    namespace: &'static str,
    name: &'static str,
    version: &'static str,
}

impl ResourceType {
    pub(crate) const DISKS: Self = Self { namespace: "Microsoft.Compute", name: "disks", version: DISK_API };
    pub(crate) const IMAGES: Self = Self { namespace: "Microsoft.Compute", name: "images", version: COMPUTE_API };
    pub(crate) const NETWORK_INTERFACES: Self = Self { namespace: "Microsoft.Network", name: "networkInterfaces", version: NETWORK_API };
    pub(crate) const PUBLIC_ADDRESSES: Self = Self { namespace: "Microsoft.Network", name: "publicIPAddresses", version: NETWORK_API };
    pub(crate) const SNAPSHOTS: Self = Self { namespace: "Microsoft.Compute", name: "snapshots", version: DISK_API };
    pub(crate) const VIRTUAL_MACHINES: Self = Self { namespace: "Microsoft.Compute", name: "virtualMachines", version: COMPUTE_API };

    pub(crate) fn url(self, location: &Location, id: &str) -> Result<Url, ProviderError> { identified_url(&location.subscription, id, self.namespace, self.name, self.version) }

    fn owned_url(self, location: &Location, resource_group: &str, owner: Uuid) -> Result<Url, ProviderError> {
        resource_url(&location.subscription, &["resourceGroups", resource_group, "providers", self.namespace, self.name, &format!("resource-{}", owner.simple())], self.version)
    }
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
    pub name: String,
}

impl ResourceGroup {
    pub(crate) fn url(&self, kind: ResourceType, id: &str) -> Result<Url, ProviderError> { kind.url(&self.location, id) }

    pub(crate) fn owned_url(&self, kind: ResourceType, owner: Uuid) -> Result<Url, ProviderError> { kind.owned_url(&self.location, &self.name, owner) }

    pub(crate) async fn recover<P: DeserializeOwned>(&self, kind: ResourceType, owner: Uuid, is_related: impl FnOnce(&P) -> bool) -> Result<Option<Resource<P>>, ProviderError> {
        let url = self.owned_url(kind, owner)?;
        let found: Option<Resource<P>> = self.client.find(&url).await?;
        found
            .map(|found| {
                (owns(&url, owner, &found) && found.properties.as_ref().is_some_and(is_related))
                    .then_some(found)
                    .ok_or_else(|| ProviderError::configuration(Provider::Azure, url.path(), "it has a different owner or source"))
            })
            .transpose()
    }

    pub(crate) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { Progress::from_operation(operation.is_finished(&self.client).await) }
}

// --- [MACHINES]

#[derive(Debug, Clone)]
pub struct Machines {
    pub(crate) client: Client,
    pub(crate) skus: Skus,
    pub(crate) location: Location,
    pub(crate) size: String,
}

impl Machines {
    #[must_use]
    pub const fn new(client: Client, skus: Skus, location: Location, size: String) -> Self { Self { client, skus, location, size } }

    pub(crate) fn matches_size(&self, machine: &Machine) -> bool { self.size.eq_ignore_ascii_case(&machine.size) }

    pub(crate) async fn read(&self, id: &str) -> Result<Option<Machine>, ProviderError> {
        let missing = |field| ProviderError::sdk(Provider::Azure, "read the virtual machine")(format!("{id} did not report {field}"));
        let Some(found) = describe(&self.client, &machine_url(&self.location, id)?).await? else { return Ok(None) };
        same_id(found.id.as_deref(), Some(id)).ok_or_else(|| missing("the requested resource ID"))?;
        let machine = found.properties.ok_or_else(|| missing("its properties"))?;
        let state = machine.power_state().filter(|state| !state.is_empty()).ok_or_else(|| missing("a single power state"))?.to_owned();
        let immutable = machine.vm_id.filter(|identifier| !identifier.is_empty()).ok_or_else(|| missing("its immutable VM ID"))?;
        let profile = machine.hardware_profile.ok_or_else(|| missing("its hardware profile"))?;
        let size = profile.size.filter(|size| !size.is_empty()).ok_or_else(|| missing("its VM size"))?;
        let interfaces = machine
            .network_profile
            .into_iter()
            .flat_map(|network| network.network_interfaces)
            .sorted_by_key(|reference| reference.properties.as_ref().is_none_or(|properties| properties.primary != Some(true)))
            .map(|reference| reference.id.ok_or_else(|| missing("an attached network interface's resource ID")))
            .collect::<Result<Vec<_>, _>>()?;
        let interfaces = related(
            "read attached virtual machine network interfaces",
            interfaces.into_iter().unique_by(|identifier| identifier.to_ascii_lowercase()).map(async |identifier| self.interface(&identifier).await),
        );
        let region = found.location.ok_or_else(|| missing("its region"))?;
        let zone = found.zones.into_iter().next();
        let (interfaces, sku) = join(interfaces, self.skus.find(&self.client, &self.location.subscription, &region, &size)).await;
        let hardware = sku.as_ref().map_or_else(Hardware::unknown, |sku| hardware(sku, &region, zone.as_deref()).0);
        let vcpus = match profile.details.and_then(|details| details.vcpus_available) {
            Some(count) => (count != 0).then_some(count),
            None => hardware.vcpus,
        };
        let configurations = interfaces?
            .into_iter()
            .filter_map(|interface| interface.properties)
            .flat_map(|properties| properties.ip_configurations.into_iter().filter_map(|configuration| configuration.properties).sorted_by_key(|configuration| configuration.primary != Some(true)))
            .collect::<Vec<_>>();
        let parse_ip = |address: &str| address.parse::<IpAddr>().map_err(ProviderError::sdk(Provider::Azure, "read an assigned IP address"));
        let private = configurations
            .iter()
            .filter_map(|configuration| configuration.private_ip_address.as_deref())
            .filter(|address| !address.contains('/'))
            .unique()
            .map(parse_ip)
            .collect::<Result<Vec<_>, _>>()?;
        let public = configurations
            .into_iter()
            .filter_map(|configuration| configuration.public_ip_address)
            .map(|address| address.id.ok_or_else(|| missing("an attached public IP address's resource ID")))
            .collect::<Result<Vec<_>, _>>()?;
        let public = related(
            "read virtual machine public IP resources",
            public.into_iter().unique_by(|identifier| identifier.to_ascii_lowercase()).map(async |identifier| {
                let url = ResourceType::PUBLIC_ADDRESSES.url(&self.location, &identifier)?;
                let address = self.client.get::<Resource<addresses::azure::PublicIp>>(url).await?;
                address.properties.and_then(|properties| properties.ip_address).as_deref().map(parse_ip).transpose()
            }),
        )
        .await?
        .into_iter()
        .flatten()
        .unique()
        .collect();
        let power = match state.as_str() {
            "running" => PowerState::Running,
            "stopped" => PowerState::Stopped,
            "deallocated" => PowerState::Deallocated,
            "starting" | "stopping" | "deallocating" => PowerState::Transitioning,
            _ => PowerState::Unknown,
        };
        Ok(Some(Machine { id: immutable, state, power, region, zone, size, hardware: Hardware { vcpus, ..hardware }, public, private }))
    }

    pub(crate) async fn create(&self, launch: &Launch, request: &CreateRequest<'_>, public_key: &str) -> Result<Receipt, ProviderError> {
        let &CreateRequest { name, owner, network, .. } = request;
        let url = ResourceType::VIRTUAL_MACHINES.owned_url(&self.location, &launch.resource_group, owner)?;
        let interfaces = self.interfaces(launch, owner, network).await?;
        let image = match &launch.image {
            Image::Id(id) => json!({ "id": id }),
            Image::Marketplace { publisher, offer, sku, version } => json!({ "publisher": publisher, "offer": offer, "sku": sku, "version": version }),
        };
        let mut settings = json!({
            "location": self.location.region,
            "tags": { (OWNER_TAG): owner, "Name": name },
            "properties": {
                "hardwareProfile": { "vmSize": self.size },
                "networkProfile": interfaces,
                "storageProfile": { "imageReference": image, "osDisk": { "name": format!("boot-{}", owner.simple()), "createOption": "FromImage", "deleteOption": "Detach" } },
                "osProfile": {
                    "computerName": machine_name(owner),
                    "adminUsername": launch.user,
                    "linuxConfiguration": {
                        "disablePasswordAuthentication": true,
                        "ssh": { "publicKeys": [{ "path": format!("/home/{}/.ssh/authorized_keys", launch.user), "keyData": public_key }] }
                    }
                }
            }
        });
        if let (Some(zone), Some(fields)) = (&self.location.zone, settings.as_object_mut()) {
            fields.insert("zones".to_owned(), json!([zone]));
        }
        let response = self.client.mutate("create the Azure virtual machine", Method::Put, &url, Some(Revision::New), Some(owner), Some(&settings)).await?;
        let immutable = parse::<Resource<VirtualMachine>>(response.body().as_ref())
            .ok()
            .filter(|machine| owns(&url, owner, machine))
            .and_then(|machine| machine.properties?.vm_id)
            .filter(|vm_id| !vm_id.is_empty());
        let operation = operation_of(&url, &url, &response, true).map_err(ProviderError::unconfirmed)?;
        Ok(Receipt { id: url.path().to_owned(), owner, immutable, operation: operation.map(resource::Operation::Azure) })
    }

    pub(crate) async fn recover(&self, launch: &Launch, request: &CreateRequest<'_>, held: Option<&Receipt>) -> Result<Option<Receipt>, ProviderError> {
        let owner = request.owner;
        let url = ResourceType::VIRTUAL_MACHINES.owned_url(&self.location, &launch.resource_group, owner)?;
        let found = self
            .client
            .find::<Resource<VirtualMachine>>(&url)
            .await?
            .map(|machine| {
                require_owner(&url, owner, &machine)?;
                let immutable = machine.properties.and_then(|properties| properties.vm_id);
                Ok::<_, ProviderError>(Receipt { id: url.path().to_owned(), owner, immutable, operation: Some(resource::Operation::Azure(Operation::Resource(url.to_string()))) })
            })
            .transpose()?;
        Ok(Receipt::recovered(held, found))
    }

    pub(crate) async fn is_created(&self, creation: &Receipt) -> Result<bool, ProviderError> {
        let url = machine_url(&self.location, &creation.id)?;
        let progress = match &creation.operation {
            Some(operation) => self.status(operation.try_into()?).await?,
            None => Progress::Finished,
        };
        match progress {
            Progress::Finished => Ok(true),
            Progress::Pending => Ok(false),
            Progress::Expired => match describe(&self.client, &url).await? {
                None => Ok(false),
                Some(machine) => {
                    let actual = machine.properties.as_ref().and_then(|properties| properties.vm_id.as_deref());
                    (owns(&url, creation.owner, &machine) && creation.immutable.as_deref().is_none_or(|expected| same_id(actual, Some(expected))))
                        .ok_or_else(|| ProviderError::sdk(Provider::Azure, "observe the virtual machine's creation")(creation.id.clone()))?;
                    match machine.properties.and_then(|properties| properties.provisioning_state) {
                        Some(PollerStatus::Succeeded) => Ok(true),
                        Some(PollerStatus::Failed | PollerStatus::Canceled) => Err(ProviderError::sdk(Provider::Azure, "complete the virtual machine's creation")(creation.id.clone())),
                        _ => Ok(false),
                    }
                }
            },
        }
    }

    pub(crate) async fn adopt(&self, machine: MachineIdentity<'_>, request: Uuid) -> Result<Submitted, ProviderError> {
        let id = machine.id;
        let owner = machine.owner(Provider::Azure)?.to_string();
        let url = machine_url(&self.location, id)?;
        let found = existing(&self.client, &self.location, machine).await?;
        match found.tag(OWNER_TAG) {
            Some(held) if held == owner => Ok(Submitted::unchanged(id)),
            Some(held) => Err(ProviderError::sdk(Provider::Azure, "adopt the virtual machine")(format!("{id} already has recorded owner {held}"))),
            None => {
                let mut tags = found.tags.unwrap_or_default();
                tags.insert(OWNER_TAG.to_owned(), owner);
                self.patch(&url, found.etag.as_deref(), &json!({ "tags": tags }), request).await
            }
        }
    }

    pub(crate) async fn is_adopted(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> {
        let owner = machine.owner(Provider::Azure)?.to_string();
        existing(&self.client, &self.location, machine).await.map(|found| found.tag(OWNER_TAG) == Some(owner.as_str()))
    }

    pub(crate) async fn update(&self, machine: MachineIdentity<'_>, change: Change, request: Uuid) -> Result<Submitted, ProviderError> {
        machine.owner(Provider::Azure)?;
        match change {
            Change::Power(running) => self.power(machine, running, request).await,
            Change::Resize => self.resize(machine, request).await,
            Change::DiskRetention(retention) => self.retain_disks(machine, retention, request).await,
        }
    }

    async fn power(&self, machine: MachineIdentity<'_>, running: bool, request: Uuid) -> Result<Submitted, ProviderError> {
        let id = machine.id;
        let url = machine_url(&self.location, id)?;
        let found = owned(&self.client, &self.location, machine).await?;
        let properties = found.properties.as_ref();
        let state = properties.and_then(VirtualMachine::power_state);
        let persistent = properties.and_then(|properties| properties.storage_profile.as_ref()?.os_disk.as_ref()).is_some_and(|disk| disk.diff_disk_settings.is_none());
        let action = match (state, running) {
            (Some("running" | "starting"), true) | (Some("deallocated" | "deallocating"), false) => return Ok(Submitted::unchanged(id)),
            (Some("stopped" | "deallocated"), true) => "start",
            (Some("running" | "stopped"), false) if persistent => "deallocate",
            (Some("running" | "stopped"), false) =>
                return Err(ProviderError::sdk(Provider::Azure, "preserve the virtual machine's operating system disk")(format!("{id} has ephemeral or unreported boot storage"))),
            _ => return Err(ProviderError::sdk(Provider::Azure, "change virtual machine power state")(format!("{id} is {state:?}"))),
        };
        let mut command = url.clone();
        command.path_segments_mut().map_err(|()| ProviderError::sdk(Provider::Azure, "address the virtual machine power operation")(url.to_string()))?.push(action);
        let response = self.client.mutate("change virtual machine power state", Method::Post, &command, None, Some(request), None::<&Value>).await?;
        submitted(id, &command, &url, &response, false)
    }

    async fn resize(&self, machine: MachineIdentity<'_>, request: Uuid) -> Result<Submitted, ProviderError> {
        let id = machine.id;
        let found = owned(&self.client, &self.location, machine).await?;
        let properties = found.properties.as_ref().ok_or_else(|| ProviderError::sdk(Provider::Azure, "read the virtual machine's hardware and power")(id.to_owned()))?;
        let size = properties.hardware_profile.as_ref().and_then(|profile| profile.size.as_deref());
        match (size, properties.power_state()) {
            (Some(size), _) if size.eq_ignore_ascii_case(&self.size) => Ok(Submitted::unchanged(id)),
            (_, Some("deallocated")) => {
                let update = json!({ "properties": { "hardwareProfile": { "vmSize": self.size } } });
                self.patch(&machine_url(&self.location, id)?, found.etag.as_deref(), &update, request).await
            }
            (_, state) => Err(ProviderError::sdk(Provider::Azure, "resize the virtual machine")(format!("{id} must be deallocated, found {state:?}"))),
        }
    }

    async fn retain_disks(&self, machine: MachineIdentity<'_>, retention: DiskRetention, request: Uuid) -> Result<Submitted, ProviderError> {
        let id = machine.id;
        let url = machine_url(&self.location, id)?;
        let response = match self.client.send(Request::new(url.clone(), Method::Get)).await {
            Err(error) if error.http_status() == Some(StatusCode::NotFound) => return Ok(Submitted::unchanged(id)),
            response => response.map_err(ProviderError::sdk(Provider::Azure, "load disk settings for the virtual machine"))?,
        };
        let mut body: Value = parse(response.body().as_ref()).map_err(ProviderError::sdk(Provider::Azure, "read disk settings for the virtual machine"))?;
        let found = Resource::<VirtualMachine>::deserialize(&body).map_err(ProviderError::sdk(Provider::Azure, "decode the virtual machine's disk settings"))?;
        require_identity(&self.location, machine, &found)?;
        require_owner(&url, machine.owner(Provider::Azure)?, &found)?;
        let storage = self.check_disks(machine, retention, &found).await?;
        if has_retention(storage, retention) {
            return Ok(Submitted::unchanged(id));
        }
        let revision = found.etag.as_deref().or_else(|| response.headers().get_optional_str(&ETAG));
        let mut settings =
            body.pointer_mut("/properties/storageProfile").map(Value::take).ok_or_else(|| ProviderError::sdk(Provider::Azure, "read the virtual machine's storage profile")(id.to_owned()))?;
        let malformed = || ProviderError::sdk(Provider::Azure, "read the virtual machine's disk retention")(id.to_owned());
        let edit = |disk: &mut Value| disk.as_object_mut().ok_or_else(malformed).map(|fields| drop(fields.insert("deleteOption".to_owned(), json!(delete_option(retention)))));
        edit(settings.get_mut("osDisk").ok_or_else(malformed)?)?;
        if let Some(data) = settings.get_mut("dataDisks").and_then(Value::as_array_mut) {
            data.iter_mut().try_for_each(edit)?;
        }
        self.patch(&url, revision, &json!({ "properties": { "storageProfile": settings } }), request).await
    }

    pub(crate) async fn delete(&self, machine: MachineIdentity<'_>, retention: DiskRetention, request: Uuid) -> Result<Submitted, ProviderError> {
        let id = machine.id;
        let owner = machine.owner(Provider::Azure)?;
        let url = machine_url(&self.location, id)?;
        let Some(found) = describe(&self.client, &url).await? else { return Ok(Submitted::unchanged(id)) };
        require_identity(&self.location, machine, &found)?;
        require_owner(&url, owner, &found)?;
        let storage = self.check_disks(machine, retention, &found).await?;
        let properties = found.properties.as_ref();
        (properties.and_then(VirtualMachine::power_state) == Some("deallocated") && has_retention(storage, retention))
            .ok_or_else(|| ProviderError::sdk(Provider::Azure, "delete the virtual machine")(format!("{id} must be deallocated with its disks configured for {retention:?}")))?;
        let attached = properties.and_then(|properties| properties.network_profile.as_ref()).map_or(&[][..], |profile| &profile.network_interfaces);
        let deleted = attached.iter().filter(|interface| interface.properties.as_ref().and_then(|settings| settings.delete_option.as_deref()) == Some("Delete"));
        related(
            "read the network interfaces deleted with the virtual machine",
            deleted.map(async |interface| {
                let held = self.interface(interface.id.as_deref().unwrap_or_default()).await?;
                (tagged_owner(&held) == Some(owner)).ok_or_else(|| ProviderError::configuration(Provider::Azure, id, "deleting it would delete a network interface of another owner"))
            }),
        )
        .await?;
        let response = self.client.mutate("delete the deallocated virtual machine", Method::Delete, &url, found.etag.as_deref().map(Revision::Match), Some(request), None::<&Value>).await?;
        submitted(id, &url, &url, &response, false)
    }

    pub(crate) async fn is_deleted(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> {
        let owner = machine.owner(Provider::Azure)?;
        let url = machine_url(&self.location, machine.id)?;
        match describe(&self.client, &url).await? {
            None => Ok(true),
            Some(found) => {
                require_identity(&self.location, machine, &found)?;
                require_owner(&url, owner, &found).map(|()| false)
            }
        }
    }

    pub(crate) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { Progress::from_operation(operation.is_finished(&self.client).await) }

    async fn patch(&self, url: &Url, etag: Option<&str>, update: &Value, request: Uuid) -> Result<Submitted, ProviderError> {
        let etag = etag.ok_or_else(|| ProviderError::sdk(Provider::Azure, "update the same virtual machine")(format!("{} has no ETag", url.path())))?;
        let response = self.client.mutate("update the virtual machine", Method::Patch, url, Some(Revision::Match(etag)), Some(request), Some(update)).await?;
        submitted(url.path(), url, url, &response, true)
    }

    async fn interface(&self, id: &str) -> Result<Resource<NetworkInterface>, ProviderError> { self.client.get(ResourceType::NETWORK_INTERFACES.url(&self.location, id)?).await }

    async fn interfaces(&self, launch: &Launch, owner: Uuid, network: Option<&NetworkAttachment>) -> Result<Value, ProviderError> {
        match (&launch.network_interface, network) {
            (Some(id), network) => {
                self.check_interface(id, network).await?;
                Ok(json!({ "networkInterfaces": [{ "id": id, "properties": { "primary": true, "deleteOption": "Detach" } }] }))
            }
            (None, Some(network)) => {
                let tags = json!({ (OWNER_TAG): owner });
                let mut address = json!({ "name": "primary", "properties": { "primary": true, "subnet": { "id": network.subnet } } });
                if let (false, Some(settings)) = (launch.private, address.pointer_mut("/properties").and_then(Value::as_object_mut)) {
                    let public = json!({
                        "name": format!("address-{}", owner.simple()),
                        "tags": tags,
                        "sku": { "name": "Standard", "tier": "Regional" },
                        "properties": { "deleteOption": "Delete", "publicIPAllocationMethod": "Static" }
                    });
                    settings.insert("publicIPAddressConfiguration".to_owned(), public);
                }
                Ok(json!({
                    "networkApiVersion": INTERFACE_API,
                    "networkInterfaceConfigurations": [{
                        "name": format!("interface-{}", owner.simple()),
                        "tags": tags,
                        "properties": { "primary": true, "deleteOption": "Delete", "enableIPForwarding": network.ip_forwarding, "ipConfigurations": [address] }
                    }]
                }))
            }
            (None, None) => Err(ProviderError::configuration(Provider::Azure, machine_name(owner), "a virtual machine needs a network, or the ID of a network interface")),
        }
    }

    async fn check_interface(&self, id: &str, network: Option<&NetworkAttachment>) -> Result<(), ProviderError> {
        let interface = self.interface(id).await?;
        let properties = interface.properties.as_ref();
        let forwarding = network.is_some_and(|network| network.ip_forwarding);
        let connects = |subnet: &str| {
            properties.is_some_and(|properties| {
                properties
                    .ip_configurations
                    .iter()
                    .any(|configuration| configuration.properties.as_ref().and_then(|settings| settings.subnet.as_ref()?.id.as_deref()).is_some_and(|connected| connected.eq_ignore_ascii_case(subnet)))
            })
        };
        (same_id(interface.location.as_deref(), Some(&self.location.region))
            && same_id(interface.id.as_deref(), Some(id))
            && (!forwarding || properties.and_then(|properties| properties.enable_ip_forwarding) == Some(true))
            && network.is_none_or(|network| connects(&network.subnet)))
        .ok_or_else(|| {
            ProviderError::sdk(Provider::Azure, "match the Azure virtual machine's network interface")(format!(
                "{id} cannot supply subnet {:?} or required forwarding {forwarding} in {}",
                network.map(|network| network.subnet.as_str()),
                self.location.region
            ))
        })
    }

    async fn check_disks<'machine>(&self, machine: MachineIdentity<'_>, retention: DiskRetention, found: &'machine Resource<VirtualMachine>) -> Result<&'machine StorageProfile, ProviderError> {
        let id = machine.id;
        let error = ProviderError::sdk(Provider::Azure, "identify the virtual machine disks affected by deletion");
        let storage = found.properties.as_ref().and_then(|properties| properties.storage_profile.as_ref()).ok_or_else(|| error(format!("{id} omitted its storage profile")))?;
        let boot = storage.os_disk.as_ref().filter(|disk| disk.diff_disk_settings.is_none()).ok_or_else(|| error(format!("{id} has ephemeral or unreported boot storage")))?;
        let boot_id = boot.managed_disk.as_ref().and_then(|disk| disk.id.as_deref()).ok_or_else(|| error(format!("{id} did not identify its managed boot disk")))?;
        if retention == DiskRetention::Delete {
            let owner = machine.owner(Provider::Azure)?.to_string();
            let from_image = same_id(boot.create_option.as_deref(), Some("FromImage"));
            let ids = core::iter::once(Some((boot_id, from_image))).chain(storage.data_disks.iter().map(|disk| disk.id().map(|data| (data, false))));
            join_all(ids.map(async |disk| {
                let (disk, created_with_machine) = disk.ok_or_else(|| error(format!("{id} has an attachment without a reported managed disk ID")))?;
                let held = self.client.get::<Resource<disks::azure::ManagedDisk>>(ResourceType::DISKS.url(&self.location, disk)?).await?;
                (same_id(held.id.as_deref(), Some(disk))
                    && same_id(held.managed_by.as_deref(), Some(id))
                    && held.managed_by_extended.iter().all(|attached| attached.eq_ignore_ascii_case(id))
                    && held.properties.as_ref().is_some_and(|properties| properties.unique_id.is_some())
                    && (created_with_machine || held.tag(OWNER_TAG) == Some(owner.as_str())))
                .ok_or_else(|| error(format!("{disk} is missing, shared, or has another owner")))
            }))
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        }
        Ok(storage)
    }
}

// --- [REQUESTS]

#[derive(Debug, Clone)]
pub struct Launch {
    pub resource_group: String,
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
pub(crate) struct VirtualMachine {
    vm_id: Option<String>,
    provisioning_state: Option<PollerStatus>,
    hardware_profile: Option<HardwareProfile>,
    pub network_profile: Option<NetworkProfile>,
    pub storage_profile: Option<StorageProfile>,
    instance_view: Option<InstanceView>,
}

impl VirtualMachine {
    fn power_state(&self) -> Option<&str> { self.instance_view.as_ref()?.statuses.iter().filter_map(|status| status.code.as_deref()?.strip_prefix("PowerState/")).unique().exactly_one().ok() }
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
pub(crate) struct NetworkProfile {
    #[serde(default)]
    pub network_interfaces: Vec<InterfaceReference>,
}

#[derive(Deserialize)]
pub(crate) struct InterfaceReference {
    pub id: Option<String>,
    pub properties: Option<InterfaceSettings>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InterfaceSettings {
    pub primary: Option<bool>,
    delete_option: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StorageProfile {
    os_disk: Option<BootDisk>,
    #[serde(default)]
    pub data_disks: Vec<DataDisk>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BootDisk {
    managed_disk: Option<Reference>,
    create_option: Option<String>,
    delete_option: Option<String>,
    diff_disk_settings: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DataDisk {
    pub lun: i32,
    managed_disk: Option<Reference>,
    pub delete_option: Option<String>,
}

impl DataDisk {
    pub(crate) fn id(&self) -> Option<&str> { self.managed_disk.as_ref()?.id.as_deref() }
}

#[derive(Deserialize)]
struct InstanceView {
    #[serde(default)]
    statuses: Vec<InstanceStatus>,
}

#[derive(Deserialize)]
struct InstanceStatus {
    code: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [VIRTUAL_MACHINES]

pub(crate) fn machine_url(location: &Location, id: &str) -> Result<Url, ProviderError> { ResourceType::VIRTUAL_MACHINES.url(location, id) }

fn machine_name(owner: Uuid) -> String { format!("vm-{}", owner.simple()) }

async fn describe(client: &Client, url: &Url) -> Result<Option<Resource<VirtualMachine>>, ProviderError> {
    let mut expanded = url.clone();
    expanded.query_pairs_mut().append_pair("$expand", "instanceView");
    let response = match client.send(Request::new(expanded, Method::Get)).await {
        Err(error) if error.http_status() == Some(StatusCode::NotFound) => return Ok(None),
        response => response.map_err(ProviderError::sdk(Provider::Azure, "observe the virtual machine"))?,
    };
    let found: Resource<VirtualMachine> = parse(response.body().as_ref()).map_err(ProviderError::sdk(Provider::Azure, "decode the virtual machine"))?;
    let etag = found.etag.clone().or_else(|| response.headers().get_optional_str(&ETAG).map(str::to_owned));
    Ok(Some(Resource { etag, ..found }))
}

async fn existing(client: &Client, location: &Location, machine: MachineIdentity<'_>) -> Result<Resource<VirtualMachine>, ProviderError> {
    let found = describe(client, &machine_url(location, machine.id)?).await?.ok_or_else(|| ProviderError::configuration(Provider::Azure, machine.id, "the virtual machine does not exist"))?;
    require_identity(location, machine, &found)?;
    Ok(found)
}

pub(crate) async fn owned(client: &Client, location: &Location, machine: MachineIdentity<'_>) -> Result<Resource<VirtualMachine>, ProviderError> {
    let found = existing(client, location, machine).await?;
    machine.owner.map(|owner| require_owner(&machine_url(location, machine.id)?, owner, &found)).transpose()?;
    Ok(found)
}

fn require_identity(location: &Location, machine: MachineIdentity<'_>, found: &Resource<VirtualMachine>) -> Result<(), ProviderError> {
    let actual = found.properties.as_ref().and_then(|properties| properties.vm_id.as_deref());
    (same_id(actual, Some(machine.immutable))
        && same_id(found.id.as_deref(), Some(machine.id))
        && same_id(found.location.as_deref(), Some(&location.region))
        && location.zone.as_ref().is_none_or(|zone| found.zones.contains(zone)))
    .ok_or_else(|| {
        ProviderError::sdk(Provider::Azure, "identify the virtual machine")(format!(
            "{} reported VM ID {actual:?} in {:?} and zones {:?}, expected {} in {} and zone {:?}",
            machine.id, found.location, found.zones, machine.immutable, location.region, location.zone
        ))
    })
}

fn require_owner(url: &Url, owner: Uuid, found: &Resource<VirtualMachine>) -> Result<(), ProviderError> {
    owns(url, owner, found).ok_or_else(|| ProviderError::sdk(Provider::Azure, "observe virtual machine ownership")(format!("{} does not belong to {owner}", url.path())))
}

const fn delete_option(retention: DiskRetention) -> &'static str {
    match retention {
        DiskRetention::Retain => "Detach",
        DiskRetention::Delete => "Delete",
    }
}

fn has_retention(storage: &StorageProfile, retention: DiskRetention) -> bool {
    let wanted = Some(delete_option(retention));
    storage.os_disk.as_ref().is_some_and(|disk| disk.delete_option.as_deref() == wanted) && storage.data_disks.iter().all(|disk| disk.delete_option.as_deref() == wanted)
}

async fn related<T>(operation: &'static str, requests: impl IntoIterator<Item = impl Future<Output = Result<T, ProviderError>>>) -> Result<Vec<T>, ProviderError> {
    let (values, mut failures): (Vec<_>, Vec<_>) = join_all(requests).await.into_iter().partition_result();
    match failures.pop() {
        None => Ok(values),
        Some(error) if failures.is_empty() => Err(error),
        Some(last) => Err(ProviderError::sdk(Provider::Azure, operation)(failures.into_iter().chain([last]).format("; ").to_string())),
    }
}

// --- [RESOURCES]

pub(crate) fn operation_of(request: &Url, resource: &Url, response: &RawResponse, polls_resource: bool) -> Result<Option<Operation>, ProviderError> {
    let operation = Operation::from_response(request, response)?
        .filter(|operation| polls_resource || request == resource || !matches!(operation, Operation::Resource(_)))
        .or_else(|| polls_resource.then(|| Operation::Resource(resource.to_string())));
    (response.status() != StatusCode::Accepted || operation.is_some())
        .ok_or_else(|| ProviderError::sdk(Provider::Azure, "read the Azure operation")(format!("{request} accepted an operation without a polling URL")))?;
    Ok(operation)
}

pub(crate) fn submitted(id: &str, request: &Url, resource: &Url, response: &RawResponse, polls_resource: bool) -> Result<Submitted, ProviderError> {
    operation_of(request, resource, response, polls_resource).map(|operation| Submitted::new(id, operation.map(resource::Operation::Azure))).map_err(ProviderError::unconfirmed)
}

pub(crate) fn recovered(url: &Url) -> Submitted { Submitted::new(url.path(), Some(resource::Operation::Azure(Operation::Resource(url.to_string())))) }

pub(crate) async fn create_resource(client: &Client, url: &Url, settings: &Value, owner: Uuid) -> Result<Submitted, ProviderError> {
    let response = client.mutate("create the Azure resource", Method::Put, url, Some(Revision::New), Some(owner), Some(settings)).await?;
    submitted(url.path(), url, url, &response, true)
}

pub(crate) async fn delete_resource(client: &Client, id: &str, url: &Url, revision: Option<&str>, request: Uuid) -> Result<Submitted, ProviderError> {
    match client.mutate("delete the owned Azure resource", Method::Delete, url, revision.map(Revision::Match), Some(request), None::<&Value>).await {
        Err(error) if error.status() == Some(reqwest::StatusCode::NOT_FOUND) => Ok(Submitted::unchanged(id)),
        response => submitted(id, url, url, &response?, false),
    }
}

pub(crate) fn owns<P>(url: &Url, owner: Uuid, found: &Resource<P>) -> bool { same_id(found.id.as_deref(), Some(url.path())) && tagged_owner(found) == Some(owner) }

pub(crate) fn tagged_owner<P>(found: &Resource<P>) -> Option<Uuid> { found.tag(OWNER_TAG)?.parse().ok() }

pub(crate) const fn same_id(left: Option<&str>, right: Option<&str>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
        (None, None) => true,
        _ => false,
    }
}

pub(crate) fn require_region(actual: Option<&str>, region: &str) -> Result<(), ProviderError> {
    actual
        .is_some_and(|actual| actual.eq_ignore_ascii_case(region))
        .ok_or_else(|| ProviderError::sdk(Provider::Azure, "locate the Azure resource")(format!("found region {}, expected {region}", actual.unwrap_or("none"))))
}

pub(crate) fn omitted(field: &str) -> ProviderError { ProviderError::sdk(Provider::Azure, "observe the Azure resource")(format!("the response omitted {field}")) }
