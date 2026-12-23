use core::num::NonZero;

use async_trait::async_trait;
use aws_sdk_ec2::types::{ResourceType, SnapshotState, Volume, VolumeAttachmentState, VolumeModificationState, VolumeState, VolumeType};
use bytesize::ByteSize;
use uuid::Uuid;
use zirbana_accounts::aws::{read_error, write_error};
use zirbana_accounts::{Operation, ProviderError};

use super::{Attachment, Disk, DiskProvider, gibibytes};
use crate::machines::Instance;
use crate::machines::aws::{Effect, PROVIDER, Region, filter, once, own_account, owner_tags, refused, selection, tagged_owner, unique};
use crate::resource::{Identity, Lookup, Observation, Submission};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl DiskProvider for Region {
    async fn create(&self, bytes: NonZero<u64>, snapshot: Option<&Identity>, owner: Uuid) -> Result<Submission, ProviderError> {
        let zone = self.zone.as_deref().ok_or_else(|| refused("an EBS volume", "creating it needs an Availability Zone"))?;
        let zones = self.client.describe_availability_zones().send().await.map_err(read_error("resolve the EBS volume's Availability Zone"))?;
        let zone = zones.availability_zones().iter().find(|found| [found.zone_name(), found.zone_id()].contains(&Some(zone))).ok_or_else(|| refused(zone, "the region has no such zone"))?;
        let created = self
            .client
            .create_volume()
            .set_availability_zone(zone.zone_name.clone())
            .size(size(bytes)?)
            .set_snapshot_id(snapshot.map(|source| source.id.clone()))
            .volume_type(VolumeType::Gp3)
            .encrypted(true)
            .client_token(owner.to_string())
            .tag_specifications(owner_tags(ResourceType::Volume, owner))
            .send()
            .await
            .map_err(write_error("create the EBS volume"))?;
        created_as(created.volume_id())
    }

    async fn adopt(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { self.mark(&disk.identity.id, owner).await }

    async fn grow(&self, disk: &Observation<Disk>, bytes: NonZero<u64>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, size) = (&disk.identity.id, size(bytes)?);
        self.client.modify_volume().volume_id(id).size(size).send().await.map_err(write_error("grow the EBS volume"))?;
        Ok(Some(Effect::Grow(size).on(id)))
    }

    async fn attach(&self, disk: &Observation<Disk>, machine: &Observation<Instance>, interface: Option<&str>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (volume, instance) = (&disk.identity.id, &machine.identity.id);
        let letters = machine.observed.disks.iter().filter_map(|held| held.interface.as_deref()?.chars().next_back()).collect::<Vec<_>>();
        let free = ('f'..='p').find(|letter| !letters.contains(letter)).map(|letter| format!("/dev/sd{letter}"));
        let device = interface.map(str::to_owned).or(free).ok_or_else(|| refused(instance, "it has no free device for a data disk"))?;
        self.client.attach_volume().instance_id(instance).volume_id(volume).device(device).send().await.map_err(write_error("attach the EBS volume"))?;
        Ok(Some(Effect::Attach(instance.clone()).on(volume)))
    }

    async fn detach(&self, disk: &Observation<Disk>, _: &Observation<Instance>, held: &Attachment, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &disk.identity.id;
        self.client.detach_volume().instance_id(&held.machine).volume_id(id).set_device(held.interface.clone()).send().await.map_err(write_error("detach the EBS volume"))?;
        Ok(Some(Effect::Detach(held.machine.clone()).on(id)))
    }

    async fn delete(&self, disk: &Observation<Disk>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &disk.identity.id;
        self.client.delete_volume().volume_id(id).send().await.map_err(write_error("delete the EBS volume"))?;
        Ok(Some(Effect::Delete.on(id)))
    }

    async fn snapshot(&self, disk: Option<&Identity>, lookup: Lookup<'_>) -> Result<Option<Observation<()>>, ProviderError> { self.read_snapshot(disk, lookup, false).await }

    async fn create_snapshot(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let request = self.client.create_snapshot().volume_id(&disk.identity.id).tag_specifications(owner_tags(ResourceType::Snapshot, owner));
        let created = request.customize().config_override(once()).send().await.map_err(write_error("start the EBS snapshot"))?;
        created_as(created.snapshot_id())
    }

    async fn delete_snapshot(&self, snapshot: &Observation<()>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &snapshot.identity.id;
        self.client.delete_snapshot().snapshot_id(id).send().await.map_err(write_error("delete the EBS snapshot"))?;
        Ok(Some(Effect::Delete.on(id)))
    }
}

impl Region {
    pub(crate) async fn read_disk(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> { self.volume(lookup).await?.as_ref().map(describe).transpose() }

    pub(crate) async fn has_changed_disk(&self, id: &str, effect: &Effect) -> Result<bool, ProviderError> {
        let native = self.volume(Lookup::Id(id)).await?;
        let is_failed = native.as_ref().is_some_and(|volume| volume.state() == Some(&VolumeState::Error));
        let found = native.as_ref().map(describe).transpose()?;
        match (effect, &found) {
            (Effect::Delete, _) => Ok(found.is_none()),
            _ if is_failed => Err(refused(id, "the EBS volume failed")),
            (Effect::Grow(size), Some(found)) => {
                let changes = self.client.describe_volumes_modifications().filters(filter("volume-id", id)).filters(filter("target-size", &size.to_string()));
                let changes = changes.into_paginator().items().send().try_collect().await.map_err(read_error("read the EBS volume's modification"))?;
                match changes.first().and_then(|change| change.modification_state()) {
                    Some(VolumeModificationState::Failed) => Err(refused(id, "growing the EBS volume failed")),
                    Some(VolumeModificationState::Modifying) => Ok(false),
                    _ => Ok(found.observed.bytes >= u64::try_from(*size).ok().map(|size| ByteSize::gib(size).as_u64())),
                }
            }
            (Effect::Attach(machine), Some(found)) => Ok(found.ready && found.observed.attached.iter().any(|held| held.machine == *machine)),
            (Effect::Detach(machine), Some(found)) => Ok(found.ready && found.observed.attached.iter().all(|held| held.machine != *machine)),
            _ => Ok(effect.is_reached(found.as_ref())),
        }
    }

    async fn volume(&self, lookup: Lookup<'_>) -> Result<Option<Volume>, ProviderError> {
        let found = self.client.describe_volumes().filters(selection("volume-id", lookup)).into_paginator().items().send().try_collect().await.map_err(read_error("read the EBS volume"))?;
        let live = found.into_iter().filter(|volume| volume.state() != Some(&VolumeState::Deleted));
        let is_within = |volume: &Volume| self.zone.is_none() || [volume.availability_zone(), volume.availability_zone_id()].contains(&self.zone.as_deref());
        unique(live, lookup)?.map(|volume| is_within(&volume).then_some(volume).ok_or_else(|| refused(lookup, "the volume is in another Availability Zone"))).transpose()
    }

    pub(crate) async fn read_snapshot(&self, disk: Option<&Identity>, lookup: Lookup<'_>, refuses_failure: bool) -> Result<Option<Observation<()>>, ProviderError> {
        let filters = core::iter::once(selection("snapshot-id", lookup)).chain(disk.map(|disk| filter("volume-id", &disk.id))).collect();
        let request = self.client.describe_snapshots().set_owner_ids(own_account(lookup)).set_filters(Some(filters));
        let Some(found) = unique(request.into_paginator().items().send().try_collect().await.map_err(read_error("read the EBS snapshot"))?, lookup)? else { return Ok(None) };
        let id = found.snapshot_id().ok_or_else(|| ProviderError::incomplete(PROVIDER, lookup))?;
        (!refuses_failure || found.state() != Some(&SnapshotState::Error)).ok_or_else(|| refused(id, "the EBS snapshot failed"))?;
        Ok(Some(Observation::new(id, id, tagged_owner(found.tags()), found.state() == Some(&SnapshotState::Completed), ())))
    }
}

fn describe(native: &Volume) -> Result<Observation<Disk>, ProviderError> {
    let id = native.volume_id().ok_or_else(|| ProviderError::incomplete(PROVIDER, "an EBS volume"))?;
    let held = native.attachments().iter().filter(|held| held.state() != Some(&VolumeAttachmentState::Detached));
    let is_settled = held.clone().all(|held| held.state() == Some(&VolumeAttachmentState::Attached));
    let attached = held
        .filter(|held| held.state() != Some(&VolumeAttachmentState::Detaching))
        .filter_map(|held| Some(Attachment { machine: held.instance_id().or_else(|| held.associated_resource())?.to_owned(), interface: held.device().map(str::to_owned) }))
        .collect();
    let bytes = native.size().and_then(|size| u64::try_from(size).ok()).map(|size| ByteSize::gib(size).as_u64());
    let ready = is_settled && matches!(native.state(), Some(VolumeState::Available | VolumeState::InUse));
    Ok(Observation::new(id, id, tagged_owner(native.tags()), ready, Disk { bytes, attached }))
}

fn size(bytes: NonZero<u64>) -> Result<i32, ProviderError> { i32::try_from(gibibytes(PROVIDER, bytes)?.get()).map_err(ProviderError::sdk(PROVIDER, "represent the disk size in GiB")) }

fn created_as(id: Option<&str>) -> Result<Submission, ProviderError> {
    id.map(|id| Submission::new(id, Effect::Create.on(id))).ok_or_else(|| ProviderError::incomplete(PROVIDER, "the created EBS resource").unconfirmed())
}
