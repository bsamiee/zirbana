use core::num::NonZero;

use rsdo::types::{SnapshotsGetResponseSnapshotResourceType, VolumesCreateBody, VolumesCreateBodySubtype0, VolumesGetResponseVolume};
use uuid::Uuid;
use zirbana_document::machine::assets::AddressFamily;
use zirbana_document::provider::digitalocean::Server;

use super::{Attachment, Change, Details, Identity, Lookup, Object, Receipt, Resource, gibibytes, resource};
use crate::account::Provider;
use crate::compute::digitalocean::storage::{self, ReservedAddressAssignment, SnapshotId, VolumeChange};
use crate::compute::{ALLOCATION_LABEL, AllocationError, droplet_tag};
use crate::error::{VendorsError, sdk};

pub(super) async fn find(token: &str, spec: &Server, object: Object<'_>, lookup: Lookup<'_>) -> Result<Option<Resource>, VendorsError> {
    let provider = Provider::Digitalocean;
    match (object, lookup) {
        (Object::Disk, Lookup::Native(id)) => {
            let id = id.parse().map_err(sdk(provider, "decode the block volume ID"))?;
            storage::volume(id, token).await?.map(disk).transpose()
        }
        (Object::Disk, Lookup::Attempt(attempt)) => {
            let region = region(spec)?.parse().map_err(sdk(provider, "decode the block volume region"))?;
            storage::recover_volume(&owned_name(attempt), region, &droplet_tag(attempt), token).await?.map(disk).transpose()
        }
        (Object::Snapshot { .. }, Lookup::Native(id)) => {
            let id = id.parse().map_err(sdk(provider, "decode the volume snapshot ID"))?;
            let observed = storage::snapshot(SnapshotId::Volume(id), token).await?;
            Ok(observed.filter(|snapshot| snapshot.resource_type == SnapshotsGetResponseSnapshotResourceType::Volume).map(|snapshot| resource(&snapshot.id, &snapshot.id, true, Details::Snapshot)))
        }
        (Object::Snapshot { disk: Some(disk) }, Lookup::Attempt(attempt)) => {
            let id = disk.id.parse().map_err(sdk(provider, "decode the source volume ID"))?;
            Ok(storage::recover_volume_snapshot(id, &owned_name(attempt), &droplet_tag(attempt), token).await?.map(|id| {
                let id = id.to_string();
                resource(&id, &id, true, Details::Snapshot)
            }))
        }
        (Object::Snapshot { disk: None }, Lookup::Attempt(_)) => Ok(None),
        (Object::Image { .. }, Lookup::Native(id)) => {
            let id = id.parse().map_err(sdk(provider, "decode the Droplet image ID"))?;
            let observed = storage::snapshot(SnapshotId::Droplet(id), token).await?;
            Ok(observed.filter(|snapshot| snapshot.resource_type == SnapshotsGetResponseSnapshotResourceType::Droplet).map(|snapshot| resource(&snapshot.id, &snapshot.id, true, Details::Image)))
        }
        (Object::Image { machine: Some(machine) }, Lookup::Attempt(attempt)) => {
            let id = machine.id.parse().map_err(sdk(provider, "decode the Droplet ID"))?;
            let owner = machine.allocation.ok_or_else(|| sdk(provider, "recover a Droplet image")("the source Droplet has no recorded owner"))?;
            Ok(storage::recover_image(id, &owned_name(attempt), &droplet_tag(owner), token).await?.map(|id| {
                let id = id.to_string();
                resource(&id, &id, true, Details::Image)
            }))
        }
        (Object::Image { machine: None }, Lookup::Attempt(_)) => Ok(None),
        (Object::Address, Lookup::Native(id)) => {
            let id = id.parse().map_err(sdk(provider, "decode the reserved IP"))?;
            storage::address(id, token)
                .await?
                .map(|native| {
                    spec.region
                        .as_deref()
                        .is_none_or(|region| native.region.as_deref() == Some(region))
                        .then_some(())
                        .ok_or_else(|| sdk(provider, "locate the reserved IP")("the observed address is in another region"))?;
                    let assigned = native.assigned_to.map(|droplet| Attachment { machine: droplet.to_string(), interface: None });
                    let ip = native.address.to_string();
                    Ok(resource(&ip, &ip, true, Details::Address { ip: Some(native.address), assigned: assigned.into_iter().collect() }))
                })
                .transpose()
        }
        (Object::Address, Lookup::Attempt(_)) => Ok(None),
    }
}

pub(super) async fn change(token: &str, spec: &Server, change: Change<'_>, attempt: Uuid) -> Result<Receipt, AllocationError> {
    let provider = Provider::Digitalocean;
    let rejected = |reason| AllocationError::Rejected(sdk(provider, "interpret the block storage request")(reason));
    let native_id = |id: &str| id.parse::<Uuid>().map_err(sdk(provider, "decode a block volume ID")).map_err(AllocationError::Rejected);
    let volume_id = |identity: &Identity| {
        let id = native_id(&identity.id)?;
        (id == native_id(&identity.immutable)?).then_some(id).ok_or_else(|| rejected("the block volume differs from its recorded identity"))
    };
    let machine_id = |id: &str, immutable: &str| {
        (id == immutable).then_some(()).ok_or_else(|| rejected("the Droplet does not match its recorded identity"))?;
        id.parse::<NonZero<u64>>().map_err(sdk(provider, "decode the Droplet ID")).map_err(AllocationError::Rejected)
    };
    let tag = |owner: Option<Uuid>| owner.map(droplet_tag).ok_or_else(|| rejected("the resource has no recorded ownership"));
    let changed = |id: &str, action: Option<crate::compute::digitalocean::ActionReceipt>| Receipt { id: Some(id.to_owned()), native: action.map(crate::compute::lifecycle::Receipt::Digitalocean) };
    match change {
        Change::CreateDisk { size, snapshot } => {
            let location = region(spec).map_err(AllocationError::Rejected)?;
            let name = owned_name(attempt);
            let owner = droplet_tag(attempt);
            let id = match snapshot {
                Some(snapshot) => storage::restore_volume(&name, location, volume_id(snapshot)?, &owner, token).await?,
                None => {
                    let body = VolumesCreateBody {
                        subtype_0: Some(VolumesCreateBodySubtype0 {
                            name,
                            region: location.parse().map_err(sdk(provider, "decode the block volume region")).map_err(AllocationError::Rejected)?,
                            size_gigabytes: i64::from(gibibytes(provider, size)?.get()),
                            snapshot_id: None,
                            tags: Some(vec![owner]),
                            created_at: None,
                            description: None,
                            droplet_ids: None,
                            filesystem_label: None,
                            filesystem_type: None,
                            id: None,
                        }),
                        subtype_1: None,
                    };
                    storage::create_volume(&body, token).await?
                }
            };
            Ok(Receipt::identified(id.to_string()))
        }
        Change::AdoptDisk { disk } => {
            storage::adopt_volume(volume_id(disk)?, &droplet_tag(attempt), token).await?;
            Ok(Receipt::identified(&disk.id))
        }
        Change::GrowDisk { disk, size, owner } => {
            let size_gib = gibibytes(provider, size)?.get().into();
            let size_gib = NonZero::new(size_gib).ok_or_else(|| rejected("the requested block volume is empty"))?;
            storage::change_volume(volume_id(disk)?, VolumeChange::Resize { size_gib }, &tag(owner)?, token).await.map(|action| changed(&disk.id, action))
        }
        Change::AttachDisk { disk, machine, slot: None, owner } =>
            storage::change_volume(volume_id(disk)?, VolumeChange::Attach(machine_id(machine.id, machine.immutable_id)?), &tag(owner)?, token).await.map(|action| changed(&disk.id, action)),
        Change::AttachDisk { .. } => Err(rejected("DigitalOcean assigns the block volume's device name")),
        Change::DetachDisk { disk, machine, owner, .. } =>
            storage::change_volume(volume_id(disk)?, VolumeChange::Detach(machine_id(machine.id, machine.immutable_id)?), &tag(owner)?, token).await.map(|action| changed(&disk.id, action)),
        Change::CaptureSnapshot { disk, owner } =>
            storage::create_volume_snapshot(volume_id(disk)?, &owned_name(attempt), &tag(owner)?, &droplet_tag(attempt), token).await.map(|snapshot| Receipt::identified(snapshot.id)),
        Change::ReserveAddress { family } => {
            let family = match family {
                AddressFamily::Ipv4 => storage::AddressFamily::Ipv4 { project: None },
                AddressFamily::Ipv6 => storage::AddressFamily::Ipv6,
            };
            storage::reserve_address(region(spec).map_err(AllocationError::Rejected)?, family, token).await.map(|reserved| changed(&reserved.ip.to_string(), reserved.action))
        }
        Change::AssignAddress { address, machine, interface: None, configuration: None } => {
            let ip = address.id.parse().map_err(sdk(provider, "decode the reserved IP")).map_err(AllocationError::Rejected)?;
            storage::set_address_assignment(ip, ReservedAddressAssignment::Assign(machine_id(machine.id, machine.immutable_id)?), token).await.map(|action| changed(&address.id, Some(action)))
        }
        Change::AssignAddress { .. } => Err(rejected("DigitalOcean assigns reserved IPs to a Droplet")),
        Change::UnassignAddress { address, machine, .. } => {
            let ip = address.id.parse().map_err(sdk(provider, "decode the reserved IP")).map_err(AllocationError::Rejected)?;
            let found = storage::address(ip, token).await.map_err(AllocationError::Rejected)?.ok_or_else(|| rejected("the reserved IP is missing"))?;
            let expected = machine_id(machine.id, machine.immutable_id)?;
            match found.assigned_to {
                None => Ok(Receipt::identified(&address.id)),
                Some(held) if held == expected => storage::set_address_assignment(ip, ReservedAddressAssignment::Unassign, token).await.map(|action| changed(&address.id, Some(action))),
                Some(_) => Err(rejected("the reserved IP is no longer assigned to the recorded Droplet")),
            }
        }
        Change::CaptureImage { machine } => storage::capture_image(machine_id(machine.id, machine.immutable_id)?, &owned_name(attempt), &tag(machine.allocation)?, token)
            .await
            .map(|receipt| Receipt { id: None, native: Some(crate::compute::lifecycle::Receipt::Digitalocean(receipt)) }),
    }
}

fn disk(held: VolumesGetResponseVolume) -> Result<Resource, VendorsError> {
    let missing = sdk(Provider::Digitalocean, "observe the block volume");
    let id = held.id.ok_or_else(|| missing("the provider omitted the volume ID"))?;
    let size = held.size_gigabytes.and_then(|gib| u64::try_from(gib).ok()).ok_or_else(|| missing("the provider omitted the volume capacity"))?;
    let attach = held.droplet_ids.ok_or_else(|| missing("the provider omitted the Droplet attachments"))?;
    let attached = attach.into_iter().map(|machine| Attachment { machine: machine.to_string(), interface: None }).collect();
    let mut observed = resource(&id, &id, true, Details::Disk { bytes: bytesize::ByteSize::gib(size).as_u64(), attached });
    observed.owner = held.tags.into_iter().flatten().find_map(|tag| tag.split_once(':').and_then(|(label, value)| (label == ALLOCATION_LABEL).then(|| value.parse().ok()).flatten()));
    Ok(observed)
}

fn region(spec: &Server) -> Result<&str, VendorsError> {
    spec.region.as_deref().ok_or_else(|| sdk(Provider::Digitalocean, "locate the block storage resource")("the machine capacity has no selected region"))
}

fn owned_name(attempt: Uuid) -> String { format!("volume-{}", attempt.simple()) }
