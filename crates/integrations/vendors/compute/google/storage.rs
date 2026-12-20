use core::num::NonZero;

use google_cloud_compute_v1::client::{Disks, Images, Instances, Snapshots};
use google_cloud_compute_v1::model::{AttachedDisk, Disk, DisksResizeRequest, Image, Operation, Snapshot, ZoneSetLabelsRequest};
use uuid::Uuid;
use zirbana_document::machine::StorageDisposition;
use zirbana_document::provider::google::Compute;

use super::{Receipt, existing, receipt, resource};
use crate::account::Provider;
use crate::compute::ALLOCATION_LABEL;
use crate::error::{VendorsError, sdk};

// --- [DISKS] ---------------------------------------------------------------------------

pub async fn volume(client: &Disks, spec: &Compute, mut disk: Disk, identity: Uuid) -> Result<(String, Operation), VendorsError> {
    let name = owned_name(identity);
    disk.labels.insert(ALLOCATION_LABEL.to_owned(), identity.to_string());
    client
        .insert()
        .set_project(&spec.project)
        .set_zone(&spec.zone)
        .set_request_id(identity.to_string())
        .set_body(disk.set_name(&name))
        .send()
        .await
        .map(|operation| (name, operation))
        .map_err(sdk(Provider::Google, "create the Compute Engine disk"))
}

pub async fn recover_volume(client: &Disks, spec: &Compute, identity: Uuid) -> Result<Option<Disk>, VendorsError> {
    let name = owned_name(identity);
    let found = client.get().set_project(&spec.project).set_zone(&spec.zone).set_disk(&name).send().await;
    recovered(found, identity, "recover the Compute Engine disk", |disk| disk.name.as_deref() == Some(&name) && disk.labels.get(ALLOCATION_LABEL) == Some(&identity.to_string()))
}

pub async fn adopt(client: &Disks, spec: &Compute, id: &str, immutable: u64, owner: Uuid) -> Result<Option<Operation>, VendorsError> {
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
                .set_body(ZoneSetLabelsRequest::new().set_label_fingerprint(fingerprint).set_labels(labels))
                .send()
                .await
                .map(Some)
                .map_err(sdk(Provider::Google, "adopt the Compute Engine disk"))
        }
    }
}

pub(in crate::compute) async fn disk(client: &Disks, spec: &Compute, id: &str, immutable: u64) -> Result<Disk, VendorsError> {
    let error = sdk(Provider::Google, "observe the Compute Engine disk");
    let found = client.get().set_project(&spec.project).set_zone(&spec.zone).set_disk(id).send().await.map_err(error)?;
    (found.id == Some(immutable) && found.name.as_deref() == Some(id))
        .then_some(found)
        .ok_or_else(|| sdk(Provider::Google, "identify the Compute Engine disk")(format!("{id} no longer identifies disk {immutable}")))
}

pub async fn grow(client: &Disks, spec: &Compute, id: &str, immutable: u64, size: NonZero<u32>, identity: Uuid) -> Result<Option<Operation>, VendorsError> {
    let provider = Provider::Google;
    let current = disk(client, spec, id, immutable).await?.size_gb.ok_or_else(|| sdk(provider, "read the Compute Engine disk size")(id.to_owned()))?;
    let size = i64::from(size.get());
    match size.cmp(&current) {
        core::cmp::Ordering::Equal => Ok(None),
        core::cmp::Ordering::Greater => client
            .resize()
            .set_project(&spec.project)
            .set_zone(&spec.zone)
            .set_disk(id)
            .set_request_id(identity.to_string())
            .set_body(DisksResizeRequest::new().set_size_gb(size))
            .send()
            .await
            .map(Some)
            .map_err(sdk(provider, "grow the Compute Engine disk")),
        core::cmp::Ordering::Less => Err(sdk(provider, "grow the Compute Engine disk")(format!("{id} cannot shrink from {current} GiB to {size} GiB"))),
    }
}

// --- [ATTACHMENTS] ---------------------------------------------------------------------

pub async fn attach(client: &Instances, spec: &Compute, id: &str, instance: u64, disk: AttachedDisk, identity: Uuid) -> Result<Option<Receipt>, VendorsError> {
    let provider = Provider::Google;
    let current = existing(spec, id, instance, client).await?;
    let (device, source) = disk
        .device_name
        .as_deref()
        .zip(disk.source.as_deref())
        .filter(|_| disk.boot != Some(true) && disk.initialize_params.is_none())
        .ok_or_else(|| sdk(provider, "attach the Compute Engine data disk")(format!("{id} needs an existing disk and a destination device name")))?;
    match current.disks.iter().find(|disk| disk.device_name.as_deref() == Some(device)) {
        Some(current)
            if current.source.as_deref().is_some_and(|path| resource(spec, path) == resource(spec, source))
                && disk.mode.as_ref().is_none_or(|mode| current.mode.as_ref() == Some(mode))
                && disk.auto_delete.is_none_or(|delete| current.auto_delete == Some(delete)) =>
            Ok(None),
        Some(_) => Err(sdk(provider, "attach the Compute Engine data disk")(format!("{id} already has a different attachment at {device}"))),
        None => client
            .attach_disk()
            .set_project(&spec.project)
            .set_zone(&spec.zone)
            .set_instance(id)
            .set_request_id(identity.to_string())
            .set_body(disk)
            .send()
            .await
            .map_err(sdk(provider, "attach the Compute Engine data disk"))
            .and_then(|operation| receipt(id.to_owned(), operation, Some(instance), identity).map(Some)),
    }
}

pub async fn detach(client: &Instances, spec: &Compute, id: &str, instance: u64, (device, source): (&str, &str), identity: Uuid) -> Result<Option<Receipt>, VendorsError> {
    let provider = Provider::Google;
    let current = existing(spec, id, instance, client).await?;
    match current.disks.iter().find(|disk| disk.device_name.as_deref() == Some(device)) {
        None => Ok(None),
        Some(disk) if disk.boot != Some(true) && disk.source.as_deref().is_some_and(|path| resource(spec, path) == resource(spec, source)) => client
            .detach_disk()
            .set_project(&spec.project)
            .set_zone(&spec.zone)
            .set_instance(id)
            .set_device_name(device)
            .set_request_id(identity.to_string())
            .send()
            .await
            .map_err(sdk(provider, "detach the Compute Engine data disk"))
            .and_then(|operation| receipt(id.to_owned(), operation, Some(instance), identity).map(Some)),
        Some(_) => Err(sdk(provider, "detach the Compute Engine data disk")(format!("{id}/{device} is a boot disk or no longer refers to {source}"))),
    }
}

pub async fn disposition(
    client: &Instances,
    spec: &Compute,
    id: &str,
    instance: u64,
    (device, source): (&str, &str),
    desired: StorageDisposition,
    identity: Uuid,
) -> Result<Option<Receipt>, VendorsError> {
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
            .send()
            .await
            .map_err(sdk(provider, "change the Compute Engine disk's deletion policy"))
            .and_then(|operation| receipt(id.to_owned(), operation, Some(instance), identity).map(Some)),
    }
}

// --- [SNAPSHOTS] -----------------------------------------------------------------------

pub async fn snapshot(client: &Snapshots, project: &str, source_disk: &str, identity: Uuid) -> Result<(String, Operation), VendorsError> {
    let name = owned_name(identity);
    let body = Snapshot::new().set_name(&name).set_source_disk(source_disk).set_labels([(ALLOCATION_LABEL, identity.to_string())]);
    client
        .insert()
        .set_project(project)
        .set_request_id(identity.to_string())
        .set_body(body)
        .send()
        .await
        .map(|operation| (name, operation))
        .map_err(sdk(Provider::Google, "start the Compute Engine disk snapshot"))
}

pub async fn recover_snapshot(client: &Snapshots, project: &str, identity: Uuid) -> Result<Option<Snapshot>, VendorsError> {
    let name = owned_name(identity);
    let found = client.get().set_project(project).set_snapshot(&name).send().await;
    recovered(found, identity, "recover the Compute Engine snapshot", |snapshot| snapshot.name.as_deref() == Some(&name) && snapshot.labels.get(ALLOCATION_LABEL) == Some(&identity.to_string()))
}

// --- [IMAGES] --------------------------------------------------------------------------

pub async fn image(client: &Images, project: &str, source_disk: &str, identity: Uuid) -> Result<(String, Operation), VendorsError> {
    let name = owned_name(identity);
    let body = Image::new().set_name(&name).set_source_disk(source_disk).set_labels([(ALLOCATION_LABEL, identity.to_string())]);
    client
        .insert()
        .set_project(project)
        .set_request_id(identity.to_string())
        .set_body(body)
        .send()
        .await
        .map(|operation| (name, operation))
        .map_err(sdk(Provider::Google, "capture the Compute Engine disk image"))
}

pub async fn recover_image(client: &Images, project: &str, identity: Uuid) -> Result<Option<Image>, VendorsError> {
    let name = owned_name(identity);
    let found = client.get().set_project(project).set_image(&name).send().await;
    recovered(found, identity, "recover the Compute Engine image", |image| image.name.as_deref() == Some(&name) && image.labels.get(ALLOCATION_LABEL) == Some(&identity.to_string()))
}

pub(super) fn owned_name(identity: Uuid) -> String { format!("resource-{}", identity.simple()) }

pub(super) fn recovered<T>(found: Result<T, google_cloud_gax::error::Error>, identity: Uuid, operation: &'static str, owns: impl FnOnce(&T) -> bool) -> Result<Option<T>, VendorsError> {
    let failed = sdk(Provider::Google, operation);
    match found {
        Ok(found) => owns(&found).then_some(Some(found)).ok_or_else(|| sdk(Provider::Google, operation)(format!("allocation {identity} belongs to a different resource"))),
        Err(error) if error.http_status_code() == Some(404) => Ok(None),
        Err(error) => Err(failed(error)),
    }
}
