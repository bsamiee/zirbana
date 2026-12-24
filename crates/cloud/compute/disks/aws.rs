use core::future::ready;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{Filter, ResourceType, SnapshotState, Volume, VolumeAttachmentState, VolumeState, VolumeType};
use aws_smithy_types_convert::stream::PaginationStreamExt;
use bytesize::ByteSize;
use futures::{StreamExt, TryStreamExt};
use jiff::Timestamp;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, read_error, write_error};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, ProviderError, Refusal, Replay, Scope, Submission, Supplier};

use super::{Attachment, Change, Disk, DiskKind, Request, Snapshot, gibibytes};
use crate::machines::aws::{PROVIDER, TOKEN, mark, marked, named, once, owner_tags, selection};

// --- [DISKS] ---------------------------------------------------------------------------

#[async_trait]
impl Supplier<Disk> for Account {
    fn list(&self) -> Discovery<'_, Disk> { volumes(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> { lookup.select(PROVIDER, volumes(self, Some(selection("volume-id", lookup)))).await }

    fn replay(&self) -> Replay { TOKEN }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let client = Client::new(self.config());
        let zone = self.location().zone.as_deref().ok_or_else(|| PROVIDER.refuse("an EBS volume", "creating it needs an Availability Zone"))?;
        let zones = client.describe_availability_zones().send().await.map_err(read_error("resolve the EBS volume's Availability Zone"))?;
        let zone = zones.availability_zones().iter().find(|found| [found.zone_name(), found.zone_id()].contains(&Some(zone))).ok_or_else(|| PROVIDER.refuse(zone, "the region has no such zone"))?;
        let created = client
            .create_volume()
            .set_availability_zone(zone.zone_name.clone())
            .size(gibibytes(PROVIDER, request.bytes)?)
            .set_snapshot_id(request.snapshot.map(|source| source.id.clone()))
            .volume_type(request.kind.map_or(VolumeType::Gp3, |kind| kind.name.as_str().into()))
            .set_iops(request.kind.and_then(|kind| kind.iops?.get().try_into().ok()))
            .set_throughput(request.kind.and_then(|kind| kind.throughput?.get().try_into().ok()))
            .encrypted(true)
            .client_token(owner.to_string())
            .tag_specifications(owner_tags(ResourceType::Volume, owner))
            .send()
            .await
            .map_err(write_error("create the EBS volume"))?;
        created_as(created.volume_id())
    }

    async fn mark(&self, found: &Observation<Disk>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { mark(self, found, owner).await }

    async fn apply(&self, found: &Observation<Disk>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (client, id) = (Client::new(&self.at(&found.location)), &found.identity.id);
        match change {
            Change::Grow(bytes) => client.modify_volume().volume_id(id).size(gibibytes(PROVIDER, *bytes)?).send().await.map(drop).map_err(write_error("grow the EBS volume")),
            Change::Attach(place) => {
                let instance = &place.machine.identity.id;
                let letters = place.machine.observed.disks.iter().filter_map(|held| held.interface.as_deref()?.chars().next_back()).collect::<Vec<_>>();
                let free = ('f'..='p').find(|letter| !letters.contains(letter)).map(|letter| format!("/dev/sd{letter}"));
                let device = place.interface.map(str::to_owned).or(free).ok_or_else(|| PROVIDER.refuse(instance, Refusal::State("it has no free device for a data disk")))?;
                client.attach_volume().instance_id(instance).volume_id(id).device(device).send().await.map(drop).map_err(write_error("attach the EBS volume"))
            }
            Change::Detach(place) => client
                .detach_volume()
                .instance_id(&place.machine.identity.id)
                .volume_id(id)
                .set_device(place.interface.map(str::to_owned))
                .send()
                .await
                .map(drop)
                .map_err(write_error("detach the EBS volume")),
        }
        .map(|()| None)
    }

    async fn delete(&self, found: &Observation<Disk>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let request = Client::new(&self.at(&found.location)).delete_volume().volume_id(&found.identity.id);
        request.send().await.map(|_| None).map_err(write_error("delete the EBS volume"))
    }
}

fn volumes(account: &Account, filter: Option<Filter>) -> Discovery<'_, Disk> {
    account.discover(move |config| {
        let rows = Client::new(&config).describe_volumes().set_filters(filter.clone().map(|filter| vec![filter])).into_paginator().items().send().into_stream_03x();
        let live = rows.map_err(read_error("list the EBS volumes")).try_filter(|volume| ready(volume.state() != Some(&VolumeState::Deleted)));
        live.map(|volume| describe(account, &volume?))
    })
}

fn describe(account: &Account, native: &Volume) -> Result<Observation<Disk>, ProviderError> {
    let id = native.volume_id().ok_or_else(|| ProviderError::incomplete(PROVIDER, "an EBS volume"))?;
    let held = native.attachments().iter().filter(|held| held.state() != Some(&VolumeAttachmentState::Detached));
    let is_settled = held.clone().all(|held| held.state() == Some(&VolumeAttachmentState::Attached));
    let attached = held
        .filter(|held| held.state() != Some(&VolumeAttachmentState::Detaching))
        .filter_map(|held| Some(Attachment { machine: held.instance_id().or_else(|| held.associated_resource())?.to_owned(), interface: held.device().map(str::to_owned) }))
        .collect();
    let count = |value: Option<i32>| value?.try_into().ok().and_then(core::num::NonZero::new);
    let kind = native.volume_type().map(|kind| DiskKind { name: kind.as_str().to_owned(), iops: count(native.iops()), throughput: count(native.throughput()) });
    let ready = is_settled && matches!(native.state(), Some(VolumeState::Available | VolumeState::InUse));
    Ok(Observation {
        name: named(native.tags()),
        location: Location { region: None, zone: account.zone([native.availability_zone_id(), native.availability_zone()]) },
        failure: (native.state() == Some(&VolumeState::Error)).then(|| "the EBS volume failed".to_owned()),
        ..Observation::new(id, id, marked(native.tags()), ready, Disk { bytes: gibibytes_of(native.size()), kind, attached })
    })
}

// --- [SNAPSHOTS] -----------------------------------------------------------------------

#[async_trait]
impl Supplier<Snapshot> for Account {
    fn list(&self) -> Discovery<'_, Snapshot> { snapshots(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Snapshot>>, ProviderError> { lookup.select(PROVIDER, snapshots(self, Some(lookup))).await }

    fn replay(&self) -> Replay { Replay::Mark }

    async fn create(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let request = Client::new(&self.at(&disk.location)).create_snapshot().volume_id(&disk.identity.id).tag_specifications(owner_tags(ResourceType::Snapshot, owner));
        let created = request.customize().config_override(once()).send().await.map_err(write_error("start the EBS snapshot"))?;
        created_as(created.snapshot_id())
    }

    async fn mark(&self, found: &Observation<Snapshot>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { mark(self, found, owner).await }

    async fn delete(&self, found: &Observation<Snapshot>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let request = Client::new(&self.at(&found.location)).delete_snapshot().snapshot_id(&found.identity.id);
        request.send().await.map(|_| None).map_err(write_error("delete the EBS snapshot"))
    }
}

fn snapshots<'scope>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> Discovery<'scope, Snapshot> {
    let owners = (!matches!(lookup, Some(Lookup::Id(_)))).then(|| vec!["self".to_owned()]);
    let filter = lookup.map(|lookup| vec![selection("snapshot-id", lookup)]);
    account.discover(move |config| {
        let rows = Client::new(&config).describe_snapshots().set_owner_ids(owners.clone()).set_filters(filter.clone()).into_paginator().items().send().into_stream_03x();
        rows.map_err(read_error("list the EBS snapshots")).map(|native| {
            let native = native?;
            let id = native.snapshot_id().ok_or_else(|| ProviderError::incomplete(PROVIDER, "an EBS snapshot"))?;
            let created_at = native.start_time().and_then(|at| Timestamp::new(at.secs(), at.subsec_nanos().try_into().ok()?).ok());
            let observed = Snapshot { bytes: gibibytes_of(native.volume_size()), source: native.volume_id().map(str::to_owned), created_at };
            Ok(Observation {
                name: named(native.tags()),
                failure: (native.state() == Some(&SnapshotState::Error)).then(|| native.state_message().unwrap_or("the EBS snapshot failed").to_owned()),
                ..Observation::new(id, id, marked(native.tags()), native.state() == Some(&SnapshotState::Completed), observed)
            })
        })
    })
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn gibibytes_of(size: Option<i32>) -> Option<u64> { size?.try_into().ok().map(|size| ByteSize::gib(size).as_u64()) }

fn created_as(id: Option<&str>) -> Result<Submission, ProviderError> {
    id.map(|id| Submission::new(id, None)).ok_or_else(|| ProviderError::incomplete(PROVIDER, "the created EBS resource").unconfirmed())
}
