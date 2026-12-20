use itertools::Itertools;
use uuid::Uuid;
use zirbana_document::machine::assets::DiskSlot;

use super::super::lifecycle;
use crate::account::Provider;
use crate::compute::assets::{Attachment, Change, Details, Identity, Kind, Lookup, Object, Receipt, Resource, resource};
use crate::compute::incus::{Client, Device, ImageCapture, InstanceChange, OperationId, VolumeContent, VolumeSnapshotSource};
use crate::error::{VendorsError, sdk};

pub(in crate::compute) async fn find(client: &Client, project: &str, pool: Option<&str>, object: Object<'_>, lookup: Lookup<'_>) -> Result<Option<Resource>, VendorsError> {
    match object {
        Object::Disk => {
            let pool = storage_pool(pool)?;
            let name = match lookup {
                Lookup::Native(name) => name.to_owned(),
                Lookup::Attempt(attempt) => owned_name(attempt),
            };
            let Some(held) = client.volume(pool, &name).await? else { return Ok(None) };
            let owner = held.owner();
            match lookup {
                Lookup::Attempt(attempt) if owner != Some(attempt) => return Err(refused("recover the volume", "the native volume belongs to another owner")),
                _ => (),
            }
            let devices = client.volume_devices(pool, &held).await?;
            devices.iter().all(|device| device.project == project).then_some(()).ok_or_else(|| refused("observe the custom volume", "the volume is shared with another Incus project"))?;
            let attached = devices.into_iter().map(|device| Attachment { machine: device.instance, interface: Some(device.slot) }).collect();
            let bytes = held.config.get("size").and_then(|size| size.parse::<bytesize::ByteSize>().ok()).map(|size| size.as_u64());
            let mut observed = resource(&name, &format!("{pool}/{name}"), true, Details::Disk { bytes, attached });
            observed.owner = owner;
            Ok(Some(observed))
        }
        Object::Snapshot { disk } => {
            let pool = storage_pool(pool)?;
            let locator = match lookup {
                Lookup::Native(locator) => locator.to_owned(),
                Lookup::Attempt(attempt) => match disk {
                    Some(source) => format!("{}/{}", source.id, owned_name(attempt)),
                    None => return Ok(None),
                },
            };
            let (volume, label) = snapshot_parts(&locator)?;
            let snapshot = client.volume_snapshot(pool, volume, label).await?;
            Ok(snapshot.map(|snapshot| resource(&locator, &format!("{pool}/{locator}"), true, Details::Snapshot).owned(snapshot.owner())))
        }
        Object::Image { .. } => {
            let found = match lookup {
                Lookup::Native(id) => client.image(id).await?,
                Lookup::Attempt(attempt) => client.recover_image(&owned_name(attempt), attempt).await?,
            };
            Ok(found.map(|found| resource(&found.fingerprint, &found.fingerprint, true, Details::Image).owned(found.properties.get("user.allocation").and_then(|owner| owner.parse().ok()))))
        }
        Object::Address => Err(refused("observe an independent address", "Incus manages addresses through a network")),
    }
}

pub(in crate::compute) async fn change(client: &Client, pool: Option<&str>, change: Change<'_>, attempt: Uuid) -> Result<Receipt, VendorsError> {
    let owner = |owner: Option<Uuid>| owner.ok_or_else(|| refused("identify the allocation", "the resource has no recorded owner"));
    let receipt = |id: &str, operation: Option<OperationId>| Receipt { id: Some(id.to_owned()), native: operation.map(lifecycle::Receipt::Incus) };
    let named = owned_name(attempt);
    match change {
        Change::CreateDisk { size, snapshot } => {
            let pool = storage_pool(pool)?;
            let operation = match snapshot {
                None => client.create_volume(pool, &named, VolumeContent::Block, Some(size.0), attempt).await?,
                Some(snapshot) => {
                    let (source_pool, volume, label) =
                        snapshot.immutable.split('/').collect_tuple().ok_or_else(|| refused("restore the volume snapshot", "the source snapshot needs a pool, volume and snapshot name"))?;
                    client.create_volume_from_snapshot((pool, &named), VolumeContent::Block, Some(size.0), attempt, VolumeSnapshotSource { pool: source_pool, volume, snapshot: label }).await?
                }
            };
            Ok(receipt(&named, operation))
        }
        Change::AdoptDisk { disk } => client.adopt_volume(storage_pool(pool)?, &disk.id, attempt).await.map(|operation| receipt(&disk.id, operation)),
        Change::GrowDisk { disk, size, owner: allocation } => client.resize_volume(storage_pool(pool)?, &disk.id, size.0, owner(allocation)?).await.map(|operation| receipt(&disk.id, operation)),
        Change::AttachDisk { disk, machine, slot, .. } => {
            let observed = client.observe(machine.id).await?;
            (observed.id == machine.immutable_id).then_some(()).ok_or_else(|| refused("attach the volume", "the instance identity changed"))?;
            let name = match slot {
                Some(DiskSlot::Device(name)) => name,
                Some(DiskSlot::Lun(_)) => return Err(refused("attach the volume", "Incus uses a device name")),
                None => &disk.id,
            };
            let device = Device::Volume { pool: storage_pool(pool)?, name: &disk.id, path: None };
            client.change(machine.id, owner(machine.allocation)?, InstanceChange::Attach { name, device }).await.map(|operation| receipt(&disk.id, operation))
        }
        Change::DetachDisk { disk, machine, interface, .. } => {
            let observed = client.observe(machine.id).await?;
            (observed.id == machine.immutable_id).then_some(()).ok_or_else(|| refused("detach the volume", "the instance identity changed"))?;
            client
                .change(machine.id, owner(machine.allocation)?, InstanceChange::DetachVolume { label: interface.unwrap_or(&disk.id), pool: storage_pool(pool)?, volume: &disk.id })
                .await
                .map(|operation| receipt(&disk.id, operation))
        }
        Change::CaptureSnapshot { disk, owner: allocation } => {
            let operation = client.create_volume_snapshot(storage_pool(pool)?, &disk.id, &named, owner(allocation)?).await?;
            Ok(receipt(&format!("{}/{named}", disk.id), Some(operation)))
        }
        Change::CaptureImage { machine } => {
            let observed = client.observe(machine.id).await?;
            let owns = client.adopted(machine.id, owner(machine.allocation)?).await?;
            (owns && observed.id == machine.immutable_id && observed.stopped()).then_some(()).ok_or_else(|| refused("capture the image", "the source must be the stopped recorded instance"))?;
            let operation = client.capture_image(ImageCapture::Instance(machine.id), &named, attempt).await?;
            Ok(Receipt { id: None, native: Some(lifecycle::Receipt::Incus(operation)) })
        }
        Change::ReserveAddress { .. } | Change::AssignAddress { .. } | Change::UnassignAddress { .. } => Err(refused("change an independent address", "Incus manages addresses through a network")),
    }
}

fn storage_pool(pool: Option<&str>) -> Result<&str, VendorsError> { pool.ok_or_else(|| refused("locate the custom volume", "select a storage pool")) }

fn snapshot_parts(locator: &str) -> Result<(&str, &str), VendorsError> {
    locator.split('/').collect_tuple().ok_or_else(|| refused("read the volume snapshot", "use the volume name and snapshot name"))
}

fn refused(operation: &'static str, reason: &str) -> VendorsError { sdk(Provider::Incus, operation)(reason.to_owned()) }

fn owned_name(attempt: Uuid) -> String { format!("asset-{}", attempt.simple()) }

pub(in crate::compute) async fn retire(client: &Client, pool: Option<&str>, kind: Kind, identity: &Identity, owner: Uuid) -> Result<Receipt, VendorsError> {
    let id = identity.id.as_str();
    let change = match kind {
        Kind::Disk => client.remove_volume(storage_pool(pool)?, id, owner).await?,
        Kind::Snapshot => {
            let (volume, name) = snapshot_parts(id)?;
            client.remove_volume_snapshot(storage_pool(pool)?, volume, name, owner).await?
        }
        Kind::Image => client.remove_image(id, owner).await?,
        Kind::Address => return Err(refused("retire an independent address", "Incus manages addresses through a network")),
    };
    Ok(Receipt { id: Some(id.to_owned()), native: change.map(lifecycle::Receipt::Incus) })
}
