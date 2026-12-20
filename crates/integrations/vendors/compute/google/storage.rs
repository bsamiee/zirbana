use core::num::NonZero;

use google_cloud_compute_v1::client::{Disks, Images, Instances, Snapshots};
use google_cloud_compute_v1::model::{AttachedDisk, Disk, DisksResizeRequest, Image, Instance, Operation, Snapshot, ZoneSetLabelsRequest};
use google_cloud_gax::options::RequestOptionsBuilder;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_document::machine::StorageDisposition;
use zirbana_document::provider::google::Compute;

use super::{GoogleReceipt, existing, receipt, resource};
use crate::account::Provider;
use crate::compute::ALLOCATION_LABEL;
use crate::error::{VendorsError, sdk};
use crate::google::Session;

// --- [DISKS] ---------------------------------------------------------------------------

pub(super) async fn volume(client: &Disks, spec: &Compute, mut disk: Disk, identity: Uuid) -> Result<(String, Operation), VendorsError> {
    let name = owned_name(identity);
    disk.labels.insert(ALLOCATION_LABEL.to_owned(), identity.to_string());
    client
        .insert()
        .set_project(&spec.project)
        .set_zone(&spec.zone)
        .set_request_id(identity.to_string())
        .with_idempotency(true)
        .set_body(disk.set_name(&name))
        .send()
        .await
        .map(|operation| (name, operation))
        .map_err(sdk(Provider::Google, "create the Compute Engine disk"))
        .map_err(VendorsError::mutation)
}

pub(super) async fn recover_volume(client: &Disks, spec: &Compute, identity: Uuid) -> Result<Option<Disk>, VendorsError> {
    let name = owned_name(identity);
    let found = client.get().set_project(&spec.project).set_zone(&spec.zone).set_disk(&name).send().await;
    recovered(found, identity, "recover the Compute Engine disk", |disk| disk.name.as_deref() == Some(&name) && disk.labels.get(ALLOCATION_LABEL) == Some(&identity.to_string()))
}

pub(super) async fn adopt(client: &Disks, spec: &Compute, id: &str, immutable: u64, owner: Uuid) -> Result<Option<Operation>, VendorsError> {
    let current = disk(client, spec, id, immutable).await?;
    let owner = owner.to_string();
    let operation = sdk(Provider::Google, "adopt the Compute Engine disk");
    match current.labels.get(ALLOCATION_LABEL) {
        Some(label) if label == &owner => Ok(None),
        Some(label) => Err(operation(format!("{id} already belongs to {label}"))),
        None => {
            let fingerprint = current.label_fingerprint.ok_or_else(|| operation(format!("{id} did not report a label fingerprint")))?;
            let labels = current.labels.into_iter().chain([(ALLOCATION_LABEL.to_owned(), owner.clone())]);
            client
                .set_labels()
                .set_project(&spec.project)
                .set_zone(&spec.zone)
                .set_resource(id)
                .set_request_id(owner)
                .with_idempotency(true)
                .set_body(ZoneSetLabelsRequest::new().set_label_fingerprint(fingerprint).set_labels(labels))
                .send()
                .await
                .map(Some)
                .map_err(sdk(Provider::Google, "adopt the Compute Engine disk"))
                .map_err(VendorsError::mutation)
        }
    }
}

pub(super) async fn disk(client: &Disks, spec: &Compute, id: &str, immutable: u64) -> Result<Disk, VendorsError> {
    let error = sdk(Provider::Google, "observe the Compute Engine disk");
    let found = client.get().set_project(&spec.project).set_zone(&spec.zone).set_disk(id).send().await.map_err(error)?;
    (found.id == Some(immutable) && found.name.as_deref() == Some(id))
        .then_some(found)
        .ok_or_else(|| sdk(Provider::Google, "identify the Compute Engine disk")(format!("{id} no longer identifies disk {immutable}")))
}

pub(super) async fn grow(client: &Disks, spec: &Compute, disk: &Disk, size: NonZero<u32>, identity: Uuid) -> Result<Option<Operation>, VendorsError> {
    let provider = Provider::Google;
    let (id, current) = disk.name.as_deref().zip(disk.size_gb).ok_or_else(|| sdk(provider, "read the Compute Engine disk size")("the disk omitted its name or size"))?;
    let size = NonZero::<i64>::from(size).get();
    match size.cmp(&current) {
        core::cmp::Ordering::Equal => Ok(None),
        core::cmp::Ordering::Greater => client
            .resize()
            .set_project(&spec.project)
            .set_zone(&spec.zone)
            .set_disk(id)
            .set_request_id(identity.to_string())
            .with_idempotency(true)
            .set_body(DisksResizeRequest::new().set_size_gb(size))
            .send()
            .await
            .map(Some)
            .map_err(sdk(provider, "grow the Compute Engine disk"))
            .map_err(VendorsError::mutation),
        core::cmp::Ordering::Less => Err(sdk(provider, "grow the Compute Engine disk")(format!("{id} cannot shrink from {current} GiB to {size} GiB"))),
    }
}

// --- [ATTACHMENTS] ---------------------------------------------------------------------

pub(super) async fn attach(client: &Instances, spec: &Compute, id: &str, current: &Instance, disk: AttachedDisk, identity: Uuid) -> Result<Option<GoogleReceipt>, VendorsError> {
    let provider = Provider::Google;
    let (device, source) = disk
        .device_name
        .as_deref()
        .zip(disk.source.as_deref())
        .filter(|_| disk.boot != Some(true) && disk.initialize_params.is_none())
        .ok_or_else(|| sdk(provider, "attach the Compute Engine data disk")(format!("{id} needs an existing disk and a destination device name")))?;
    let target = resource(spec, source);
    let selected = current
        .disks
        .iter()
        .filter(|attachment| attachment.device_name.as_deref() == Some(device) || attachment.source.as_deref().is_some_and(|path| resource(spec, path) == target))
        .at_most_one()
        .map_err(|_| sdk(provider, "attach the Compute Engine data disk")(format!("{id} has multiple attachments matching {device} or {source}")))?;
    match selected {
        Some(existing)
            if existing.boot != Some(true)
                && existing.device_name.as_deref() == Some(device)
                && existing.source.as_deref().is_some_and(|path| resource(spec, path) == target)
                && disk.mode.as_ref().is_none_or(|mode| existing.mode.as_ref() == Some(mode))
                && disk.auto_delete.is_none_or(|delete| existing.auto_delete == Some(delete)) =>
            Ok(None),
        Some(_) => Err(sdk(provider, "attach the Compute Engine data disk")(format!("{id} already has a conflicting attachment for {device} or {source}"))),
        None => client
            .attach_disk()
            .set_project(&spec.project)
            .set_zone(&spec.zone)
            .set_instance(id)
            .set_request_id(identity.to_string())
            .with_idempotency(true)
            .set_body(disk)
            .send()
            .await
            .map_err(sdk(provider, "attach the Compute Engine data disk"))
            .map_err(VendorsError::mutation)
            .and_then(|operation| receipt(id.to_owned(), &operation, current.id, identity).map(Some).map_err(VendorsError::unconfirmed)),
    }
}

pub(super) async fn detach(client: &Instances, spec: &Compute, id: &str, current: &Instance, (device, source): (Option<&str>, &str), identity: Uuid) -> Result<Option<GoogleReceipt>, VendorsError> {
    let failed = sdk(Provider::Google, "detach the Compute Engine data disk");
    let source = resource(spec, source);
    let selected = current
        .disks
        .iter()
        .filter(|disk| disk.source.as_deref().is_some_and(|path| resource(spec, path) == source))
        .at_most_one()
        .map_err(|_| failed(format!("{id} has multiple attachments of {source}")))?;
    let Some(disk) = selected else { return Ok(None) };
    let device = disk
        .device_name
        .as_deref()
        .filter(|name| device.is_none_or(|expected| expected == *name) && disk.boot != Some(true))
        .ok_or_else(|| failed(format!("{id} has {source} attached as a boot disk or at a different device")))?;
    let operation = client
        .detach_disk()
        .set_project(&spec.project)
        .set_zone(&spec.zone)
        .set_instance(id)
        .set_device_name(device)
        .set_request_id(identity.to_string())
        .with_idempotency(true)
        .send()
        .await
        .map_err(sdk(Provider::Google, "detach the Compute Engine data disk"))
        .map_err(VendorsError::mutation)?;
    receipt(id.to_owned(), &operation, current.id, identity).map(Some).map_err(VendorsError::unconfirmed)
}

pub(super) async fn retirement_disks<'disk>(
    spec: &Compute,
    instance: &'disk Instance,
    owner: Uuid,
    disposition: StorageDisposition,
    credential: &Session,
) -> Result<Vec<(&'disk str, &'disk str, Option<bool>)>, VendorsError> {
    use google_cloud_compute_v1::model::attached_disk::Type;

    let error = sdk(Provider::Google, "identify the Compute Engine disks affected by retirement");
    let disks = instance
        .disks
        .iter()
        .filter(|disk| disk.r#type != Some(Type::Scratch))
        .map(|disk| {
            let (device, source) = disk.device_name.as_deref().zip(disk.source.as_deref()).ok_or_else(|| error("the VM returned a disk without a device name or source".to_owned()))?;
            Ok((device, source, disk.auto_delete))
        })
        .collect::<Result<Vec<_>, VendorsError>>()?;
    if disposition == StorageDisposition::Delete {
        let client = credential.disks().await?;
        let zone = format!("zones/{}/disks/", spec.zone);
        let owner = owner.to_string();
        futures::future::join_all(disks.iter().map(async |(_, source, _)| {
            let name = resource(spec, source).strip_prefix(&zone).filter(|name| !name.contains('/')).ok_or_else(|| error(format!("{source} is outside the configured project and zone")))?;
            let found = client.get().set_project(&spec.project).set_zone(&spec.zone).set_disk(name).send().await.map_err(sdk(Provider::Google, "read a disk affected by retirement"))?;
            let exclusive = found.id.is_some()
                && found.name.as_deref() == Some(name)
                && found.labels.get(ALLOCATION_LABEL) == Some(&owner)
                && matches!(found.users.as_slice(), [user] if instance.self_link.as_deref().is_some_and(|instance| resource(spec, user) == resource(spec, instance)));
            exclusive.then_some(()).ok_or_else(|| error(format!("{source} is missing, shared, or belongs to a different allocation")))
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    }
    Ok(disks)
}

pub(super) async fn disposition(
    client: &Instances,
    spec: &Compute,
    id: &str,
    instance: u64,
    (device, source): (&str, &str),
    desired: StorageDisposition,
    identity: Uuid,
) -> Result<Option<GoogleReceipt>, VendorsError> {
    let provider = Provider::Google;
    let current = existing(spec, id, instance, client).await?;
    let current = current
        .disks
        .iter()
        .find(|disk| disk.device_name.as_deref() == Some(device) && disk.source.as_deref().is_some_and(|path| resource(spec, path) == resource(spec, source)))
        .ok_or_else(|| sdk(provider, "change the Compute Engine disk's deletion policy")(format!("{source} is not attached at {id}/{device}")))?;
    let delete = desired == StorageDisposition::Delete;
    match current.auto_delete {
        Some(current) if current == delete => Ok(None),
        _ => client
            .set_disk_auto_delete()
            .set_project(&spec.project)
            .set_zone(&spec.zone)
            .set_instance(id)
            .set_device_name(device)
            .set_auto_delete(delete)
            .set_request_id(identity.to_string())
            .with_idempotency(true)
            .send()
            .await
            .map_err(sdk(provider, "change the Compute Engine disk's deletion policy"))
            .map_err(VendorsError::mutation)
            .and_then(|operation| receipt(id.to_owned(), &operation, Some(instance), identity).map(Some).map_err(VendorsError::unconfirmed)),
    }
}

// --- [SNAPSHOTS] -----------------------------------------------------------------------

pub(super) async fn snapshot(client: &Snapshots, project: &str, source_disk: &str, identity: Uuid) -> Result<(String, Operation), VendorsError> {
    let name = owned_name(identity);
    let body = Snapshot::new().set_name(&name).set_source_disk(source_disk).set_labels([(ALLOCATION_LABEL, identity.to_string())]);
    client
        .insert()
        .set_project(project)
        .set_request_id(identity.to_string())
        .with_idempotency(true)
        .set_body(body)
        .send()
        .await
        .map(|operation| (name, operation))
        .map_err(sdk(Provider::Google, "start the Compute Engine disk snapshot"))
        .map_err(VendorsError::mutation)
}

pub(super) async fn recover_snapshot(client: &Snapshots, project: &str, identity: Uuid) -> Result<Option<Snapshot>, VendorsError> {
    let name = owned_name(identity);
    let found = client.get().set_project(project).set_snapshot(&name).send().await;
    recovered(found, identity, "recover the Compute Engine snapshot", |snapshot| snapshot.name.as_deref() == Some(&name) && snapshot.labels.get(ALLOCATION_LABEL) == Some(&identity.to_string()))
}

// --- [IMAGES] --------------------------------------------------------------------------

pub(super) async fn image(client: &Images, project: &str, source_disk: &str, identity: Uuid) -> Result<(String, Operation), VendorsError> {
    let name = owned_name(identity);
    let body = Image::new().set_name(&name).set_source_disk(source_disk).set_labels([(ALLOCATION_LABEL, identity.to_string())]);
    client
        .insert()
        .set_project(project)
        .set_request_id(identity.to_string())
        .with_idempotency(true)
        .set_body(body)
        .send()
        .await
        .map(|operation| (name, operation))
        .map_err(sdk(Provider::Google, "capture the Compute Engine disk image"))
        .map_err(VendorsError::mutation)
}

pub(super) async fn recover_image(client: &Images, project: &str, identity: Uuid) -> Result<Option<Image>, VendorsError> {
    let name = owned_name(identity);
    let found = client.get().set_project(project).set_image(&name).send().await;
    recovered(found, identity, "recover the Compute Engine image", |image| image.name.as_deref() == Some(&name) && image.labels.get(ALLOCATION_LABEL) == Some(&identity.to_string()))
}

pub(super) fn owned_name(identity: Uuid) -> String { format!("resource-{}", identity.simple()) }

pub(super) fn recovered<T>(found: Result<T, google_cloud_gax::error::Error>, identity: Uuid, operation: &'static str, owns: impl FnOnce(&T) -> bool) -> Result<Option<T>, VendorsError> {
    match found {
        Ok(found) => owns(&found).then_some(Some(found)).ok_or_else(|| sdk(Provider::Google, operation)(format!("allocation {identity} belongs to a different resource"))),
        Err(error) => {
            let error = sdk(Provider::Google, operation)(error);
            match error.status() {
                Some(reqwest::StatusCode::NOT_FOUND) => Ok(None),
                _ => Err(error),
            }
        }
    }
}
