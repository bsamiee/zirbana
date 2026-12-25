use core::num::NonZero;

use async_trait::async_trait;
use aws_sdk_ec2::types::{self, ResourceType, SnapshotState, VolumeAttachmentState, VolumeState};
use jiff::Timestamp;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, write_error};
use zirbana_accounts::ec2::{Regional, made, owner_tags};
use zirbana_accounts::{Kind, Location, Observation, Operation, ProviderError, Refusal, Replay, Scope, Submission};

use super::{Attachment, Change, Disk, DiskKind, Request, Snapshot, bytes};
use crate::machines::aws::{PROVIDER, TOKEN, performance, zone};

// --- [DISKS] ---------------------------------------------------------------------------

#[async_trait]
impl Kind<Account> for Disk {
    type Native = Regional<types::Volume>;

    const ENDPOINT: &'static str = "volume-id";
    const REPLAY: Replay = TOKEN;

    async fn observe(account: &Account, native: Regional<types::Volume>) -> Result<Observation<Self>, ProviderError> {
        let held = native.attachments().iter().filter(|held| held.state() != Some(&VolumeAttachmentState::Detached));
        let is_settled = held.clone().all(|held| held.state() == Some(&VolumeAttachmentState::Attached));
        let attached = held
            .filter(|held| held.state() != Some(&VolumeAttachmentState::Detaching))
            .filter_map(|held| Some(Attachment { machine: held.instance_id().or_else(|| held.associated_resource())?.to_owned(), interface: held.device().map(str::to_owned) }))
            .collect();
        let count = |value: Option<i32>| value?.try_into().ok().and_then(NonZero::new);
        let kind = native.volume_type().map(|kind| DiskKind { name: kind.as_str().to_owned(), iops: count(native.iops()), throughput: count(native.throughput()) });
        let ready = is_settled && matches!(native.state(), Some(VolumeState::Available | VolumeState::InUse));
        let observed = native.observation(ready, Self { bytes: bytes(native.size()), kind, attached })?;
        Ok(Observation {
            location: Location { zone: account.zone([native.availability_zone_id(), native.availability_zone()]), ..observed.location },
            failure: (native.state() == Some(&VolumeState::Error)).then(|| "the EBS volume failed".to_owned()),
            ..observed
        })
    }
    async fn create(account: &Account, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let ((kind, iops, throughput), (zone, zone_id)) = (performance(request.kind), zone(account));
        let call = account
            .writer(account.location())
            .create_volume()
            .set_availability_zone(zone)
            .set_availability_zone_id(zone_id)
            .size(PROVIDER.gibibytes(request.bytes)?)
            .volume_type(kind)
            .set_iops(iops)
            .set_throughput(throughput)
            .set_snapshot_id(request.snapshot.map(|source| source.id.clone()))
            .encrypted(true)
            .client_token(owner)
            .tag_specifications(owner_tags(ResourceType::Volume, owner));
        made(call.send().await.map_err(write_error("create the EBS volume"))?.volume_id, owner)
    }

    async fn apply(account: &Account, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, client) = (&found.identity.id, account.writer(&found.location));
        match change {
            Change::Grow(bytes) => client.modify_volume().volume_id(id).size(PROVIDER.gibibytes(*bytes)?).send().await.map(drop).map_err(write_error("grow the EBS volume")),
            Change::Attach(place) => {
                let instance = &place.machine.identity.id;
                let letters = place.machine.observed.disks.iter().filter_map(|held| held.interface.as_deref()?.chars().next_back()).collect::<Vec<_>>();
                let free = ('f'..='p').find(|letter| !letters.contains(letter)).map(|letter| format!("/dev/sd{letter}"));
                let device = place.interface.map(str::to_owned).or(free).ok_or_else(|| PROVIDER.refuse(instance, Refusal::State("it has no free device for a data disk")))?;
                client.attach_volume().instance_id(instance).volume_id(id).device(device).send().await.map(drop).map_err(write_error("attach the EBS volume"))
            }
            Change::Detach(place) => {
                let call = client.detach_volume().instance_id(&place.machine.identity.id).volume_id(id).set_device(place.interface.map(str::to_owned));
                call.send().await.map(drop).map_err(write_error("detach the EBS volume"))
            }
        }
        .map(|()| None)
    }
}

// --- [SNAPSHOTS] -----------------------------------------------------------------------

#[async_trait]
impl Kind<Account> for Snapshot {
    type Native = Regional<types::Snapshot>;

    const ENDPOINT: &'static str = "snapshot-id";
    const REPLAY: Replay = Replay::Mark;

    async fn observe(_: &Account, native: Regional<types::Snapshot>) -> Result<Observation<Self>, ProviderError> {
        let created_at = native.start_time().and_then(|at| Timestamp::new(at.secs(), at.subsec_nanos().try_into().ok()?).ok());
        let observed = Self { bytes: bytes(native.volume_size()), source: native.volume_id().map(str::to_owned), created_at };
        Ok(Observation {
            failure: (native.state() == Some(&SnapshotState::Error)).then(|| native.state_message().unwrap_or("the EBS snapshot failed").to_owned()),
            ..native.observation(native.state() == Some(&SnapshotState::Completed), observed)?
        })
    }

    async fn create(account: &Account, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let call = account.writer(&disk.location).create_snapshot().volume_id(&disk.identity.id).tag_specifications(owner_tags(ResourceType::Snapshot, owner));
        made(call.send().await.map_err(write_error("start the EBS snapshot"))?.snapshot_id, owner)
    }
}
