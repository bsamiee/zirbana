use core::cmp::Ordering;
use core::num::NonZero;
use std::collections::BTreeSet;

use aws_sdk_ec2::Client;
use aws_sdk_ec2::error::ProvideErrorMetadata;
use aws_sdk_ec2::types::{
    AttachmentStatus, EbsInstanceBlockDevice, Instance, ResourceType, Snapshot, SnapshotState, Tag, Volume, VolumeAttachment, VolumeAttachmentState, VolumeModificationState, VolumeState, VolumeType,
};
use aws_types::SdkConfig;
use bytesize::ByteSize;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{read_error, write_error};
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{Attachment, Disk, Slot, gibibytes};
use crate::machines::MachineIdentity;
use crate::machines::aws::{Effect, OWNER_TAG, Operation, attribute, is_ready, machine_for, own_account, owner_tags, selection, tagged_owner, unique, without_retry};
use crate::resource::{Found, Identity, Lookup, Submitted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Disks {
    client: Client,
    zone: Option<String>,
}

impl Disks {
    #[must_use]
    pub fn new(config: &SdkConfig, zone: Option<String>) -> Self { Self { client: Client::new(config), zone } }

    pub(crate) async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Found<Disk>>, ProviderError> { find(&self.client, lookup).await?.map(|volume| self.describe(&volume)).transpose() }

    pub(crate) async fn create(&self, bytes: NonZero<u64>, snapshot: Option<&Identity>, owner: Uuid) -> Result<Submitted, ProviderError> {
        let rejected = ProviderError::sdk(Provider::Aws, "create the EBS volume");
        let zone = self.zone.as_deref().ok_or_else(|| rejected("an EBS volume needs an explicit Availability Zone"))?;
        let zones = self.client.describe_availability_zones().send().await.map_err(read_error("resolve the EBS volume's Availability Zone"))?;
        let zone = zones
            .availability_zones()
            .iter()
            .find(|found| found.zone_name() == Some(zone) || found.zone_id() == Some(zone))
            .and_then(|found| found.zone_name())
            .ok_or_else(|| ProviderError::sdk(Provider::Aws, "resolve the EBS volume's Availability Zone")(zone.to_owned()))?;
        let created = self
            .client
            .create_volume()
            .availability_zone(zone)
            .size(size(bytes)?)
            .set_snapshot_id(snapshot.map(|source| source.id.clone()))
            .volume_type(VolumeType::Gp3)
            .encrypted(true)
            .client_token(owner.to_string())
            .tag_specifications(owner_tags(ResourceType::Volume, owner))
            .send()
            .await
            .map_err(write_error("create the EBS volume"))?;
        created_as(created.volume_id(), Effect::Create(owner))
    }

    pub(crate) async fn adopt(&self, disk: &Identity, owner: Uuid) -> Result<Submitted, ProviderError> {
        let id = disk.id.as_str();
        let operation = ProviderError::sdk(Provider::Aws, "adopt the EBS volume");
        let volume = find(&self.client, Lookup::Id(id)).await?.ok_or_else(|| operation(format!("{id} is absent")))?;
        let ownership = owner.to_string();
        match self::owner(&volume) {
            Some(tag) if tag == ownership => Ok(Submitted::unchanged(id)),
            Some(tag) => Err(operation(format!("{id} already belongs to {tag}"))),
            None => match failed_state(&volume) {
                Some(state) => Err(operation(format!("{id} is in state {}", state.as_str()))),
                None => {
                    self.client.create_tags().resources(id).tags(Tag::builder().key(OWNER_TAG).value(ownership).build()).send().await.map_err(write_error("adopt the EBS volume"))?;
                    Ok(Submitted::new(id, Some(Operation::new(id, Effect::Adopt(owner)))))
                }
            },
        }
    }

    pub(crate) async fn grow(&self, disk: &Identity, bytes: NonZero<u64>, owner: Option<Uuid>, _request: Uuid) -> Result<Submitted, ProviderError> {
        let error = ProviderError::sdk(Provider::Aws, "grow the EBS volume");
        let volume = self.owned(disk, owner).await?;
        let size = size(bytes)?;
        let current = volume.size().ok_or_else(|| ProviderError::incomplete(Provider::Aws, &disk.id))?;
        if let Some(state) = failed_state(&volume) {
            return Err(error(format!("{} is in state {}", disk.id, state.as_str())));
        }
        match size.cmp(&current) {
            Ordering::Equal => Ok(Submitted::unchanged(&disk.id)),
            Ordering::Greater => {
                self.client.modify_volume().volume_id(&disk.id).size(size).send().await.map_err(write_error("grow the EBS volume"))?;
                Ok(Submitted::new(&disk.id, Some(Operation::new(&disk.id, Effect::Grow(size)))))
            }
            Ordering::Less => Err(error(format!("{} cannot shrink from {current} GiB to {size} GiB", disk.id))),
        }
    }

    pub(crate) async fn attach(&self, disk: &Identity, machine: MachineIdentity<'_>, slot: Option<&Slot>, owner: Option<Uuid>, _request: Uuid) -> Result<Submitted, ProviderError> {
        let (current_result, volume_result) = futures::join!(machine_for(&self.client, self.zone.as_deref(), machine), self.owned(disk, owner));
        let (current, found) = (current_result?, volume_result?);
        let (instance, volume) = (machine.id, disk.id.as_str());
        let device = match slot {
            Some(Slot::Device(device)) => device.clone(),
            Some(Slot::Lun(_)) => return Err(ProviderError::sdk(Provider::Aws, "attach the EBS volume")("EBS attachments use a device name")),
            None => free_device(instance, &current, &found)?,
        };
        let device = device.as_str();
        let provider = Provider::Aws;
        match current
            .block_device_mappings()
            .iter()
            .find(|mapping| mapping.device_name() == Some(device) && mapping.ebs().and_then(EbsInstanceBlockDevice::status) != Some(&AttachmentStatus::Detached))
        {
            Some(mapping) if mapping.ebs().and_then(EbsInstanceBlockDevice::volume_id) == Some(volume) => match mapping.ebs().and_then(EbsInstanceBlockDevice::status) {
                Some(AttachmentStatus::Detaching) => Err(ProviderError::sdk(provider, "attach the EBS volume")(format!("{volume} is detaching from {instance} at {device}"))),
                _ => Ok(Submitted::unchanged(volume)),
            },
            Some(_) => Err(ProviderError::sdk(provider, "attach the EBS volume")(format!("{instance} already owns a different device at {device}"))),
            None => {
                let zone = current.placement().and_then(|placement| placement.availability_zone());
                let same_zone = zone.zip(found.availability_zone()).is_some_and(|(instance_zone, disk_zone)| instance_zone == disk_zone);
                match active_attachments(&found).at_most_one() {
                    Ok(Some(attached))
                        if attached.instance_id() == Some(instance)
                            && attached.device() == Some(device)
                            && matches!(attached.state(), Some(VolumeAttachmentState::Attached | VolumeAttachmentState::Attaching)) =>
                        Ok(Submitted::unchanged(volume)),
                    Ok(None) if same_zone && found.state() == Some(&VolumeState::Available) => {
                        self.client.attach_volume().instance_id(instance).volume_id(volume).device(device).send().await.map_err(write_error("attach the available EBS volume"))?;
                        Ok(Submitted::new(volume, Some(Operation::new(volume, Effect::Attach { instance: instance.to_owned(), device: device.to_owned() }))))
                    }
                    _ => Err(ProviderError::sdk(provider, "attach the EBS volume")(format!("{volume} must be available in the instance's zone {zone:?}"))),
                }
            }
        }
    }

    pub(crate) async fn detach(&self, disk: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, owner: Option<Uuid>, _request: Uuid) -> Result<Submitted, ProviderError> {
        let (current_result, volume_result) = futures::join!(machine_for(&self.client, self.zone.as_deref(), machine), self.owned(disk, owner));
        let current = current_result?;
        volume_result?;
        let (instance, volume) = (machine.id, disk.id.as_str());
        match current
            .block_device_mappings()
            .iter()
            .find(|mapping| mapping.ebs().and_then(EbsInstanceBlockDevice::volume_id) == Some(volume) && mapping.ebs().and_then(EbsInstanceBlockDevice::status) != Some(&AttachmentStatus::Detached))
        {
            None => Ok(Submitted::unchanged(volume)),
            Some(mapping) => {
                let device = mapping
                    .device_name()
                    .filter(|device| Some(*device) != current.root_device_name())
                    .ok_or_else(|| ProviderError::sdk(Provider::Aws, "detach the EBS data volume")(format!("{volume} is a boot volume or has no device on {instance}")))?;
                interface.is_none_or(|expected| expected == device).ok_or_else(|| ProviderError::sdk(Provider::Aws, "detach the EBS data volume")(format!("{volume} is attached at {device}")))?;
                match mapping.ebs().and_then(EbsInstanceBlockDevice::status) {
                    Some(AttachmentStatus::Detaching) => Ok(Submitted::unchanged(volume)),
                    _ => {
                        self.client.detach_volume().instance_id(instance).volume_id(volume).device(device).send().await.map_err(write_error("detach the EBS data volume"))?;
                        Ok(Submitted::new(volume, Some(Operation::new(volume, Effect::Detach(instance.to_owned())))))
                    }
                }
            }
        }
    }

    pub(crate) async fn delete(&self, disk: &Identity, _owner: Uuid, _request: Uuid) -> Result<Submitted, ProviderError> {
        self.client.delete_volume().volume_id(&disk.id).send().await.map_err(write_error("delete the EBS volume"))?;
        Ok(Submitted::new(&disk.id, Some(Operation::new(&disk.id, Effect::Delete))))
    }

    pub(crate) async fn read_snapshot(&self, disk: Option<&Identity>, lookup: Lookup<'_>) -> Result<Option<Found<()>>, ProviderError> {
        find_snapshot(&self.client, disk.map(|source| source.id.as_str()), lookup).await?.map(|snapshot| describe_snapshot(&snapshot)).transpose()
    }

    pub(crate) async fn create_snapshot(&self, disk: &Identity, disk_owner: Option<Uuid>, owner: Uuid) -> Result<Submitted, ProviderError> {
        self.owned(disk, disk_owner).await?;
        let created = self
            .client
            .create_snapshot()
            .volume_id(&disk.id)
            .tag_specifications(owner_tags(ResourceType::Snapshot, owner))
            .customize()
            .config_override(without_retry())
            .send()
            .await
            .map_err(write_error("start the EBS snapshot"))?;
        created_as(created.snapshot_id(), Effect::CreateSnapshot(owner))
    }

    pub(crate) async fn delete_snapshot(&self, snapshot: &Identity, _owner: Uuid, _request: Uuid) -> Result<Submitted, ProviderError> {
        self.client.delete_snapshot().snapshot_id(&snapshot.id).send().await.map_err(write_error("delete the EBS snapshot"))?;
        Ok(Submitted::new(&snapshot.id, Some(Operation::new(&snapshot.id, Effect::DeleteSnapshot))))
    }

    pub(crate) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.is_finished(operation).await.map(Progress::from) }

    async fn is_finished(&self, operation: &Operation) -> Result<bool, ProviderError> {
        let client = &self.client;
        let id = operation.id.as_str();
        let failed = |detail| ProviderError::sdk(Provider::Aws, "observe the EBS operation")(detail);
        match &operation.effect {
            Effect::CreateSnapshot(owner) => match find_snapshot(client, None, Lookup::Id(id)).await? {
                Some(native) if native.state() == Some(&SnapshotState::Error) => Err(failed(format!("the snapshot {id} failed"))),
                Some(native) => is_ready(id, &describe_snapshot(&native)?, *owner),
                None => Ok(false),
            },
            Effect::Create(owner) => match find(client, Lookup::Id(id)).await? {
                Some(native) => match failed_state(&native) {
                    Some(state) => Err(failed(format!("the EBS volume {id} is in state {}", state.as_str()))),
                    None => is_ready(id, &self.describe(&native)?, *owner),
                },
                None => Ok(false),
            },
            Effect::Adopt(owner) => {
                let volume = self.live(id).await?;
                let expected = owner.to_string();
                match self::owner(&volume) {
                    Some(actual) if actual == expected => Ok(true),
                    Some(_) => Err(failed(format!("{id} does not belong to {owner}"))),
                    None => Ok(false),
                }
            }
            Effect::Grow(size) => {
                let modifications = match client.describe_volumes_modifications().volume_ids(id).send().await {
                    Err(error) if error.as_service_error().and_then(ProvideErrorMetadata::code) == Some("InvalidVolumeModification.NotFound") => None,
                    result => Some(result.map_err(read_error("observe the EBS volume modification"))?),
                };
                let status = modifications
                    .as_ref()
                    .and_then(|output| output.volumes_modifications().iter().find(|modification| modification.volume_id() == Some(id) && modification.target_size() == Some(*size)));
                match status.and_then(|modification| modification.modification_state()) {
                    Some(VolumeModificationState::Failed) => Err(failed(format!("the EBS volume resize {id} failed: {}", status.and_then(|value| value.status_message()).unwrap_or_default()))),
                    Some(VolumeModificationState::Modifying) => Ok(false),
                    _ => Ok(self.live(id).await?.size().is_some_and(|actual| actual >= *size)),
                }
            }
            Effect::Attach { instance, device } => {
                let volume = self.live(id).await?;
                match volume.attachments().iter().find(|attachment| attachment.instance_id() == Some(instance) && attachment.state() != Some(&VolumeAttachmentState::Detached)) {
                    Some(attachment) if attachment.device() != Some(device) =>
                        Err(failed(format!("{id} is attached to {instance} at {}, expected {device}", attachment.device().unwrap_or("unknown")))),
                    Some(attachment) => Ok(attachment.state() == Some(&VolumeAttachmentState::Attached)),
                    None => Ok(false),
                }
            }
            Effect::Detach(instance) =>
                Ok(self.live(id).await?.attachments().iter().all(|attachment| attachment.instance_id() != Some(instance) || attachment.state() == Some(&VolumeAttachmentState::Detached))),
            Effect::DeleteSnapshot => find_snapshot(client, None, Lookup::Id(id)).await.map(|found| found.is_none()),
            Effect::Delete => find(client, Lookup::Id(id)).await.map(|found| found.is_none_or(|volume| volume.state() == Some(&VolumeState::Deleted))),
            _ => Err(operation.foreign()),
        }
    }

    async fn owned(&self, identity: &Identity, owner: Option<Uuid>) -> Result<Volume, ProviderError> {
        let error = ProviderError::sdk(Provider::Aws, "resolve the recorded EBS volume");
        (identity.id == identity.immutable).ok_or_else(|| error(format!("{} differs from its recorded identity", identity.id)))?;
        let found = find(&self.client, Lookup::Id(&identity.id)).await?.ok_or_else(|| error(format!("{} is absent", identity.id)))?;
        let expected = owner.map(|owner| owner.to_string());
        (expected.as_deref() == self::owner(&found)).then_some(found).ok_or_else(|| error(format!("{} has different ownership", identity.id)))
    }

    async fn live(&self, id: &str) -> Result<Volume, ProviderError> {
        let failed = |detail| ProviderError::sdk(Provider::Aws, "observe the EBS operation")(detail);
        let volume = find(&self.client, Lookup::Id(id)).await?.ok_or_else(|| failed(format!("{id} is absent")))?;
        match failed_state(&volume).cloned() {
            Some(state) => Err(failed(format!("the EBS volume {id} is in state {}", state.as_str()))),
            None => Ok(volume),
        }
    }

    fn describe(&self, volume: &Volume) -> Result<Found<Disk>, ProviderError> {
        self.zone
            .as_deref()
            .is_none_or(|zone| volume.availability_zone() == Some(zone) || volume.availability_zone_id() == Some(zone))
            .ok_or_else(|| ProviderError::sdk(Provider::Aws, "locate the EBS volume")("the observed volume is in another Availability Zone"))?;
        let missing = ProviderError::sdk(Provider::Aws, "observe EBS disk identity and size");
        let id = volume.volume_id().ok_or_else(|| missing("the provider omitted the volume ID"))?;
        let gib = volume.size().and_then(|gib| u64::try_from(gib).ok()).ok_or_else(|| missing("the provider omitted the disk size"))?;
        let attached = volume
            .attachments()
            .iter()
            .filter(|attachment| attachment.state() != Some(&VolumeAttachmentState::Detached))
            .map(|attached| {
                let machine = attached.instance_id().or_else(|| attached.associated_resource()).map(str::to_owned).ok_or_else(|| missing("the provider omitted the attached instance"))?;
                Ok::<_, ProviderError>(Attachment { machine, interface: attached.device().map(str::to_owned) })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let ready = matches!(volume.state(), Some(VolumeState::Available | VolumeState::InUse))
            && volume.attachments().iter().all(|attachment| matches!(attachment.state(), Some(VolumeAttachmentState::Attached | VolumeAttachmentState::Detached)));
        Ok(Found::new(id, id, tagged_owner(volume.tags()), ready, Disk { bytes: Some(ByteSize::gib(gib).as_u64()), attached }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [VOLUMES]

pub(crate) async fn find(client: &Client, lookup: Lookup<'_>) -> Result<Option<Volume>, ProviderError> {
    let operation = "observe the EBS volume";
    let found = client.describe_volumes().filters(selection("volume-id", lookup)).into_paginator().items().send().try_collect().await.map_err(read_error(operation))?;
    unique(found, lookup, operation)
}

pub(crate) fn owner(volume: &Volume) -> Option<&str> { volume.tags().iter().find(|tag| tag.key() == Some(OWNER_TAG)).and_then(|tag| tag.value()) }

pub(crate) fn active_attachments(volume: &Volume) -> impl Iterator<Item = &VolumeAttachment> {
    volume.attachments().iter().filter(|attachment| attachment.state() != Some(&VolumeAttachmentState::Detached))
}

fn failed_state(volume: &Volume) -> Option<&VolumeState> {
    match volume.state() {
        Some(state @ (VolumeState::Error | VolumeState::Deleting | VolumeState::Deleted)) => Some(state),
        _ => None,
    }
}

fn free_device(instance: &str, current: &Instance, volume: &Volume) -> Result<String, ProviderError> {
    let present = volume
        .attachments()
        .iter()
        .find(|attached| attached.instance_id() == Some(instance) && matches!(attached.state(), Some(VolumeAttachmentState::Attached | VolumeAttachmentState::Attaching)))
        .and_then(|attached| attached.device());
    match present {
        Some(device) => Ok(device.to_owned()),
        None => {
            let used = current.block_device_mappings().iter().filter_map(|mapping| mapping.device_name());
            let reserved = used.filter_map(|device| device.strip_prefix("/dev/sd").or_else(|| device.strip_prefix("/dev/xvd"))).collect::<BTreeSet<_>>();
            ('f'..='p')
                .map(|letter| letter.to_string())
                .find(|name| !reserved.contains(name.as_str()))
                .map(|name| format!("/dev/sd{name}"))
                .ok_or_else(|| ProviderError::sdk(Provider::Aws, "choose an EBS attachment device")(format!("{instance} has no free EBS data device")))
        }
    }
}

fn size(bytes: NonZero<u64>) -> Result<i32, ProviderError> { i32::try_from(gibibytes(Provider::Aws, bytes)?.get()).map_err(ProviderError::sdk(Provider::Aws, "represent the EBS volume size in GiB")) }

fn created_as(id: Option<&str>, effect: Effect) -> Result<Submitted, ProviderError> {
    id.map(|id| Submitted::new(id, Some(Operation::new(id, effect)))).ok_or_else(|| ProviderError::sdk(Provider::Aws, "read the EBS creation")("the provider omitted the resource ID").unconfirmed())
}

// --- [SNAPSHOTS]

async fn find_snapshot(client: &Client, volume: Option<&str>, lookup: Lookup<'_>) -> Result<Option<Snapshot>, ProviderError> {
    let operation = "observe the EBS snapshot";
    let filters = core::iter::once(selection("snapshot-id", lookup)).chain(volume.map(|volume| attribute("volume-id", volume))).collect();
    let found = client.describe_snapshots().set_owner_ids(own_account(lookup)).set_filters(Some(filters)).into_paginator().items().send().try_collect().await.map_err(read_error(operation))?;
    unique(found, lookup, operation)
}

fn describe_snapshot(native: &Snapshot) -> Result<Found<()>, ProviderError> {
    let id = native.snapshot_id().ok_or_else(|| ProviderError::sdk(Provider::Aws, "observe EBS snapshot identity")("the provider omitted the snapshot ID"))?;
    Ok(Found::new(id, id, tagged_owner(native.tags()), native.state() == Some(&SnapshotState::Completed), ()))
}
