use core::num::NonZero;

use azure_core::http::headers::ETAG;
use azure_core::http::{Method, Request, Url};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana::provider::azure::VirtualMachine;
use zirbana::wire::read;

use super::{AzureReceipt, identified, receipt, vm_url};
use crate::account::Provider;
use crate::azure::compute::{DataDisk, Image, Volume};
use crate::azure::{AzureOperation, COMPUTE_API, DISK_API, Resource, ResourceManager, Revision, arm, resource};
use crate::compute::ALLOCATION_LABEL;
use crate::compute::assets::Identity;
use crate::compute::lifecycle::OwnedInstance;
use crate::errors::{VendorsError, sdk};

// --- [DISKS] ---------------------------------------------------------------------------

pub(in crate::compute) async fn volume(
    manager: &ResourceManager,
    spec: &VirtualMachine,
    group: &str,
    size: NonZero<u32>,
    source: Option<&Identity>,
    attempt: Uuid,
) -> Result<AzureReceipt, VendorsError> {
    let size_gb = disk_size_gb(size)?;
    let location = (spec.subscription.as_str(), group);
    let url = owned_url(location, "disks", DISK_API, attempt)?;
    let source = source.map(|item| arm(location.0, &item.id, "Microsoft.Compute", "snapshots", DISK_API).map(|source_url| (item, source_url))).transpose()?;
    let kind = source.as_ref().map_or("Empty", |_| "Copy");
    match recover_volume(manager, location, attempt).await? {
        Some(current) => {
            let properties = current.properties.as_ref();
            let settings = properties.and_then(|value| value.creation_data.as_ref());
            (same_id(current.location.as_deref(), Some(&spec.region))
                && current.zones.iter().eq(spec.zone.iter())
                && properties.and_then(|value| value.disk_size_gb) == Some(size_gb)
                && same_id(settings.and_then(|value| value.create_option.as_deref()), Some(kind))
                && same_id(settings.and_then(|value| value.source_resource_id.as_deref()), source.as_ref().map(|(item, _)| item.id.as_str())))
            .then(|| observed(&url))
            .ok_or_else(|| sdk(Provider::Azure, "recover the managed disk volume")(format!("{} has another region, zone, size or source", url.path())))
        }
        None => {
            let api_source = match source {
                None => json!({ "createOption": kind }),
                Some((item, source_url)) => {
                    let snapshot: Resource<Volume> = manager.get(source_url).await?;
                    matches_volume(&snapshot, item)?;
                    json!({ "createOption": kind, "sourceResourceId": item.id })
                }
            };
            let mut body = json!({
                "location": spec.region,
                "tags": { (ALLOCATION_LABEL): attempt },
                "properties": { "diskSizeGB": size_gb, "creationData": api_source, "publicNetworkAccess": "Disabled" }
            });
            if let (Some(zone), Some(properties)) = (&spec.zone, body.as_object_mut()) {
                properties.insert("zones".to_owned(), json!([zone]));
            }
            create(manager, &url, &body, attempt).await
        }
    }
}

pub(in crate::compute) async fn recover_volume(manager: &ResourceManager, location: (&str, &str), identity: Uuid) -> Result<Option<Resource<Volume>>, VendorsError> {
    recover(manager, &owned_url(location, "disks", DISK_API, identity)?, identity, |_| true).await
}

pub(in crate::compute) async fn adopt(manager: &ResourceManager, subscription: &str, disk: &Identity, ownership: Uuid) -> Result<Option<AzureReceipt>, VendorsError> {
    let url = arm(subscription, &disk.id, "Microsoft.Compute", "disks", DISK_API)?;
    let (held, etag) = inspect_disk(manager, &url, disk, Ownership::Any).await?;
    let wanted = ownership.to_string();
    match held.tag(ALLOCATION_LABEL) {
        Some(owner) if owner == wanted => Ok(None),
        Some(owner) => Err(sdk(Provider::Azure, "adopt the Azure managed disk")(format!("{} already belongs to {owner}", disk.id))),
        None => {
            let mut tags = held.tags.unwrap_or_default();
            tags.insert(ALLOCATION_LABEL.to_owned(), wanted);
            patch(manager, &url, disk, etag.as_deref(), &json!({ "tags": tags }), ownership).await.map(Some)
        }
    }
}

pub(in crate::compute) async fn grow(
    manager: &ResourceManager,
    subscription: &str,
    disk: &Identity,
    ownership: Option<Uuid>,
    size: NonZero<u32>,
    attempt: Uuid,
) -> Result<Option<AzureReceipt>, VendorsError> {
    let url = arm(subscription, &disk.id, "Microsoft.Compute", "disks", DISK_API)?;
    let (held, etag) = inspect_disk(manager, &url, disk, Ownership::Expected(ownership)).await?;
    let current = held.properties.and_then(|properties| properties.disk_size_gb).ok_or_else(|| sdk(Provider::Azure, "read the Azure managed disk size")(disk.id.clone()))?;
    let size = disk_size_gb(size)?;
    match size.cmp(&current) {
        core::cmp::Ordering::Equal => Ok(None),
        core::cmp::Ordering::Greater => patch(manager, &url, disk, etag.as_deref(), &json!({ "properties": { "diskSizeGB": size } }), attempt).await.map(Some),
        core::cmp::Ordering::Less => Err(sdk(Provider::Azure, "grow the Azure managed disk")(format!("{} cannot shrink from {current} GiB to {size} GiB", disk.id))),
    }
}

#[derive(Clone, Copy)]
enum Ownership {
    Any,
    Expected(Option<Uuid>),
}

fn disk_size_gb(size: NonZero<u32>) -> Result<i32, VendorsError> { i32::try_from(size.get()).map_err(sdk(Provider::Azure, "represent the Azure managed disk size in GiB")) }

async fn inspect_disk(manager: &ResourceManager, url: &Url, disk: &Identity, ownership: Ownership) -> Result<(Resource<Volume>, Option<String>), VendorsError> {
    let response = manager.send(Request::new(url.clone(), Method::Get)).await.map_err(sdk(Provider::Azure, "observe the Azure managed disk"))?;
    let found: Resource<Volume> = read(response.body().as_ref()).map_err(sdk(Provider::Azure, "decode the Azure managed disk"))?;
    matches_volume(&found, disk)?;
    let () = match (ownership, found.tag(ALLOCATION_LABEL)) {
        (Ownership::Expected(Some(owner)), actual) if actual != Some(owner.to_string().as_str()) =>
            Err(sdk(Provider::Azure, "observe Azure managed disk ownership")(format!("{} does not belong to {owner}", disk.id))),
        (Ownership::Expected(None), Some(actual)) => Err(sdk(Provider::Azure, "observe Azure managed disk ownership")(format!("{} already belongs to {actual}", disk.id))),
        _ => Ok(()),
    }?;
    let etag = found.etag.clone().or_else(|| response.headers().get_optional_str(&ETAG).map(str::to_owned));
    Ok((found, etag))
}

fn matches_volume(found: &Resource<Volume>, expected: &Identity) -> Result<(), VendorsError> {
    (same_id(found.id.as_deref(), Some(&expected.id)) && same_id(found.properties.as_ref().and_then(|properties| properties.unique_id.as_deref()), Some(&expected.immutable)))
        .then_some(())
        .ok_or_else(|| sdk(Provider::Azure, "identify the Azure managed disk or snapshot")(format!("{} no longer identifies {}", expected.id, expected.immutable)))
}

async fn patch(manager: &ResourceManager, url: &Url, disk: &Identity, etag: Option<&str>, update: &Value, attempt: Uuid) -> Result<AzureReceipt, VendorsError> {
    let response = manager.mutate("update the Azure managed disk", Method::Patch, url, etag.map(Revision::Match), Some(attempt), Some(update)).await?;
    receipt(url, url, &response, Some(disk.immutable.clone()), true).map_err(VendorsError::unconfirmed)
}

// --- [ATTACHMENTS] ---------------------------------------------------------------------

pub(in crate::compute) enum AttachmentChange {
    Attach { lun: Option<i32> },
    Detach { lun: Option<i32> },
}

pub(in crate::compute) async fn attachment(
    manager: &ResourceManager,
    spec: &VirtualMachine,
    machine: OwnedInstance<'_>,
    disk: &Identity,
    ownership: Option<Uuid>,
    wanted: AttachmentChange,
    attempt: Uuid,
) -> Result<Option<AzureReceipt>, VendorsError> {
    let url = vm_url(spec, machine.id)?;
    let disk_url = arm(&spec.subscription, &disk.id, "Microsoft.Compute", "disks", DISK_API)?;
    let (disks, held) = futures::join!(data_disks(manager, spec, machine, &url), inspect_disk(manager, &disk_url, disk, Ownership::Expected(ownership)));
    let disks = disks?;
    held?;
    let attached = disks.iter().find(|current| same_id(managed(current), Some(&disk.id))).or_else(|| match wanted {
        AttachmentChange::Attach { lun: Some(lun) } => disks.iter().find(|current| current.lun == lun),
        AttachmentChange::Attach { lun: None } | AttachmentChange::Detach { .. } => None,
    });
    let change = match (wanted, attached) {
        (AttachmentChange::Detach { .. }, None) => return Ok(None),
        (AttachmentChange::Detach { lun: Some(lun) }, Some(current)) if lun != current.lun =>
            return Err(sdk(Provider::Azure, "detach the managed data disk")(format!("{} attaches {} at LUN {}, expected {lun}", machine.id, disk.id, current.lun))),
        (AttachmentChange::Detach { .. }, Some(_)) => json!({ "dataDisksToDetach": [{ "diskId": disk.id }] }),
        (AttachmentChange::Attach { lun }, Some(current))
            if same_id(managed(current), Some(&disk.id)) && lun.is_none_or(|lun| lun == current.lun) && !same_id(current.delete_option.as_deref(), Some("Delete")) =>
            return Ok(None),
        (AttachmentChange::Attach { .. }, Some(current)) => {
            let reason = if same_id(managed(current), Some(&disk.id)) {
                format!("{} already attaches {} at LUN {} with delete option {}", machine.id, disk.id, current.lun, current.delete_option.as_deref().unwrap_or("unspecified"))
            } else {
                format!("{} already has another attachment at LUN {}", machine.id, current.lun)
            };
            return Err(sdk(Provider::Azure, "attach the managed data disk")(reason));
        }
        (AttachmentChange::Attach { lun }, None) => {
            let settings = match lun {
                Some(lun) => json!({ "diskId": disk.id, "deleteOption": "Detach", "lun": lun }),
                None => json!({ "diskId": disk.id, "deleteOption": "Detach" }),
            };
            json!({ "dataDisksToAttach": [settings] })
        }
    };
    let mut command = url.clone();
    command.path_segments_mut().map_err(|()| sdk(Provider::Azure, "address the Azure disk attachment")(url.to_string()))?.push("attachDetachDataDisks");
    let response = manager.mutate("change Azure disk attachments", Method::Post, &command, None, Some(attempt), Some(&change)).await?;
    receipt(&command, &url, &response, Some(machine.immutable_id.to_owned()), false).map(Some).map_err(VendorsError::unconfirmed)
}

fn managed(disk: &DataDisk) -> Option<&str> { disk.managed_disk.as_ref()?.id.as_deref() }

async fn data_disks(manager: &ResourceManager, spec: &VirtualMachine, machine: OwnedInstance<'_>, url: &Url) -> Result<Vec<DataDisk>, VendorsError> {
    let held = identified(spec, machine, url, manager).await?;
    held.properties
        .and_then(|properties| properties.storage_profile)
        .map(|storage| storage.data_disks)
        .ok_or_else(|| sdk(Provider::Azure, "observe the virtual machine's data disks")(format!("{} lacks a storage profile", machine.id)))
}

// --- [CAPTURES] ------------------------------------------------------------------------

pub(in crate::compute) async fn snapshot(manager: &ResourceManager, disk: &Identity, ownership: Option<Uuid>, location: (&str, &str, &str), attempt: Uuid) -> Result<AzureReceipt, VendorsError> {
    let (subscription, group, region) = location;
    let source = arm(subscription, &disk.id, "Microsoft.Compute", "disks", DISK_API)?;
    let url = owned_url((subscription, group), "snapshots", DISK_API, attempt)?;
    match recover_snapshot(manager, (subscription, group), &disk.id, attempt).await? {
        Some(current) => same_id(current.location.as_deref(), Some(region))
            .then(|| observed(&url))
            .ok_or_else(|| sdk(Provider::Azure, "recover the Azure managed disk snapshot")(format!("{} has another region", url.path()))),
        None => {
            inspect_disk(manager, &source, disk, Ownership::Expected(ownership)).await?;
            let settings = json!({
                "location": region,
                "tags": { (ALLOCATION_LABEL): attempt },
                "properties": {
                    "creationData": { "createOption": "Copy", "sourceResourceId": disk.id },
                    "networkAccessPolicy": "DenyAll",
                    "publicNetworkAccess": "Disabled"
                }
            });
            create(manager, &url, &settings, attempt).await
        }
    }
}

pub(in crate::compute) async fn recover_snapshot(manager: &ResourceManager, location: (&str, &str), disk: &str, attempt: Uuid) -> Result<Option<Resource<Volume>>, VendorsError> {
    recover(manager, &owned_url(location, "snapshots", DISK_API, attempt)?, attempt, |snapshot: &Volume| {
        snapshot.creation_data.as_ref().is_some_and(|source| same_id(source.create_option.as_deref(), Some("Copy")) && same_id(source.source_resource_id.as_deref(), Some(disk)))
    })
    .await
}

pub(in crate::compute) async fn image(manager: &ResourceManager, source_vm: &str, location: (&str, &str, &str), attempt: Uuid) -> Result<AzureReceipt, VendorsError> {
    let (subscription, group, region) = location;
    let url = owned_url((subscription, group), "images", COMPUTE_API, attempt)?;
    match recover_image(manager, (subscription, group), source_vm, attempt).await? {
        Some(current) => same_id(current.location.as_deref(), Some(region))
            .then(|| observed(&url))
            .ok_or_else(|| sdk(Provider::Azure, "recover the Azure machine image")(format!("{} has another region", url.path()))),
        None => {
            let settings = json!({
                "location": region,
                "tags": { (ALLOCATION_LABEL): attempt },
                "properties": { "sourceVirtualMachine": { "id": source_vm } }
            });
            create(manager, &url, &settings, attempt).await
        }
    }
}

pub(in crate::compute) async fn recover_image(manager: &ResourceManager, location: (&str, &str), source: &str, attempt: Uuid) -> Result<Option<Resource<Image>>, VendorsError> {
    recover(manager, &owned_url(location, "images", COMPUTE_API, attempt)?, attempt, |image: &Image| {
        same_id(image.source_virtual_machine.as_ref().and_then(|resource| resource.id.as_deref()), Some(source))
    })
    .await
}

// --- [RESOURCE IDENTITY] ---------------------------------------------------------------

fn owned_url((subscription, group): (&str, &str), kind: &str, api: &str, attempt: Uuid) -> Result<Url, VendorsError> {
    resource(subscription, &["resourceGroups", group, "providers", "Microsoft.Compute", kind, &format!("resource-{}", attempt.simple())], api)
}

pub(super) fn observed(url: &Url) -> AzureReceipt { AzureReceipt { resource: url.path().to_owned(), operation: Some(AzureOperation::Resource(url.to_string())), instance: None, request: None } }

async fn recover<P: serde::de::DeserializeOwned>(manager: &ResourceManager, url: &Url, attempt: Uuid, related: impl FnOnce(&P) -> bool) -> Result<Option<Resource<P>>, VendorsError> {
    manager
        .find(url)
        .await?
        .map(|found: Resource<P>| {
            (owns(url, attempt, &found) && found.properties.as_ref().is_some_and(related))
                .then_some(found)
                .ok_or_else(|| sdk(Provider::Azure, "recover the Azure compute object")(format!("{} has a different owner or source", url.path())))
        })
        .transpose()
}

pub(super) fn owns<P>(url: &Url, identity: Uuid, found: &Resource<P>) -> bool { same_id(found.id.as_deref(), Some(url.path())) && found.tag(ALLOCATION_LABEL) == Some(identity.to_string().as_str()) }

pub(super) const fn same_id(left: Option<&str>, right: Option<&str>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
        (None, None) => true,
        _ => false,
    }
}

pub(super) async fn create(manager: &ResourceManager, url: &Url, body: &Value, attempt: Uuid) -> Result<AzureReceipt, VendorsError> {
    let response = manager.mutate("create the Azure compute resource", Method::Put, url, Some(Revision::New), Some(attempt), Some(body)).await?;
    receipt(url, url, &response, None, true).map_err(VendorsError::unconfirmed)
}
