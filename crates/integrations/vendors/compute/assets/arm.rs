use azure_mgmt_compute::models::{CreationData, DataDisksToAttach, DeleteOption, Disk, DiskProperties, Image, Snapshot, creation_data};
use azure_mgmt_network::models::{IpAllocationMethod, IpVersion, NetworkInterface, ProvisioningState, PublicIpAddress, PublicIpAddressPropertiesFormat, PublicIpAddressSku, public_ip_address_sku};
use futures::future::try_join_all;
use itertools::Itertools;
use serde::de::DeserializeOwned;
use uuid::Uuid;
use zirbana_document::provider::azure::VirtualMachine;
use zirbana_document::machine::assets::{AddressFamily, DiskSlot};

use super::{Attachment, Change, Details, Lookup, Object, Receipt, Resource, gibibytes, resource};
use crate::account::Provider;
use crate::azure::ResourceManager;
use crate::compute::azure::{self, COMPUTE_API, NETWORK_API, addresses, arm, storage, vm_url};
use crate::compute::{ALLOCATION_LABEL, AllocationError, lifecycle};
use crate::error::{VendorsError, sdk};

pub(super) async fn find(manager: &ResourceManager, spec: &VirtualMachine, group: &str, object: Object<'_>, lookup: Lookup<'_>) -> Result<Option<Resource>, VendorsError> {
    let location = (spec.subscription.as_str(), group);
    match object {
        Object::Disk => {
            let found = match lookup {
                Lookup::Native(id) => compute(manager, spec, id, "disks", storage::DISK_API).await?,
                Lookup::Attempt(attempt) => storage::recover_volume(manager, location, attempt).await?,
            };
            match found {
                Some(found) => describe_disk(manager, spec, found).await.map(Some),
                None => Ok(None),
            }
        }
        Object::Snapshot { disk } =>
            lookup
                .observe(
                    async |id| compute(manager, spec, id, "snapshots", storage::DISK_API).await,
                    async |attempt| match disk {
                        Some(disk) => storage::recover_snapshot(manager, location, &disk.id, attempt).await,
                        None => Ok(None),
                    },
                    |held: Snapshot| {
                        let properties = held.properties.ok_or_else(|| missing("snapshot properties"))?;
                        let immutable = properties.unique_id.ok_or_else(|| missing("snapshot unique ID"))?;
                        let id = held.resource.id.ok_or_else(|| missing("snapshot ARM ID"))?;
                        Ok(resource(&id, &immutable, succeeded(properties.provisioning_state.as_deref()), Details::Snapshot))
                    },
                )
                .await,
        Object::Image { machine } =>
            lookup
                .observe(
                    async |id| compute(manager, spec, id, "images", COMPUTE_API).await,
                    async |attempt| match machine {
                        Some(machine) => storage::recover_image(manager, location, machine.id, attempt).await,
                        None => Ok(None),
                    },
                    |held: Image| {
                        let id = held.resource.id.ok_or_else(|| missing("image ARM ID"))?;
                        let properties = held.properties.ok_or_else(|| missing("image properties"))?;
                        let owner = held.resource.tags.as_ref().and_then(|tags| tags.get(ALLOCATION_LABEL)?.as_str()).ok_or_else(|| missing("image ownership identity"))?;
                        Ok(resource(&id, owner, succeeded(properties.provisioning_state.as_deref()), Details::Image))
                    },
                )
                .await,
        Object::Address => {
            let found = match lookup {
                Lookup::Native(id) => manager.find(&arm(&spec.subscription, id, "Microsoft.Network", "publicIPAddresses", NETWORK_API)?).await?,
                Lookup::Attempt(attempt) => addresses::recover(manager, location, attempt).await?,
            };
            let Some(held) = found else { return Ok(None) };
            let id = held.resource.id.ok_or_else(|| missing("public address ARM ID"))?;
            let properties = held.properties.ok_or_else(|| missing("public address properties"))?;
            let immutable = properties.resource_guid.as_deref().ok_or_else(|| missing("public address resource GUID"))?;
            let ip = properties.ip_address.as_deref().map(str::parse).transpose().map_err(sdk(Provider::Azure, "decode the public address"))?;
            let attached = properties
                .ip_configuration
                .as_ref()
                .and_then(|configuration| configuration.sub_resource.id.as_deref())
                .and_then(|id| id.rsplit_once('/').and_then(|(parent, _)| parent.rsplit_once('/')));
            let assigned = match attached {
                Some((nic, hierarchy)) if hierarchy.eq_ignore_ascii_case("ipConfigurations") => {
                    let attached = network_interface(manager, spec, nic).await?;
                    attached
                        .properties
                        .and_then(|properties| properties.virtual_machine)
                        .and_then(|vm| vm.id)
                        .map(|machine| Attachment { machine, interface: Some(nic.to_owned()) })
                        .into_iter()
                        .collect()
                }
                _ => Vec::new(),
            };
            Ok(Some(resource(&id, immutable, properties.provisioning_state == Some(ProvisioningState::Succeeded), Details::Address { ip, assigned })))
        }
    }
}

pub(super) async fn change(manager: &ResourceManager, spec: &VirtualMachine, group: &str, change: Change<'_>, attempt: Uuid) -> Result<Receipt, AllocationError> {
    let location = (spec.subscription.as_str(), group);
    let locality = (location.0, location.1, spec.region.as_str());
    let denied = |reason| AllocationError::Rejected(sdk(Provider::Azure, "resolve the Azure asset operation")(reason));
    let unconfirmed = AllocationError::Unconfirmed;
    let changed = |id: &str, native: Option<azure::Receipt>| Receipt { id: Some(id.to_owned()), native: native.map(lifecycle::Receipt::Azure) };
    let created = |native: azure::Receipt| Receipt { id: Some(native.id().to_owned()), native: Some(lifecycle::Receipt::Azure(native)) };
    match change {
        Change::CreateDisk { size, snapshot } => {
            let size = i32::try_from(gibibytes(Provider::Azure, size)?.get()).map_err(|error| AllocationError::Rejected(sdk(Provider::Azure, "represent the disk size in GiB")(error)))?;
            let source = snapshot.map_or_else(
                || CreationData::new(creation_data::CreateOption::Empty),
                |snapshot| CreationData { source_resource_id: Some(snapshot.id.clone()), ..CreationData::new(creation_data::CreateOption::Copy) },
            );
            let body = Disk {
                zones: spec.zone.clone().into_iter().collect(),
                properties: Some(DiskProperties { disk_size_gb: Some(size), ..DiskProperties::new(source) }),
                ..Disk::new(azure_mgmt_compute::models::Resource::new(spec.region.clone()))
            };
            storage::volume(manager, location, body, attempt).await.map(created).map_err(unconfirmed)
        }
        Change::AdoptDisk { disk } => storage::adopt(manager, &spec.subscription, &disk.id, &disk.immutable, attempt).await.map(|native| changed(&disk.id, native)).map_err(unconfirmed),
        Change::GrowDisk { disk, size, .. } =>
            storage::grow(manager, &spec.subscription, &disk.id, &disk.immutable, gibibytes(Provider::Azure, size)?).await.map(|native| changed(&disk.id, native)).map_err(unconfirmed),
        Change::AttachDisk { disk, machine, slot, .. } => {
            let lun = match slot {
                Some(DiskSlot::Lun(lun)) => Some(i32::try_from(*lun).map_err(|error| AllocationError::Rejected(sdk(Provider::Azure, "represent the logical unit number")(error)))?),
                None => None,
                Some(DiskSlot::Device(_)) => return Err(denied("an Azure data disk attachment uses a logical unit number")),
            };
            let body = DataDisksToAttach { lun, delete_option: Some(DeleteOption::Detach), ..DataDisksToAttach::new(disk.id.clone()) };
            storage::attach(manager, spec, machine.id, machine.immutable_id, body, attempt).await.map(|native| changed(&disk.id, native)).map_err(unconfirmed)
        }
        Change::DetachDisk { disk, machine, .. } =>
            storage::detach(manager, spec, machine.id, machine.immutable_id, &disk.id, attempt).await.map(|native| changed(&disk.id, native)).map_err(unconfirmed),
        Change::CaptureSnapshot { disk, .. } => storage::snapshot(manager, &disk.id, locality, attempt).await.map(created).map_err(unconfirmed),
        Change::CaptureImage { machine } => {
            let url = vm_url(spec, machine.id).map_err(AllocationError::Rejected)?;
            azure::existing(spec, machine.id, machine.immutable_id, &url, manager).await.map_err(AllocationError::Rejected)?;
            storage::image(manager, machine.id, locality, attempt).await.map(created).map_err(unconfirmed)
        }
        Change::ReserveAddress { family } => {
            let version = match family {
                AddressFamily::Ipv4 => IpVersion::IPv4,
                AddressFamily::Ipv6 => IpVersion::IPv6,
            };
            let body = PublicIpAddress {
                resource: azure_mgmt_network::models::Resource { location: Some(spec.region.clone()), ..azure_mgmt_network::models::Resource::new() },
                sku: Some(PublicIpAddressSku { name: Some(public_ip_address_sku::Name::Standard), tier: Some(public_ip_address_sku::Tier::Regional) }),
                properties: Some(Box::new(PublicIpAddressPropertiesFormat {
                    public_ip_allocation_method: Some(IpAllocationMethod::Static),
                    public_ip_address_version: Some(version),
                    delete_option: Some(azure_mgmt_network::models::public_ip_address_properties_format::DeleteOption::Detach),
                    ..PublicIpAddressPropertiesFormat::new()
                })),
                ..PublicIpAddress::new()
            };
            addresses::reserve(manager, location, body, attempt).await.map(created).map_err(unconfirmed)
        }
        Change::AssignAddress { address, machine, interface, .. } | Change::UnassignAddress { address, machine, interface } => {
            let vm = azure::existing(spec, machine.id, machine.immutable_id, &vm_url(spec, machine.id).map_err(AllocationError::Rejected)?, manager).await.map_err(AllocationError::Rejected)?;
            let profiles = vm.properties.and_then(|config| config.network_profile).ok_or_else(|| denied("the virtual machine has no network profile"))?;
            let nic = profiles
                .network_interfaces
                .iter()
                .filter_map(|nic| nic.sub_resource.id.as_deref())
                .filter(|candidate| interface.is_none_or(|declared| candidate.eq_ignore_ascii_case(declared)))
                .exactly_one()
                .map_err(|_| denied("select the virtual machine network interface by ARM ID"))?;
            let (configuration, attach) = match change {
                Change::AssignAddress { configuration, .. } => (configuration, true),
                _ => (None, false),
            };
            addresses::assignment(manager, &spec.subscription, nic, configuration, address, attempt, attach).await.map(|native| changed(&address.id, native)).map_err(unconfirmed)
        }
    }
}

async fn compute<T: DeserializeOwned>(manager: &ResourceManager, spec: &VirtualMachine, id: &str, kind: &str, api: &str) -> Result<Option<T>, VendorsError> {
    manager.find(&arm(&spec.subscription, id, "Microsoft.Compute", kind, api)?).await
}

async fn network_interface(manager: &ResourceManager, spec: &VirtualMachine, id: &str) -> Result<NetworkInterface, VendorsError> {
    manager.get(arm(&spec.subscription, id, "Microsoft.Network", "networkInterfaces", NETWORK_API)?).await
}

async fn describe_disk(manager: &ResourceManager, spec: &VirtualMachine, held: Disk) -> Result<Resource, VendorsError> {
    let id = held.resource.id.ok_or_else(|| missing("disk ARM ID"))?;
    let properties = held.properties.ok_or_else(|| missing("disk properties"))?;
    let immutable = properties.unique_id.as_deref().ok_or_else(|| missing("disk unique ID"))?;
    let bytes = properties
        .disk_size_bytes
        .and_then(|bytes| u64::try_from(bytes).ok())
        .or_else(|| properties.disk_size_gb.and_then(|gib| u64::try_from(gib).ok()).map(|gib| bytesize::ByteSize::gib(gib).as_u64()))
        .ok_or_else(|| missing("disk capacity"))?;
    let attached = try_join_all(held.managed_by.into_iter().chain(held.managed_by_extended).unique().map(async |machine| {
        let current: azure_mgmt_compute::models::VirtualMachine = manager.get(vm_url(spec, &machine)?).await?;
        let interface = current
            .properties
            .and_then(|properties| properties.storage_profile)
            .and_then(|storage| {
                storage.data_disks.into_iter().find(|disk| disk.managed_disk.as_ref().and_then(|managed| managed.sub_resource.id.as_deref()).is_some_and(|native| native.eq_ignore_ascii_case(&id)))
            })
            .map(|disk| disk.lun.to_string());
        Ok::<_, VendorsError>(Attachment { machine, interface })
    }))
    .await?;
    let mut observed = resource(&id, immutable, succeeded(properties.provisioning_state.as_deref()), Details::Disk { bytes, attached });
    observed.owner = held.resource.tags.as_ref().and_then(|tags| tags.get(ALLOCATION_LABEL)?.as_str()?.parse().ok());
    Ok(observed)
}

fn succeeded(status: Option<&str>) -> bool { status.is_some_and(|status| status.eq_ignore_ascii_case("succeeded")) }

fn missing(field: &str) -> VendorsError { sdk(Provider::Azure, "observe the Azure asset")(format!("the response omitted {field}")) }
