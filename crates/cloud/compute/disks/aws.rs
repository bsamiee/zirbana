use core::cmp::Ordering;
use core::num::NonZero;
use std::collections::BTreeSet;

use aws_sdk_ec2::Client;
use aws_sdk_ec2::error::ProvideErrorMetadata;
use aws_sdk_ec2::types::{
    AttachmentStatus, EbsInstanceBlockDevice, Instance, ResourceType, Snapshot, SnapshotState, Tag, Volume, VolumeAttachment, VolumeAttachmentState, VolumeModificationState, VolumeState, VolumeType,
};
use aws_types::SdkConfig;
use aws_types::request_id::RequestId;
use bytesize::ByteSize;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::aws::{read_error, write_error};
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{Attachment, Disk, Slot, gibibytes};
use crate::machines::MachineIdentity;
use crate::machines::aws::{OWNER_TAG, attribute, is_ready, machine_for, owner_filter, owner_tags, tagged_owner, unique, without_retry};
use crate::resource::{self, Found, Identity, Lookup, Submitted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Disks {
    client: Client,
    zone: Option<String>,
}

impl Disks {
    #[must_use]
    pub fn new(config: &SdkConfig, zone: Option<String>) -> Self { Self { client: Client::new(config), zone } }

    pub(crate) async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Found<Disk>>, ProviderError> {
        lookup.resolve(async |id| find(&self.client, id).await, async |owner| recover(&self.client, owner).await).await?.map(|volume| self.describe(&volume)).transpose()
    }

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
        created_as(created.volume_id(), &created, Effect::Create { snapshot: false, owner })
    }

    pub(crate) async fn adopt(&self, disk: &Identity, owner: Uuid) -> Result<Submitted, ProviderError> {
        let id = disk.id.as_str();
        let operation = ProviderError::sdk(Provider::Aws, "adopt the EBS volume");
        let volume = find(&self.client, id).await?.ok_or_else(|| operation(format!("{id} is absent")))?;
        let ownership = owner.to_string();
        match self::owner(&volume) {
            Some(tag) if tag == ownership => Ok(Submitted::new(id, None)),
            Some(tag) => Err(operation(format!("{id} already belongs to {tag}"))),
            None => match failed_state(&volume) {
                Some(state) => Err(operation(format!("{id} is in state {}", state.as_str()))),
                None => {
                    let response = self.client.create_tags().resources(id).tags(Tag::builder().key(OWNER_TAG).value(ownership).build()).send().await.map_err(write_error("adopt the EBS volume"))?;
                    Ok(Operation::submitted(id, &response, Effect::Adopt(owner)))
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
            Ordering::Equal => Ok(Submitted::new(&disk.id, None)),
            Ordering::Greater => {
                let response = self.client.modify_volume().volume_id(&disk.id).size(size).send().await.map_err(write_error("grow the EBS volume"))?;
                Ok(Operation::submitted(&disk.id, &response, Effect::Grow(size)))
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
                _ => Ok(Submitted::new(volume, None)),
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
                        Ok(Submitted::new(volume, None)),
                    Ok(None) if same_zone && found.state() == Some(&VolumeState::Available) => {
                        let response = self.client.attach_volume().instance_id(instance).volume_id(volume).device(device).send().await.map_err(write_error("attach the available EBS volume"))?;
                        Ok(Operation::submitted(volume, &response, Effect::Attach { instance: instance.to_owned(), device: device.to_owned() }))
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
            None => Ok(Submitted::new(volume, None)),
            Some(mapping) => {
                let device = mapping
                    .device_name()
                    .filter(|device| Some(*device) != current.root_device_name())
                    .ok_or_else(|| ProviderError::sdk(Provider::Aws, "detach the EBS data volume")(format!("{volume} is a boot volume or has no device on {instance}")))?;
                interface.is_none_or(|expected| expected == device).ok_or_else(|| ProviderError::sdk(Provider::Aws, "detach the EBS data volume")(format!("{volume} is attached at {device}")))?;
                match mapping.ebs().and_then(EbsInstanceBlockDevice::status) {
                    Some(AttachmentStatus::Detaching) => Ok(Submitted::new(volume, None)),
                    _ => {
                        let response = self.client.detach_volume().instance_id(instance).volume_id(volume).device(device).send().await.map_err(write_error("detach the EBS data volume"))?;
                        Ok(Operation::submitted(volume, &response, Effect::Detach(instance.to_owned())))
                    }
                }
            }
        }
    }

    pub(crate) async fn delete(&self, disk: &Identity, _owner: Uuid, _request: Uuid) -> Result<Submitted, ProviderError> {
        let response = self.client.delete_volume().volume_id(&disk.id).send().await.map_err(write_error("delete the EBS volume"))?;
        Ok(Operation::submitted(&disk.id, &response, Effect::Delete { snapshot: false }))
    }

    pub(crate) async fn read_snapshot(&self, disk: Option<&Identity>, lookup: Lookup<'_>) -> Result<Option<Found<()>>, ProviderError> {
        lookup
            .resolve(async |id| find_snapshot(&self.client, id).await, async |owner| recover_snapshot(&self.client, disk.map(|source| source.id.as_str()), owner).await)
            .await?
            .map(|snapshot| describe_snapshot(&snapshot))
            .transpose()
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
        created_as(created.snapshot_id(), &created, Effect::Create { snapshot: true, owner })
    }

    pub(crate) async fn delete_snapshot(&self, snapshot: &Identity, _owner: Uuid, _request: Uuid) -> Result<Submitted, ProviderError> {
        let response = self.client.delete_snapshot().snapshot_id(&snapshot.id).send().await.map_err(write_error("delete the EBS snapshot"))?;
        Ok(Operation::submitted(&snapshot.id, &response, Effect::Delete { snapshot: true }))
    }

    pub(crate) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.is_finished(operation).await.map(Progress::from) }

    async fn is_finished(&self, operation: &Operation) -> Result<bool, ProviderError> {
        let client = &self.client;
        let id = operation.id.as_str();
        let failed = |detail| ProviderError::sdk(Provider::Aws, "observe the EBS operation")(detail);
        match &operation.effect {
            Effect::Create { snapshot: true, owner } => match find_snapshot(client, id).await? {
                Some(native) if native.state() == Some(&SnapshotState::Error) => Err(failed(format!("the snapshot {id} failed"))),
                Some(native) => is_ready(id, &describe_snapshot(&native)?, *owner),
                None => Ok(false),
            },
            Effect::Create { snapshot: false, owner } => match find(client, id).await? {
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
            Effect::Delete { snapshot: true } => find_snapshot(client, id).await.map(|found| found.is_none()),
            Effect::Delete { snapshot: false } => find(client, id).await.map(|found| found.is_none_or(|volume| volume.state() == Some(&VolumeState::Deleted))),
        }
    }

    async fn owned(&self, identity: &Identity, owner: Option<Uuid>) -> Result<Volume, ProviderError> {
        let error = ProviderError::sdk(Provider::Aws, "resolve the recorded EBS volume");
        (identity.id == identity.immutable).ok_or_else(|| error(format!("{} differs from its recorded identity", identity.id)))?;
        let found = find(&self.client, &identity.id).await?.ok_or_else(|| error(format!("{} is absent", identity.id)))?;
        let expected = owner.map(|owner| owner.to_string());
        (expected.as_deref() == self::owner(&found)).then_some(found).ok_or_else(|| error(format!("{} has different ownership", identity.id)))
    }

    async fn live(&self, id: &str) -> Result<Volume, ProviderError> {
        let failed = |detail| ProviderError::sdk(Provider::Aws, "observe the EBS operation")(detail);
        let volume = find(&self.client, id).await?.ok_or_else(|| failed(format!("{id} is absent")))?;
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
    id: String,
    request: Option<String>,
    effect: Effect,
}

impl Operation {
    fn submitted(id: &str, response: &impl RequestId, effect: Effect) -> Submitted {
        Submitted::new(id, Some(resource::Operation::EbsVolume(Self { id: id.to_owned(), request: response.request_id().map(str::to_owned), effect })))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Effect {
    Create { snapshot: bool, owner: Uuid },
    Adopt(Uuid),
    Grow(i32),
    Attach { instance: String, device: String },
    Detach(String),
    Delete { snapshot: bool },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [VOLUMES]

pub(crate) async fn find(client: &Client, id: &str) -> Result<Option<Volume>, ProviderError> {
    let lookup = "observe the EBS volume";
    let found = client.describe_volumes().filters(attribute("volume-id", id)).into_paginator().items().send().try_collect().await.map_err(read_error(lookup))?;
    unique(found.into_iter().filter(|item: &Volume| item.volume_id() == Some(id)), id, lookup)
}

async fn recover(client: &Client, identity: Uuid) -> Result<Option<Volume>, ProviderError> {
    let found = client.describe_volumes().filters(owner_filter(identity)).into_paginator().items().send().try_collect().await.map_err(read_error("recover the EBS volume"))?;
    unique(found, &identity.to_string(), "recover the EBS volume")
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

fn created_as(id: Option<&str>, response: &impl RequestId, effect: Effect) -> Result<Submitted, ProviderError> {
    id.map(|id| Operation::submitted(id, response, effect)).ok_or_else(|| ProviderError::sdk(Provider::Aws, "read the EBS creation")("the provider omitted the resource ID").unconfirmed())
}

// --- [SNAPSHOTS]

async fn find_snapshot(client: &Client, id: &str) -> Result<Option<Snapshot>, ProviderError> {
    let lookup = "observe the EBS snapshot";
    let found = client.describe_snapshots().filters(attribute("snapshot-id", id)).into_paginator().items().send().try_collect().await.map_err(read_error(lookup))?;
    unique(found.into_iter().filter(|item: &Snapshot| item.snapshot_id() == Some(id)), id, lookup)
}

async fn recover_snapshot(client: &Client, volume: Option<&str>, identity: Uuid) -> Result<Option<Snapshot>, ProviderError> {
    let owned = client
        .describe_snapshots()
        .owner_ids("self")
        .set_filters(Some(core::iter::once(owner_filter(identity)).chain(volume.map(|volume| attribute("volume-id", volume))).collect()))
        .into_paginator()
        .items()
        .send()
        .try_collect()
        .await
        .map_err(read_error("recover the EBS snapshot"))?;
    unique(owned, &identity.to_string(), "recover the EBS snapshot")
}

fn describe_snapshot(native: &Snapshot) -> Result<Found<()>, ProviderError> {
    let id = native.snapshot_id().ok_or_else(|| ProviderError::sdk(Provider::Aws, "observe EBS snapshot identity")("the provider omitted the snapshot ID"))?;
    Ok(Found::new(id, id, tagged_owner(native.tags()), native.state() == Some(&SnapshotState::Completed), ()))
}
