use core::num::NonZero;

use aws_sdk_ec2::Client;
use aws_sdk_ec2::config::Builder;
use aws_sdk_ec2::config::retry::RetryConfig;
use aws_sdk_ec2::operation::attach_volume::AttachVolumeOutput;
use aws_sdk_ec2::operation::create_image::CreateImageOutput;
use aws_sdk_ec2::operation::create_snapshot::CreateSnapshotOutput;
use aws_sdk_ec2::operation::create_volume::CreateVolumeOutput;
use aws_sdk_ec2::operation::detach_volume::DetachVolumeOutput;
use aws_sdk_ec2::operation::modify_instance_attribute::ModifyInstanceAttributeOutput;
use aws_sdk_ec2::operation::modify_volume::ModifyVolumeOutput;
use aws_sdk_ec2::types::{
    AttachmentStatus, DeviceType, EbsInstanceBlockDevice, EbsInstanceBlockDeviceSpecification, Filter, Image, Instance, InstanceBlockDeviceMappingSpecification, InstanceStateName, ResourceType,
    Snapshot, Tag, TagSpecification, Volume, VolumeAttachment, VolumeAttachmentState, VolumeState, VolumeType,
};
use aws_types::request_id::RequestId;
use itertools::Itertools;
use uuid::Uuid;
use zirbana::machine::StorageDisposition;

use crate::account::Provider;
use crate::compute::ALLOCATION_LABEL;
use crate::errors::{VendorsError, aws_error, aws_mutation, sdk};

// --- [VOLUMES] -------------------------------------------------------------------------

pub(super) async fn volume(client: &Client, zone: &str, size: NonZero<u32>, source: Option<&str>, kind: Option<VolumeType>, identity: Uuid) -> Result<CreateVolumeOutput, VendorsError> {
    let provider = Provider::Aws;
    let zones = client.describe_availability_zones().send().await.map_err(aws_error("resolve the EBS volume's Availability Zone"))?;
    let zone = zones
        .availability_zones()
        .iter()
        .find(|found| found.zone_name() == Some(zone) || found.zone_id() == Some(zone))
        .and_then(|found| found.zone_name())
        .ok_or_else(|| sdk(provider, "resolve the EBS volume's Availability Zone")(zone.to_owned()))?;
    let size = i32::try_from(size.get()).map_err(sdk(provider, "represent the EBS volume size in GiB"))?;
    client
        .create_volume()
        .availability_zone(zone)
        .size(size)
        .set_snapshot_id(source.map(str::to_owned))
        .volume_type(kind.unwrap_or(VolumeType::Gp3))
        .encrypted(true)
        .client_token(identity.to_string())
        .tag_specifications(marker(ResourceType::Volume, identity))
        .send()
        .await
        .map_err(aws_mutation("create the EBS volume"))
}

pub(super) async fn recover_volume(client: &Client, identity: Uuid) -> Result<Option<Volume>, VendorsError> {
    let found = client.describe_volumes().filters(filter(identity)).into_paginator().items().send().try_collect().await.map_err(aws_error("recover the EBS volume"))?;
    unique(found, &identity.to_string(), "recover the EBS volume")
}

pub(super) async fn find_volume(client: &Client, id: &str) -> Result<Option<Volume>, VendorsError> {
    let lookup = "observe the EBS volume";
    let found = client.describe_volumes().filters(attribute("volume-id", id)).into_paginator().items().send().try_collect().await.map_err(aws_error(lookup))?;
    unique(found.into_iter().filter(|item: &Volume| item.volume_id() == Some(id)), id, lookup)
}

pub(super) fn volume_owner(volume: &Volume) -> Option<&str> { volume.tags().iter().find(|tag| tag.key() == Some(ALLOCATION_LABEL)).and_then(|tag| tag.value()) }

pub(super) async fn adopt(client: &Client, id: &str, ownership: Uuid) -> Result<Option<String>, VendorsError> {
    let operation = sdk(Provider::Aws, "adopt the EBS volume");
    let volume = find_volume(client, id).await?.ok_or_else(|| operation(format!("{id} is absent")))?;
    let ownership = ownership.to_string();
    match volume_owner(&volume) {
        Some(tag) if tag == ownership => Ok(None),
        Some(tag) => Err(operation(format!("{id} already belongs to {tag}"))),
        None => match terminal_volume(&volume) {
            Some(state) => Err(operation(format!("{id} is in state {}", state.as_str()))),
            None => {
                let response = client.create_tags().resources(id).tags(Tag::builder().key(ALLOCATION_LABEL).value(ownership).build()).send().await.map_err(aws_mutation("adopt the EBS volume"))?;
                Ok(response.request_id().map(str::to_owned))
            }
        },
    }
}

pub(super) async fn grow(client: &Client, volume: &Volume, size: NonZero<u32>) -> Result<Option<ModifyVolumeOutput>, VendorsError> {
    let provider = Provider::Aws;
    let size = i32::try_from(size.get()).map_err(sdk(provider, "represent the EBS volume size in GiB"))?;
    let (id, current) = volume.volume_id().zip(volume.size()).ok_or_else(|| sdk(provider, "read the current EBS volume size")("the provider omitted the volume ID or size"))?;
    if let Some(state) = terminal_volume(volume) {
        return Err(sdk(provider, "grow the EBS volume")(format!("{id} is in state {}", state.as_str())));
    }
    match size.cmp(&current) {
        core::cmp::Ordering::Equal => Ok(None),
        core::cmp::Ordering::Greater => client.modify_volume().volume_id(id).size(size).send().await.map(Some).map_err(aws_mutation("grow the EBS volume")),
        core::cmp::Ordering::Less => Err(sdk(provider, "grow the EBS volume")(format!("{id} cannot shrink from {current} GiB to {size} GiB"))),
    }
}

// --- [ATTACHMENTS] ---------------------------------------------------------------------

pub(super) async fn attach(client: &Client, instance: &str, current: &Instance, found: &Volume, device: &str) -> Result<Option<AttachVolumeOutput>, VendorsError> {
    let provider = Provider::Aws;
    let volume = found.volume_id().ok_or_else(|| sdk(provider, "attach the EBS volume")("the provider omitted the volume ID"))?;
    match current.block_device_mappings().iter().find(|mapping| mapping.device_name() == Some(device) && mapping.ebs().and_then(EbsInstanceBlockDevice::status) != Some(&AttachmentStatus::Detached)) {
        Some(mapping) if mapping.ebs().and_then(EbsInstanceBlockDevice::volume_id) == Some(volume) => match mapping.ebs().and_then(EbsInstanceBlockDevice::status) {
            Some(AttachmentStatus::Detaching) => Err(sdk(provider, "attach the EBS volume")(format!("{volume} is detaching from {instance} at {device}"))),
            _ => Ok(None),
        },
        Some(_) => Err(sdk(provider, "attach the EBS volume")(format!("{instance} already owns a different device at {device}"))),
        None => {
            let zone = current.placement().and_then(|placement| placement.availability_zone());
            let same_zone = zone.zip(found.availability_zone()).is_some_and(|(instance_zone, disk_zone)| instance_zone == disk_zone);
            match active_attachments(found).at_most_one() {
                Ok(Some(attached))
                    if attached.instance_id() == Some(instance)
                        && attached.device() == Some(device)
                        && matches!(attached.state(), Some(VolumeAttachmentState::Attached | VolumeAttachmentState::Attaching)) =>
                    Ok(None),
                Ok(None) if same_zone && found.state() == Some(&VolumeState::Available) =>
                    client.attach_volume().instance_id(instance).volume_id(volume).device(device).send().await.map(Some).map_err(aws_mutation("attach the available EBS volume")),
                _ => Err(sdk(provider, "attach the EBS volume")(format!("{volume} must be available in the instance's zone {zone:?}"))),
            }
        }
    }
}

pub(super) async fn detach(client: &Client, instance: &str, current: &Instance, volume: &str) -> Result<Option<DetachVolumeOutput>, VendorsError> {
    match current
        .block_device_mappings()
        .iter()
        .find(|mapping| mapping.ebs().and_then(EbsInstanceBlockDevice::volume_id) == Some(volume) && mapping.ebs().and_then(EbsInstanceBlockDevice::status) != Some(&AttachmentStatus::Detached))
    {
        None => Ok(None),
        Some(mapping) => {
            let device = mapping
                .device_name()
                .filter(|device| Some(*device) != current.root_device_name())
                .ok_or_else(|| sdk(Provider::Aws, "detach the EBS data volume")(format!("{volume} is a boot volume or has no device on {instance}")))?;
            match mapping.ebs().and_then(EbsInstanceBlockDevice::status) {
                Some(AttachmentStatus::Detaching) => Ok(None),
                _ => client.detach_volume().instance_id(instance).volume_id(volume).device(device).send().await.map(Some).map_err(aws_mutation("detach the EBS data volume")),
            }
        }
    }
}

pub(super) async fn disposition(client: &Client, instance: &Instance, owner: Uuid, disposition: StorageDisposition) -> Result<Option<ModifyInstanceAttributeOutput>, VendorsError> {
    let error = sdk(Provider::Aws, "change the EBS volume's termination policy");
    let id = instance.instance_id().ok_or_else(|| error("the instance ID is absent".to_owned()))?;
    validate_disposition(client, instance, id, owner, disposition).await?;
    let delete = disposition == StorageDisposition::Delete;
    let updates = instance
        .block_device_mappings()
        .iter()
        .filter(|mapping| mapping.ebs().and_then(EbsInstanceBlockDevice::delete_on_termination) != Some(delete))
        .map(|mapping| {
            InstanceBlockDeviceMappingSpecification::builder()
                .set_device_name(mapping.device_name().map(str::to_owned))
                .ebs(EbsInstanceBlockDeviceSpecification::builder().delete_on_termination(delete).build())
                .build()
        })
        .collect::<Vec<_>>();
    if updates.is_empty() {
        Ok(None)
    } else {
        client.modify_instance_attribute().instance_id(id).set_block_device_mappings(Some(updates)).send().await.map(Some).map_err(aws_mutation("change the EBS volumes' termination policy"))
    }
}

pub(super) fn settled(instance: &Instance, disposition: StorageDisposition) -> bool {
    let delete = disposition == StorageDisposition::Delete;
    !instance.block_device_mappings().is_empty() && instance.block_device_mappings().iter().all(|mapping| mapping.ebs().and_then(EbsInstanceBlockDevice::delete_on_termination) == Some(delete))
}

pub(super) async fn prepared(client: &Client, instance: &Instance, owner: Uuid, disposition: StorageDisposition) -> Result<(), VendorsError> {
    let error = sdk(Provider::Aws, "confirm the EBS volumes' termination policy");
    let id = instance.instance_id().ok_or_else(|| error("the instance ID is absent".to_owned()))?;
    settled(instance, disposition).then_some(()).ok_or_else(|| error(format!("{id} does not yet report the prepared {disposition:?} disk policy")))?;
    validate_disposition(client, instance, id, owner, disposition).await
}

async fn validate_disposition(client: &Client, instance: &Instance, id: &str, owner: Uuid, disposition: StorageDisposition) -> Result<(), VendorsError> {
    let error = sdk(Provider::Aws, "identify the EBS volumes affected by retirement");
    let volumes = instance
        .block_device_mappings()
        .iter()
        .map(|mapping| mapping.device_name().and_then(|_| mapping.ebs()?.volume_id()).ok_or_else(|| error(format!("{id} has an unreported volume mapping"))))
        .collect::<Result<Vec<_>, _>>()?;
    (!volumes.is_empty()).then_some(()).ok_or_else(|| error(format!("{id} reported no block device mappings")))?;
    if disposition == StorageDisposition::Delete {
        let owner = owner.to_string();
        futures::future::join_all(volumes.into_iter().map(async |volume| {
            let held = find_volume(client, volume).await?;
            let exclusive = held
                .as_ref()
                .is_some_and(|disk| volume_owner(disk) == Some(owner.as_str()) && active_attachments(disk).at_most_one().ok().flatten().is_some_and(|attachment| attachment.instance_id() == Some(id)));
            exclusive.then_some(()).ok_or_else(|| error(format!("{volume} is missing, shared, or belongs to a different allocation")))
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    }
    Ok(())
}

// --- [SNAPSHOTS] -----------------------------------------------------------------------

pub(super) async fn snapshot(client: &Client, volume: &str, identity: Uuid) -> Result<CreateSnapshotOutput, VendorsError> {
    client
        .create_snapshot()
        .volume_id(volume)
        .tag_specifications(marker(ResourceType::Snapshot, identity))
        .customize()
        .config_override(once())
        .send()
        .await
        .map_err(aws_mutation("start the EBS snapshot"))
}

pub(super) async fn recover_snapshot(client: &Client, volume: Option<&str>, identity: Uuid) -> Result<Option<Snapshot>, VendorsError> {
    let owned = client
        .describe_snapshots()
        .owner_ids("self")
        .set_filters(Some(core::iter::once(filter(identity)).chain(volume.map(|volume| attribute("volume-id", volume))).collect()))
        .into_paginator()
        .items()
        .send()
        .try_collect()
        .await
        .map_err(aws_error("recover the EBS snapshot"))?;
    unique(owned, &identity.to_string(), "recover the EBS snapshot")
}

pub(super) async fn find_snapshot(client: &Client, id: &str) -> Result<Option<Snapshot>, VendorsError> {
    let lookup = "observe the EBS snapshot";
    let found = client.describe_snapshots().filters(attribute("snapshot-id", id)).into_paginator().items().send().try_collect().await.map_err(aws_error(lookup))?;
    unique(found.into_iter().filter(|item: &Snapshot| item.snapshot_id() == Some(id)), id, lookup)
}

// --- [IMAGES] --------------------------------------------------------------------------

pub(super) async fn image(client: &Client, id: &str, current: &Instance, identity: Uuid) -> Result<CreateImageOutput, VendorsError> {
    let () = (current.root_device_type() == Some(&DeviceType::Ebs) && current.state().and_then(|state| state.name()) == Some(&InstanceStateName::Stopped))
        .then_some(())
        .ok_or_else(|| sdk(Provider::Aws, "capture an EC2 machine image")(format!("{id} must be stopped with an EBS root device")))?;
    client
        .create_image()
        .instance_id(id)
        .name(format!("image-{}", identity.simple()))
        .no_reboot(true)
        .tag_specifications(marker(ResourceType::Image, identity))
        .tag_specifications(marker(ResourceType::Snapshot, identity))
        .customize()
        .config_override(once())
        .send()
        .await
        .map_err(aws_mutation("capture the EC2 machine image"))
}

pub(super) async fn recover_image(client: &Client, identity: Uuid) -> Result<Option<Image>, VendorsError> {
    let found = client
        .describe_images()
        .owners("self")
        .include_disabled(true)
        .filters(filter(identity))
        .into_paginator()
        .items()
        .send()
        .try_collect()
        .await
        .map_err(aws_error("recover the EC2 machine image"))?;
    unique(found, &identity.to_string(), "recover the EC2 machine image")
}

pub(super) async fn find_image(client: &Client, id: &str) -> Result<Option<Image>, VendorsError> {
    let lookup = "observe the EC2 machine image";
    let found = client.describe_images().include_disabled(true).filters(attribute("image-id", id)).into_paginator().items().send().try_collect().await.map_err(aws_error(lookup))?;
    unique(found.into_iter().filter(|item: &Image| item.image_id() == Some(id)), id, lookup)
}

fn active_attachments(volume: &Volume) -> impl Iterator<Item = &VolumeAttachment> { volume.attachments().iter().filter(|attachment| attachment.state() != Some(&VolumeAttachmentState::Detached)) }

fn terminal_volume(volume: &Volume) -> Option<&VolumeState> {
    match volume.state() {
        Some(state @ (VolumeState::Error | VolumeState::Deleting | VolumeState::Deleted)) => Some(state),
        _ => None,
    }
}

pub(super) fn marker(resource: ResourceType, identity: Uuid) -> TagSpecification {
    TagSpecification::builder().resource_type(resource).tags(Tag::builder().key(ALLOCATION_LABEL).value(identity.to_string()).build()).build()
}

pub(super) fn attribute(name: &str, value: &str) -> Filter { Filter::builder().name(name).values(value).build() }

pub(super) fn filter(identity: Uuid) -> Filter { attribute(&format!("tag:{ALLOCATION_LABEL}"), &identity.to_string()) }

pub(super) fn once() -> Builder { Builder::new().retry_config(RetryConfig::disabled()) }

pub(super) fn unique<T>(found: impl IntoIterator<Item = T>, identity: &str, operation: &'static str) -> Result<Option<T>, VendorsError> {
    found.into_iter().at_most_one().map_err(|_| sdk(Provider::Aws, operation)(format!("more than one resource has identity {identity}")))
}
