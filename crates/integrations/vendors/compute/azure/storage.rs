use core::num::NonZero;

use azure_core::http::headers::{CONTENT_TYPE, ETAG, HeaderName, IF_MATCH};
use azure_core::http::{Method, Request, Url};
use azure_mgmt_compute::models::{
    AttachDetachDataDisksRequest, CreationData, DataDisk, DataDisksToAttach, DataDisksToDetach, Disk, DiskUpdate, DiskUpdateProperties, Image, ImageProperties, NetworkAccessPolicy,
    PublicNetworkAccess, Resource, Snapshot, SnapshotProperties, SubResource, creation_data,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use uuid::Uuid;
use zirbana_document::provider::azure::VirtualMachine;
use zirbana_document::wire::read;

use super::{COMPUTE_API, Receipt, ResourceManager, arm, existing, owner, receipt, vm_url};
use crate::azure::{Operation, resource};
use crate::compute::ALLOCATION_LABEL;
use crate::account::Provider;
use crate::error::{VendorsError, sdk};

// --- [DISKS] ---------------------------------------------------------------------------

pub(in crate::compute) const DISK_API: &str = "2026-03-02";

pub async fn volume(manager: &ResourceManager, location: (&str, &str), mut disk: Disk, identity: Uuid) -> Result<Receipt, VendorsError> {
    let url = owned_url(location, "disks", DISK_API, identity)?;
    match recover_volume(manager, location, identity).await? {
        Some(current)
            if current.resource.location.eq_ignore_ascii_case(&disk.resource.location)
                && current.zones == disk.zones
                && current.properties.as_ref().zip(disk.properties.as_ref()).is_some_and(|(current, desired)| {
                    current.creation_data.create_option == desired.creation_data.create_option && current.creation_data.source_resource_id == desired.creation_data.source_resource_id
                }) =>
            Ok(observed(&url)),
        Some(_) => Err(sdk(Provider::Azure, "recover the managed disk volume")(format!("{} has another region, zone or source", url.path()))),
        None => {
            disk.resource.tags = Some(tags(disk.resource.tags, identity));
            create(manager, &url, &disk, identity).await
        }
    }
}

pub async fn recover_volume(manager: &ResourceManager, location: (&str, &str), identity: Uuid) -> Result<Option<Disk>, VendorsError> {
    let url = owned_url(location, "disks", DISK_API, identity)?;
    recover(manager, &url, identity, |disk: &Disk| Some(&disk.resource)).await
}

pub async fn adopt(manager: &ResourceManager, subscription: &str, id: &str, immutable: &str, ownership: Uuid) -> Result<Option<Receipt>, VendorsError> {
    let url = arm(subscription, id, "Microsoft.Compute", "disks", DISK_API)?;
    let (disk, etag) = disk(manager, &url, immutable).await?;
    let held = disk.resource.tags.as_ref().and_then(Value::as_object).and_then(owner);
    match held {
        Some(Value::String(held)) if held == &ownership.to_string() => Ok(None),
        Some(held) => Err(sdk(Provider::Azure, "adopt the Azure managed disk")(format!("{id} already belongs to {held}"))),
        None => {
            let update = DiskUpdate { tags: Some(tags(disk.resource.tags, ownership)), ..DiskUpdate::new() };
            update_disk(manager, &url, immutable, etag, &update).await.map(Some)
        }
    }
}

pub async fn grow(manager: &ResourceManager, subscription: &str, id: &str, immutable: &str, size: NonZero<u32>) -> Result<Option<Receipt>, VendorsError> {
    let provider = Provider::Azure;
    let url = arm(subscription, id, "Microsoft.Compute", "disks", DISK_API)?;
    let (disk, etag) = disk(manager, &url, immutable).await?;
    let current = disk.properties.and_then(|properties| properties.disk_size_gb).ok_or_else(|| sdk(provider, "read the Azure managed disk size")(id.to_owned()))?;
    let size = i32::try_from(size.get()).map_err(sdk(provider, "represent the Azure managed disk size in GiB"))?;
    match size.cmp(&current) {
        core::cmp::Ordering::Equal => Ok(None),
        core::cmp::Ordering::Greater => {
            let update = DiskUpdate { properties: Some(DiskUpdateProperties { disk_size_gb: Some(size), ..DiskUpdateProperties::default() }), ..DiskUpdate::new() };
            update_disk(manager, &url, immutable, etag, &update).await.map(Some)
        }
        core::cmp::Ordering::Less => Err(sdk(provider, "grow the Azure managed disk")(format!("{id} cannot shrink from {current} GiB to {size} GiB"))),
    }
}

async fn disk(manager: &ResourceManager, url: &Url, immutable: &str) -> Result<(Disk, Option<String>), VendorsError> {
    let response = manager.send(Request::new(url.clone(), Method::Get)).await.map_err(sdk(Provider::Azure, "observe the Azure managed disk"))?;
    let disk: Disk = read(response.body().as_ref()).map_err(sdk(Provider::Azure, "decode the Azure managed disk"))?;
    (disk.resource.id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(url.path()))
        && disk.properties.as_ref().and_then(|properties| properties.unique_id.as_deref()).is_some_and(|id| id.eq_ignore_ascii_case(immutable)))
    .then(|| (disk, response.headers().get_optional_str(&ETAG).map(str::to_owned)))
    .ok_or_else(|| sdk(Provider::Azure, "identify the Azure managed disk")(format!("{} no longer identifies disk {immutable}", url.path())))
}

async fn update_disk(manager: &ResourceManager, url: &Url, immutable: &str, etag: Option<String>, update: &DiskUpdate) -> Result<Receipt, VendorsError> {
    let mut request = Request::new(url.clone(), Method::Patch);
    request.insert_header(CONTENT_TYPE, "application/json");
    etag.into_iter().for_each(|etag| request.insert_header(IF_MATCH, etag));
    request.set_json(update).map_err(sdk(Provider::Azure, "encode the Azure managed disk update"))?;
    let response = manager.send(request).await.map_err(sdk(Provider::Azure, "update the Azure managed disk"))?;
    receipt(url, url, &response, Some(immutable.to_owned()), true)
}

// --- [ATTACHMENTS] ---------------------------------------------------------------------

pub async fn attach(manager: &ResourceManager, spec: &VirtualMachine, id: &str, instance: &str, desired: DataDisksToAttach, identity: Uuid) -> Result<Option<Receipt>, VendorsError> {
    let url = vm_url(spec, id)?;
    let disks = data_disks(manager, spec, id, instance, &url).await?;
    let _disk = arm(&spec.subscription, &desired.disk_id, "Microsoft.Compute", "disks", DISK_API)?;
    match disks.into_iter().find(|current| managed(current).is_some_and(|id| id.eq_ignore_ascii_case(&desired.disk_id)) || desired.lun == Some(current.lun)) {
        Some(current)
            if managed(&current).is_some_and(|id| id.eq_ignore_ascii_case(&desired.disk_id))
                && desired.lun.is_none_or(|lun| lun == current.lun)
                && desired.delete_option.as_ref().is_none_or(|option| current.delete_option.as_ref() == Some(option))
                && desired.caching.as_ref().is_none_or(|mode| current.caching.as_ref() == Some(mode)) =>
            Ok(None),
        Some(current) => Err(sdk(Provider::Azure, "attach the managed data disk")(format!("{id} already has a different attachment at LUN {}", current.lun))),
        None => change(manager, &url, instance, identity, &AttachDetachDataDisksRequest { data_disks_to_attach: vec![desired], ..AttachDetachDataDisksRequest::new() }).await.map(Some),
    }
}

pub async fn detach(manager: &ResourceManager, spec: &VirtualMachine, id: &str, instance: &str, disk: &str, identity: Uuid) -> Result<Option<Receipt>, VendorsError> {
    let url = vm_url(spec, id)?;
    let current = data_disks(manager, spec, id, instance, &url).await?;
    match current.iter().find(|current| managed(current).is_some_and(|id| id.eq_ignore_ascii_case(disk))) {
        None => Ok(None),
        Some(_) =>
            change(manager, &url, instance, identity, &AttachDetachDataDisksRequest { data_disks_to_detach: vec![DataDisksToDetach::new(disk.to_owned())], ..AttachDetachDataDisksRequest::new() })
                .await
                .map(Some),
    }
}

fn managed(disk: &DataDisk) -> Option<&str> { disk.managed_disk.as_ref()?.sub_resource.id.as_deref() }

async fn data_disks(manager: &ResourceManager, spec: &VirtualMachine, id: &str, instance: &str, url: &Url) -> Result<Vec<DataDisk>, VendorsError> {
    existing(spec, id, instance, url, manager)
        .await?
        .properties
        .and_then(|properties| properties.storage_profile)
        .map(|storage| storage.data_disks)
        .ok_or_else(|| sdk(Provider::Azure, "observe the virtual machine's data disks")(format!("{id} lacks a storage profile")))
}

async fn change(manager: &ResourceManager, url: &Url, instance: &str, identity: Uuid, change: &AttachDetachDataDisksRequest) -> Result<Receipt, VendorsError> {
    let mut command = url.clone();
    command.path_segments_mut().map_err(|()| sdk(Provider::Azure, "address the Azure disk attachment operation")(url.to_string()))?.push("attachDetachDataDisks");
    let mut request = Request::new(command.clone(), Method::Post);
    request.insert_header(CONTENT_TYPE, "application/json");
    request.insert_header(HeaderName::from_static("x-ms-client-request-id"), identity.to_string());
    request.set_json(change).map_err(sdk(Provider::Azure, "encode the Azure disk attachment operation"))?;
    let response = manager.send(request).await.map_err(sdk(Provider::Azure, "change Azure disk attachments"))?;
    receipt(&command, url, &response, Some(instance.to_owned()), false)
}

// --- [SNAPSHOTS] -----------------------------------------------------------------------

pub async fn snapshot(manager: &ResourceManager, source_disk: &str, location: (&str, &str, &str), identity: Uuid) -> Result<Receipt, VendorsError> {
    let (subscription, group, region) = location;
    let _source = arm(subscription, source_disk, "Microsoft.Compute", "disks", DISK_API)?;
    let url = owned_url((subscription, group), "snapshots", DISK_API, identity)?;
    match recover_snapshot(manager, (subscription, group), source_disk, identity).await? {
        Some(_) => Ok(observed(&url)),
        None => {
            let snapshot = Snapshot {
                properties: Some(SnapshotProperties {
                    network_access_policy: Some(NetworkAccessPolicy::DenyAll),
                    public_network_access: Some(PublicNetworkAccess::Disabled),
                    ..SnapshotProperties::new(CreationData { source_resource_id: Some(source_disk.to_owned()), ..CreationData::new(creation_data::CreateOption::Copy) })
                }),
                ..Snapshot::new(Resource { tags: Some(tags(None, identity)), ..Resource::new(region.to_owned()) })
            };
            create(manager, &url, &snapshot, identity).await
        }
    }
}

pub async fn recover_snapshot(manager: &ResourceManager, location: (&str, &str), source_disk: &str, identity: Uuid) -> Result<Option<Snapshot>, VendorsError> {
    let url = owned_url(location, "snapshots", DISK_API, identity)?;
    recover(manager, &url, identity, |snapshot: &Snapshot| {
        snapshot.properties.as_ref().and_then(|properties| properties.creation_data.source_resource_id.as_deref()).filter(|id| id.eq_ignore_ascii_case(source_disk)).map(|_| &snapshot.resource)
    })
    .await
}

// --- [IMAGES] --------------------------------------------------------------------------

pub async fn image(manager: &ResourceManager, source_vm: &str, location: (&str, &str, &str), identity: Uuid) -> Result<Receipt, VendorsError> {
    let (subscription, group, region) = location;
    let _source = arm(subscription, source_vm, "Microsoft.Compute", "virtualMachines", COMPUTE_API)?;
    let url = owned_url((subscription, group), "images", COMPUTE_API, identity)?;
    match recover_image(manager, (subscription, group), source_vm, identity).await? {
        Some(_) => Ok(observed(&url)),
        None => {
            let image = Image {
                properties: Some(ImageProperties { source_virtual_machine: Some(SubResource { id: Some(source_vm.to_owned()) }), ..ImageProperties::new() }),
                ..Image::new(Resource { tags: Some(tags(None, identity)), ..Resource::new(region.to_owned()) })
            };
            create(manager, &url, &image, identity).await
        }
    }
}

pub async fn recover_image(manager: &ResourceManager, location: (&str, &str), source_vm: &str, identity: Uuid) -> Result<Option<Image>, VendorsError> {
    let url = owned_url(location, "images", COMPUTE_API, identity)?;
    recover(manager, &url, identity, |image: &Image| {
        image
            .properties
            .as_ref()
            .and_then(|properties| properties.source_virtual_machine.as_ref())
            .and_then(|resource| resource.id.as_deref())
            .filter(|id| id.eq_ignore_ascii_case(source_vm))
            .map(|_| &image.resource)
    })
    .await
}

fn owned_url((subscription, group): (&str, &str), kind: &str, api: &str, identity: Uuid) -> Result<Url, VendorsError> {
    resource(subscription, &["resourceGroups", group, "providers", "Microsoft.Compute", kind, &format!("resource-{}", identity.simple())], api)
}

pub(super) fn tags(current: Option<Value>, identity: Uuid) -> Value {
    let existing = match current {
        Some(Value::Object(tags)) => tags,
        _ => serde_json::Map::new(),
    };
    Value::Object(existing.into_iter().filter(|(key, _)| !key.eq_ignore_ascii_case(ALLOCATION_LABEL)).chain([(ALLOCATION_LABEL.to_owned(), Value::String(identity.to_string()))]).collect())
}

pub(super) fn observed(url: &Url) -> Receipt { Receipt { resource: url.path().to_owned(), operation: Some(Operation::Resource(url.to_string())), instance: None, request: None } }

async fn recover<T: DeserializeOwned>(manager: &ResourceManager, url: &Url, identity: Uuid, resource: impl FnOnce(&T) -> Option<&Resource>) -> Result<Option<T>, VendorsError> {
    manager
        .find(url)
        .await?
        .map(|found| {
            resource(&found)
                .is_some_and(|resource| owns(url, identity, resource.id.as_deref(), resource.tags.as_ref()))
                .then_some(found)
                .ok_or_else(|| sdk(Provider::Azure, "recover the Azure compute object")(format!("{} has a different owner or source", url.path())))
        })
        .transpose()
}

pub(super) fn owns(url: &Url, identity: Uuid, id: Option<&str>, tags: Option<&Value>) -> bool {
    id.is_some_and(|id| id.eq_ignore_ascii_case(url.path())) && tags.and_then(Value::as_object).and_then(owner).and_then(Value::as_str) == Some(identity.to_string().as_str())
}

pub(super) async fn create(manager: &ResourceManager, url: &Url, body: &impl Serialize, identity: Uuid) -> Result<Receipt, VendorsError> {
    let provider = Provider::Azure;
    let mut request = Request::new(url.clone(), Method::Put);
    request.insert_header(CONTENT_TYPE, "application/json");
    request.insert_header(HeaderName::from_static("if-none-match"), "*");
    request.insert_header(HeaderName::from_static("x-ms-client-request-id"), identity.to_string());
    request.set_json(body).map_err(sdk(provider, "encode the Azure resource"))?;
    let response = manager.send(request).await.map_err(sdk(provider, "create the Azure compute resource"))?;
    receipt(url, url, &response, None, true)
}
