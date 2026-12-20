use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{Address, Image, ImageState, Snapshot, SnapshotState, Volume, VolumeAttachmentState, VolumeState};
use uuid::Uuid;
use zirbana_document::provider::aws::Ec2;
use zirbana_document::machine::assets::{AddressFamily, DiskSlot};

use super::{Attachment, Change, Details, Identity, Lookup, Object, Receipt, Resource, gibibytes, resource};
use crate::account::Provider;
use crate::compute::{AllocationError, aws};
use crate::error::{VendorsError, sdk};

pub(super) async fn find(client: &Client, spec: &Ec2, object: Object<'_>, lookup: Lookup<'_>) -> Result<Option<Resource>, VendorsError> {
    match object {
        Object::Disk =>
            lookup
                .observe(
                    async |id| aws::storage::find_volume(client, id).await,
                    async |attempt| aws::storage::recover_volume(client, attempt).await,
                    |volume| {
                        spec.zone
                            .as_deref()
                            .is_none_or(|zone| volume.availability_zone() == Some(zone) || volume.availability_zone_id() == Some(zone))
                            .then_some(())
                            .ok_or_else(|| sdk(Provider::Aws, "locate the EBS volume")("the observed volume is in another Availability Zone"))?;
                        disk(volume)
                    },
                )
                .await,
        Object::Snapshot { disk } =>
            lookup
                .observe(
                    async |id| aws::storage::find_snapshot(client, id).await,
                    async |attempt| match disk {
                        Some(source) => aws::storage::recover_snapshot(client, &source.id, attempt).await,
                        None => Ok(None),
                    },
                    snapshot,
                )
                .await,
        Object::Address => lookup.observe(async |id| aws::addresses::find(client, id).await, async |attempt| aws::addresses::recover(client, attempt).await, address).await,
        Object::Image { .. } => lookup.observe(async |id| aws::storage::find_image(client, id).await, async |attempt| aws::storage::recover_image(client, attempt).await, image).await,
    }
}

pub(super) async fn change(client: &Client, spec: &Ec2, change: Change<'_>, attempt: Uuid) -> Result<Receipt, AllocationError> {
    let provider = Provider::Aws;
    let rejected = |reason| AllocationError::Rejected(sdk(provider, "interpret the EC2 storage request")(reason));
    let mutation = AllocationError::Unconfirmed;
    let ready = |id: &str| Ok(Receipt::identified(id));
    let disk_identity = |disk: &Identity| (disk.id == disk.immutable).then_some(()).ok_or_else(|| rejected("the EBS volume ID differs from its recorded identity"));
    match change {
        Change::CreateDisk { size, snapshot } => {
            let zone = spec.zone.as_deref().ok_or_else(|| rejected("an EBS volume needs an explicit Availability Zone"))?;
            let native = aws::storage::volume(client, zone, gibibytes(provider, size)?, snapshot.map(|source| source.id.as_str()), None, attempt).await.map_err(mutation)?;
            native.volume_id().map(Receipt::identified).ok_or_else(|| mutation(sdk(provider, "read the EBS creation receipt")("the provider omitted the volume ID")))
        }
        Change::AdoptDisk { disk } => {
            disk_identity(disk)?;
            let native = aws::storage::adopt(client, &disk.id, attempt).await.map_err(mutation)?.map(crate::compute::lifecycle::Receipt::Aws);
            Ok(Receipt { id: Some(disk.id.clone()), native })
        }
        Change::GrowDisk { disk, size, owner } => {
            let volume = disk_for_change(client, disk, owner).await?;
            aws::storage::grow(client, &volume, gibibytes(provider, size)?).await.map_err(mutation)?;
            ready(&disk.id)
        }
        Change::AttachDisk { disk, machine, slot: Some(DiskSlot::Device(device)), owner } if machine.id == machine.immutable_id => {
            let volume = disk_for_change(client, disk, owner).await?;
            aws::storage::attach(client, machine.id, &volume, device).await.map_err(mutation)?;
            ready(&disk.id)
        }
        Change::AttachDisk { .. } => Err(rejected("an EBS attachment needs the recorded machine ID and an explicit device")),
        Change::DetachDisk { disk, machine, owner, .. } if machine.id == machine.immutable_id => {
            disk_for_change(client, disk, owner).await?;
            aws::storage::detach(client, machine.id, &disk.id).await.map_err(mutation)?;
            ready(&disk.id)
        }
        Change::DetachDisk { .. } => Err(rejected("the instance does not match its recorded identity")),
        Change::CaptureSnapshot { disk, owner } => {
            disk_for_change(client, disk, owner).await?;
            let native = aws::storage::snapshot(client, &disk.id, attempt).await.map_err(mutation)?;
            native.snapshot_id().map(Receipt::identified).ok_or_else(|| mutation(sdk(provider, "read the EBS snapshot receipt")("the provider omitted the snapshot ID")))
        }
        Change::ReserveAddress { family: AddressFamily::Ipv4 } => {
            let native = aws::addresses::reserve(client, attempt).await.map_err(mutation)?;
            native.allocation_id().map(Receipt::identified).ok_or_else(|| mutation(sdk(provider, "read the Elastic IP receipt")("the provider omitted the allocation ID")))
        }
        Change::ReserveAddress { family: AddressFamily::Ipv6 } => Err(rejected("Elastic IP allocation supplies IPv4")),
        Change::AssignAddress { address, machine, interface, .. } if machine.id == machine.immutable_id && address.id == address.immutable => {
            let interface = nic(client, machine.id, interface).await.map_err(AllocationError::Rejected)?;
            let native = aws::addresses::associate(client, &address.id, &interface).await.map_err(mutation)?;
            Ok(Receipt { id: Some(address.id.clone()), native: native.and_then(|receipt| receipt.association_id).map(crate::compute::lifecycle::Receipt::Aws) })
        }
        Change::AssignAddress { .. } => Err(rejected("the instance does not match its recorded identity")),
        Change::UnassignAddress { address, machine, interface } if machine.id == machine.immutable_id => {
            let interface = nic(client, machine.id, interface).await.map_err(AllocationError::Rejected)?;
            let native = aws::addresses::disassociate(client, &address.id, &interface).await.map_err(mutation)?.map(crate::compute::lifecycle::Receipt::Aws);
            Ok(Receipt { id: Some(address.id.clone()), native })
        }
        Change::UnassignAddress { .. } => Err(rejected("the instance does not match its recorded identity")),
        Change::CaptureImage { machine } if machine.id == machine.immutable_id => {
            let native = aws::storage::image(client, machine.id, attempt).await.map_err(mutation)?;
            native.image_id().map(Receipt::identified).ok_or_else(|| mutation(sdk(provider, "read the EC2 image receipt")("the provider omitted the image ID")))
        }
        Change::CaptureImage { .. } => Err(rejected("the instance does not match its recorded identity")),
    }
}

async fn disk_for_change(client: &Client, identity: &Identity, owner: Option<Uuid>) -> Result<Volume, AllocationError> {
    let error = sdk(Provider::Aws, "resolve the recorded EBS volume");
    let rejected = AllocationError::Rejected;
    (identity.id == identity.immutable).then_some(()).ok_or_else(|| rejected(error(format!("{} differs from its recorded identity", identity.id))))?;
    let found = aws::storage::find_volume(client, &identity.id).await.map_err(rejected)?.ok_or_else(|| rejected(error(format!("{} is absent", identity.id))))?;
    let expected = owner.map(|owner| owner.to_string());
    (expected.as_deref() == aws::storage::volume_owner(&found)).then_some(found).ok_or_else(|| rejected(error(format!("{} has different ownership", identity.id))))
}

async fn nic(client: &Client, instance: &str, requested: Option<&str>) -> Result<String, VendorsError> {
    let found = aws::find(client, instance).await?;
    let mut interfaces = found
        .as_ref()
        .into_iter()
        .flat_map(|machine| machine.network_interfaces())
        .filter(|interface| requested.map_or_else(|| interface.attachment().is_some_and(|attachment| attachment.device_index() == Some(0)), |id| interface.network_interface_id() == Some(id)));
    let first = interfaces.next().and_then(|interface| interface.network_interface_id());
    first.filter(|_| interfaces.next().is_none()).map(str::to_owned).ok_or_else(|| sdk(Provider::Aws, "identify the EC2 network interface")(instance.to_owned()))
}

fn disk(volume: Volume) -> Result<Resource, VendorsError> {
    let missing = sdk(Provider::Aws, "observe EBS disk identity and size");
    let id = volume.volume_id().ok_or_else(|| missing("the provider omitted the volume ID"))?;
    let gib = volume.size().and_then(|gib| u64::try_from(gib).ok()).ok_or_else(|| missing("the provider omitted the disk size"))?;
    let attached = volume
        .attachments()
        .iter()
        .map(|attached| {
            let machine = attached.instance_id().map(str::to_owned).ok_or_else(|| missing("the provider omitted the attached instance"))?;
            Ok::<_, VendorsError>(Attachment { machine, interface: attached.device().map(str::to_owned) })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let ready =
        matches!(volume.state(), Some(VolumeState::Available | VolumeState::InUse)) && volume.attachments().iter().all(|attachment| attachment.state() == Some(&VolumeAttachmentState::Attached));
    let mut observed = resource(id, id, ready, Details::Disk { bytes: bytesize::ByteSize::gib(gib).as_u64(), attached });
    observed.owner = aws::storage::volume_owner(&volume).and_then(|value| value.parse().ok());
    Ok(observed)
}

fn snapshot(native: Snapshot) -> Result<Resource, VendorsError> {
    let id = native.snapshot_id().ok_or_else(|| sdk(Provider::Aws, "observe EBS snapshot identity")("the provider omitted the snapshot ID"))?;
    Ok(resource(id, id, native.state() == Some(&SnapshotState::Completed), Details::Snapshot))
}

fn image(native: Image) -> Result<Resource, VendorsError> {
    let id = native.image_id().ok_or_else(|| sdk(Provider::Aws, "observe EC2 image identity")("the provider omitted the image ID"))?;
    Ok(resource(id, id, native.state() == Some(&ImageState::Available), Details::Image))
}

fn address(native: Address) -> Result<Resource, VendorsError> {
    let id = native.allocation_id().ok_or_else(|| sdk(Provider::Aws, "observe Elastic IP identity")("the provider omitted the allocation ID"))?;
    let ip = native.public_ip().map(str::parse).transpose().map_err(sdk(Provider::Aws, "decode the Elastic IP"))?;
    let assigned = native.network_interface_id().map(|interface| Attachment { machine: native.instance_id().unwrap_or(interface).to_owned(), interface: Some(interface.to_owned()) });
    Ok(resource(id, id, ip.is_some(), Details::Address { ip, assigned: assigned.into_iter().collect() }))
}
