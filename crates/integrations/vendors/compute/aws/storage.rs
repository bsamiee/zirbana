use core::num::NonZero;

use aws_sdk_ec2::Client;
use aws_sdk_ec2::config::Builder;
use aws_sdk_ec2::config::retry::RetryConfig;
use aws_sdk_ec2::operation::attach_volume::AttachVolumeOutput;
use aws_sdk_ec2::operation::create_image::CreateImageOutput;
use aws_sdk_ec2::operation::create_snapshot::CreateSnapshotOutput;
use aws_sdk_ec2::operation::create_volume::CreateVolumeOutput;
use aws_sdk_ec2::operation::detach_volume::DetachVolumeOutput;
use aws_sdk_ec2::operation::modify_volume::ModifyVolumeOutput;
use aws_sdk_ec2::types::{
    DeviceType, EbsInstanceBlockDeviceSpecification, Filter, Image, InstanceBlockDeviceMappingSpecification, InstanceStateName, ResourceType, Snapshot, Tag, TagSpecification, Volume,
    VolumeAttachmentState, VolumeState, VolumeType,
};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_document::machine::StorageDisposition;

use super::{existing, request_id};
use crate::account::Provider;
use crate::compute::ALLOCATION_LABEL;
use crate::error::{VendorsError, sdk};

// --- [VOLUMES] -------------------------------------------------------------------------

pub async fn volume(client: &Client, zone: &str, size: NonZero<u32>, source: Option<&str>, kind: Option<VolumeType>, identity: Uuid) -> Result<CreateVolumeOutput, VendorsError> {
    let provider = Provider::Aws;
    let zones = client.describe_availability_zones().send().await.map_err(sdk(provider, "resolve the EBS volume's Availability Zone"))?;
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
        .set_volume_type(kind)
        .client_token(identity.to_string())
        .tag_specifications(marker(ResourceType::Volume, identity))
        .send()
        .await
        .map_err(sdk(provider, "create the EBS volume"))
}

pub async fn recover_volume(client: &Client, identity: Uuid) -> Result<Option<Volume>, VendorsError> {
    let found = client.describe_volumes().filters(filter(identity)).into_paginator().items().send().try_collect().await.map_err(sdk(Provider::Aws, "recover the EBS volume"))?;
    unique(found, &identity.to_string(), "recover the EBS volume")
}

pub async fn find_volume(client: &Client, id: &str) -> Result<Option<Volume>, VendorsError> {
    let lookup = "observe the EBS volume";
    let found = client.describe_volumes().filters(attribute("volume-id", id)).into_paginator().items().send().try_collect().await.map_err(sdk(Provider::Aws, lookup))?;
    unique(found.into_iter().filter(|item: &Volume| item.volume_id() == Some(id)), id, lookup)
}

pub(in crate::compute) fn volume_owner(volume: &Volume) -> Option<&str> { volume.tags().iter().find(|tag| tag.key() == Some(ALLOCATION_LABEL)).and_then(|tag| tag.value()) }

pub async fn adopt(client: &Client, id: &str, ownership: Uuid) -> Result<Option<String>, VendorsError> {
    let operation = sdk(Provider::Aws, "adopt the EBS volume");
    let volume = find_volume(client, id).await?.ok_or_else(|| operation(format!("{id} is absent")))?;
    let ownership = ownership.to_string();
    match volume_owner(&volume) {
        Some(tag) if tag == ownership => Ok(None),
        Some(tag) => Err(operation(format!("{id} already belongs to {tag}"))),
        None => {
            let response = client.create_tags().resources(id).tags(Tag::builder().key(ALLOCATION_LABEL).value(ownership).build()).send().await.map_err(sdk(Provider::Aws, "adopt the EBS volume"))?;
            request_id(&response, id).map(Some)
        }
    }
}

pub(in crate::compute) async fn grow(client: &Client, volume: &Volume, size: NonZero<u32>) -> Result<Option<ModifyVolumeOutput>, VendorsError> {
    let provider = Provider::Aws;
    let size = i32::try_from(size.get()).map_err(sdk(provider, "represent the EBS volume size in GiB"))?;
    let (id, current) = volume.volume_id().zip(volume.size()).ok_or_else(|| sdk(provider, "read the current EBS volume size")("the provider omitted the volume ID or size"))?;
    match size.cmp(&current) {
        core::cmp::Ordering::Equal => Ok(None),
        core::cmp::Ordering::Greater => client.modify_volume().volume_id(id).size(size).send().await.map(Some).map_err(sdk(provider, "grow the EBS volume")),
        core::cmp::Ordering::Less => Err(sdk(provider, "grow the EBS volume")(format!("{id} cannot shrink from {current} GiB to {size} GiB"))),
    }
}

// --- [ATTACHMENTS] ---------------------------------------------------------------------

pub(in crate::compute) async fn attach(client: &Client, instance: &str, found: &Volume, device: &str) -> Result<Option<AttachVolumeOutput>, VendorsError> {
    let provider = Provider::Aws;
    let volume = found.volume_id().ok_or_else(|| sdk(provider, "attach the EBS volume")("the provider omitted the volume ID"))?;
    let current = existing(client, instance).await?;
    match current.block_device_mappings().iter().find(|mapping| mapping.device_name() == Some(device)) {
        Some(mapping) if mapping.ebs().and_then(|ebs| ebs.volume_id()) == Some(volume) => Ok(None),
        Some(_) => Err(sdk(provider, "attach the EBS volume")(format!("{instance} already owns a different device at {device}"))),
        None => {
            let zone = current.placement().and_then(|placement| placement.availability_zone());
            let same_zone = zone.zip(found.availability_zone()).is_some_and(|(instance, volume)| instance == volume);
            match found.attachments() {
                [attached]
                    if attached.instance_id() == Some(instance)
                        && attached.device() == Some(device)
                        && matches!(attached.state(), Some(VolumeAttachmentState::Attached | VolumeAttachmentState::Attaching)) =>
                    Ok(None),
                [] if same_zone && found.state() == Some(&VolumeState::Available) =>
                    client.attach_volume().instance_id(instance).volume_id(volume).device(device).send().await.map(Some).map_err(sdk(provider, "attach the available EBS volume")),
                _ => Err(sdk(provider, "attach the EBS volume")(format!("{volume} must be available in the instance's zone {zone:?}"))),
            }
        }
    }
}

pub async fn detach(client: &Client, instance: &str, volume: &str) -> Result<Option<DetachVolumeOutput>, VendorsError> {
    let current = existing(client, instance).await?;
    match current.block_device_mappings().iter().find(|mapping| mapping.ebs().and_then(|ebs| ebs.volume_id()) == Some(volume)) {
        None => Ok(None),
        Some(mapping) => {
            let device = mapping
                .device_name()
                .filter(|device| Some(*device) != current.root_device_name())
                .ok_or_else(|| sdk(Provider::Aws, "detach the EBS data volume")(format!("{volume} is a boot volume or has no device on {instance}")))?;
            client.detach_volume().instance_id(instance).volume_id(volume).device(device).send().await.map(Some).map_err(sdk(Provider::Aws, "detach the EBS data volume"))
        }
    }
}

pub async fn disposition(client: &Client, instance: &str, volume: &str, disposition: StorageDisposition) -> Result<Option<String>, VendorsError> {
    let current = existing(client, instance).await?;
    let (device, ebs) = current
        .block_device_mappings()
        .iter()
        .find_map(|mapping| mapping.ebs().filter(|ebs| ebs.volume_id() == Some(volume)).zip(mapping.device_name()).map(|(ebs, device)| (device, ebs)))
        .ok_or_else(|| sdk(Provider::Aws, "change the EBS volume's termination policy")(format!("{volume} is not attached to {instance}")))?;
    let delete = disposition == StorageDisposition::Delete;
    match ebs.delete_on_termination() {
        Some(current) if current == delete => Ok(None),
        _ => {
            let update = InstanceBlockDeviceMappingSpecification::builder().device_name(device).ebs(EbsInstanceBlockDeviceSpecification::builder().delete_on_termination(delete).build()).build();
            let response =
                client.modify_instance_attribute().instance_id(instance).block_device_mappings(update).send().await.map_err(sdk(Provider::Aws, "change the EBS volume's termination policy"))?;
            request_id(&response, instance).map(Some)
        }
    }
}

// --- [SNAPSHOTS] -----------------------------------------------------------------------

pub async fn snapshot(client: &Client, volume: &str, identity: Uuid) -> Result<CreateSnapshotOutput, VendorsError> {
    client
        .create_snapshot()
        .volume_id(volume)
        .tag_specifications(marker(ResourceType::Snapshot, identity))
        .customize()
        .config_override(once())
        .send()
        .await
        .map_err(sdk(Provider::Aws, "start the EBS snapshot"))
}

pub async fn recover_snapshot(client: &Client, volume: &str, identity: Uuid) -> Result<Option<Snapshot>, VendorsError> {
    let owned = client
        .describe_snapshots()
        .owner_ids("self")
        .filters(filter(identity))
        .filters(attribute("volume-id", volume))
        .into_paginator()
        .items()
        .send()
        .try_collect()
        .await
        .map_err(sdk(Provider::Aws, "recover the EBS snapshot"))?;
    unique(owned, &identity.to_string(), "recover the EBS snapshot")
}

pub async fn find_snapshot(client: &Client, id: &str) -> Result<Option<Snapshot>, VendorsError> {
    let lookup = "observe the EBS snapshot";
    let found = client.describe_snapshots().filters(attribute("snapshot-id", id)).into_paginator().items().send().try_collect().await.map_err(sdk(Provider::Aws, lookup))?;
    unique(found.into_iter().filter(|item: &Snapshot| item.snapshot_id() == Some(id)), id, lookup)
}

// --- [IMAGES] --------------------------------------------------------------------------

pub async fn image(client: &Client, id: &str, identity: Uuid) -> Result<CreateImageOutput, VendorsError> {
    let current = existing(client, id).await?;
    let () = (current.root_device_type() == Some(&DeviceType::Ebs) && current.state().and_then(|state| state.name()) == Some(&InstanceStateName::Stopped))
        .then_some(())
        .ok_or_else(|| sdk(Provider::Aws, "capture an EC2 machine image")(format!("{id} must be stopped with an EBS root device")))?;
    client
        .create_image()
        .instance_id(id)
        .name(format!("image-{}", identity.simple()))
        .no_reboot(true)
        .tag_specifications(marker(ResourceType::Image, identity))
        .customize()
        .config_override(once())
        .send()
        .await
        .map_err(sdk(Provider::Aws, "capture the EC2 machine image"))
}

pub async fn recover_image(client: &Client, identity: Uuid) -> Result<Option<Image>, VendorsError> {
    let found = client.describe_images().owners("self").filters(filter(identity)).into_paginator().items().send().try_collect().await.map_err(sdk(Provider::Aws, "recover the EC2 machine image"))?;
    unique(found, &identity.to_string(), "recover the EC2 machine image")
}

pub async fn find_image(client: &Client, id: &str) -> Result<Option<Image>, VendorsError> {
    let lookup = "observe the EC2 machine image";
    let found = client.describe_images().filters(attribute("image-id", id)).into_paginator().items().send().try_collect().await.map_err(sdk(Provider::Aws, lookup))?;
    unique(found.into_iter().filter(|item: &Image| item.image_id() == Some(id)), id, lookup)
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
