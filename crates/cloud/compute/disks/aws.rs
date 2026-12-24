use core::future::ready;
use core::num::NonZero;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{Filter, ResourceType, SnapshotState, Volume, VolumeAttachmentState, VolumeState};
use futures::{StreamExt, TryStreamExt};
use jiff::Timestamp;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, items, write_error};
use zirbana_accounts::ec2::{Kind, observation, once, owner_tags};
use zirbana_accounts::{Discovery, Location, Observation, ProviderError, Refusal, Replay};

use super::{Attachment, Change, Disk, DiskKind, Request, Snapshot, bytes, gibibytes};
use crate::machines::aws::{PROVIDER, TOKEN, performance, zone};

// --- [DISKS] ---------------------------------------------------------------------------

#[async_trait]
impl Kind for Disk {
    const FILTER: &'static str = "volume-id";
    const REPLAY: Replay = TOKEN;

    fn list(account: &Account, client: Client, filters: Option<Vec<Filter>>) -> Discovery<'_, Self> {
        let rows = items(client.describe_volumes().set_filters(filters).into_paginator().items().send(), "list the EBS volumes");
        rows.try_filter(|volume| ready(volume.state() != Some(&VolumeState::Deleted))).map(|volume| describe(account, &volume?)).boxed()
    }

    async fn create(account: &Account, request: Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> {
        let ((kind, iops, throughput), (zone, zone_id)) = (performance(request.kind), zone(account));
        let call = Client::new(account.config())
            .create_volume()
            .set_availability_zone(zone)
            .set_availability_zone_id(zone_id)
            .size(gibibytes(PROVIDER, request.bytes)?)
            .volume_type(kind)
            .set_iops(iops)
            .set_throughput(throughput)
            .set_snapshot_id(request.snapshot.map(|source| source.id.clone()))
            .encrypted(true)
            .client_token(owner)
            .tag_specifications(owner_tags(ResourceType::Volume, owner));
        call.send().await.map(|created| created.volume_id).map_err(write_error("create the EBS volume"))
    }

    async fn apply(_: &Account, client: &Client, found: &Observation<Self>, change: &Change<'_>) -> Result<(), ProviderError> {
        let id = &found.identity.id;
        match change {
            Change::Grow(bytes) => client.modify_volume().volume_id(id).size(gibibytes(PROVIDER, *bytes)?).send().await.map(drop).map_err(write_error("grow the EBS volume")),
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
    }

    async fn delete(_: &Account, client: &Client, found: &Observation<Self>) -> Result<(), ProviderError> {
        client.delete_volume().volume_id(&found.identity.id).send().await.map(drop).map_err(write_error("delete the EBS volume"))
    }
}

fn describe(account: &Account, native: &Volume) -> Result<Observation<Disk>, ProviderError> {
    let held = native.attachments().iter().filter(|held| held.state() != Some(&VolumeAttachmentState::Detached));
    let is_settled = held.clone().all(|held| held.state() == Some(&VolumeAttachmentState::Attached));
    let attached = held
        .filter(|held| held.state() != Some(&VolumeAttachmentState::Detaching))
        .filter_map(|held| Some(Attachment { machine: held.instance_id().or_else(|| held.associated_resource())?.to_owned(), interface: held.device().map(str::to_owned) }))
        .collect();
    let count = |value: Option<i32>| value?.try_into().ok().and_then(NonZero::new);
    let kind = native.volume_type().map(|kind| DiskKind { name: kind.as_str().to_owned(), iops: count(native.iops()), throughput: count(native.throughput()) });
    let ready = is_settled && matches!(native.state(), Some(VolumeState::Available | VolumeState::InUse));
    Ok(Observation {
        location: Location { region: None, zone: account.zone([native.availability_zone_id(), native.availability_zone()]) },
        failure: (native.state() == Some(&VolumeState::Error)).then(|| "the EBS volume failed".to_owned()),
        ..observation(native.volume_id(), native.tags(), ready, Disk { bytes: bytes(native.size()), kind, attached })?
    })
}

// --- [SNAPSHOTS] -----------------------------------------------------------------------

#[async_trait]
impl Kind for Snapshot {
    const FILTER: &'static str = "snapshot-id";

    fn list(_: &Account, client: Client, filters: Option<Vec<Filter>>) -> Discovery<'_, Self> {
        let owners = filters.is_none().then(|| vec!["self".to_owned()]);
        let rows = items(client.describe_snapshots().set_owner_ids(owners).set_filters(filters).into_paginator().items().send(), "list the EBS snapshots");
        let described = rows.map(|native| {
            let native = native?;
            let created_at = native.start_time().and_then(|at| Timestamp::new(at.secs(), at.subsec_nanos().try_into().ok()?).ok());
            let observed = Self { bytes: bytes(native.volume_size()), source: native.volume_id().map(str::to_owned), created_at };
            Ok(Observation {
                failure: (native.state() == Some(&SnapshotState::Error)).then(|| native.state_message().unwrap_or("the EBS snapshot failed").to_owned()),
                ..observation(native.snapshot_id(), native.tags(), native.state() == Some(&SnapshotState::Completed), observed)?
            })
        });
        described.boxed()
    }

    async fn create(account: &Account, disk: &Observation<Disk>, owner: Uuid) -> Result<Option<String>, ProviderError> {
        let call = account.client(&disk.location).create_snapshot().volume_id(&disk.identity.id).tag_specifications(owner_tags(ResourceType::Snapshot, owner));
        call.customize().config_override(once()).send().await.map(|created| created.snapshot_id).map_err(write_error("start the EBS snapshot"))
    }

    async fn delete(_: &Account, client: &Client, found: &Observation<Self>) -> Result<(), ProviderError> {
        client.delete_snapshot().snapshot_id(&found.identity.id).send().await.map(drop).map_err(write_error("delete the EBS snapshot"))
    }
}
