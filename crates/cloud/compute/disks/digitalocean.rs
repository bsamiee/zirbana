use core::fmt;
use core::num::NonZero;

use bytesize::ByteSize;
use itertools::Itertools;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{ActionId, Client, omitted};
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{Attachment, Disk, Slot, gibibytes};
use crate::machines::MachineIdentity;
use crate::machines::digitalocean::{assign_tag, droplet_id, is_tagged, owner_tag, start_action, tagged_owner};
use crate::resource::{Found, Identity, Lookup, Operation, Submitted};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Disks {
    client: Client,
    region: Option<String>,
}

impl Disks {
    #[must_use]
    pub const fn new(client: Client, region: Option<String>) -> Self { Self { client, region } }

    pub(crate) async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Found<Disk>>, ProviderError> {
        lookup
            .resolve(
                async |id| volume(&self.client, id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the block volume ID"))?).await,
                async |owner| recover_volume(&self.client, &volume_name(owner), self.region()?, &owner_tag(owner)).await,
            )
            .await?
            .map(describe)
            .transpose()
    }

    pub(crate) async fn create(&self, bytes: NonZero<u64>, snapshot: Option<&Identity>, owner: Uuid) -> Result<Submitted, ProviderError> {
        let snapshot = snapshot.map(volume_id).transpose()?;
        let id = create_volume(&self.client, &volume_name(owner), self.region()?, gibibytes(PROVIDER, bytes)?.into(), snapshot, &owner_tag(owner)).await?;
        Ok(Submitted::new(id.to_string(), None))
    }

    pub(crate) async fn adopt(&self, disk: &Identity, owner: Uuid) -> Result<Submitted, ProviderError> {
        let (id, owner) = (volume_id(disk)?, owner_tag(owner));
        let held = existing(&self.client, id, "adopt a block volume").await?;
        if !is_tagged(held.tags.as_deref().unwrap_or_default(), &owner, format_args!("volume {id}"))? {
            assign_tag(&self.client, &owner, "volume", id).await?;
        }
        Ok(Submitted::new(&disk.id, None))
    }

    pub(crate) async fn grow(&self, disk: &Identity, bytes: NonZero<u64>, owner: Option<Uuid>, _request: Uuid) -> Result<Submitted, ProviderError> {
        self.change(disk, VolumeChange::Resize { size_gigabytes: gibibytes(PROVIDER, bytes)?.into() }, owner).await
    }

    pub(crate) async fn attach(&self, disk: &Identity, machine: MachineIdentity<'_>, slot: Option<&Slot>, owner: Option<Uuid>, _request: Uuid) -> Result<Submitted, ProviderError> {
        slot.is_none().ok_or_else(|| ProviderError::configuration(PROVIDER, &disk.id, "DigitalOcean assigns the block volume's device name"))?;
        self.change(disk, VolumeChange::Attach { droplet_id: droplet_id(machine)? }, owner).await
    }

    pub(crate) async fn detach(&self, disk: &Identity, machine: MachineIdentity<'_>, _interface: Option<&str>, owner: Option<Uuid>, _request: Uuid) -> Result<Submitted, ProviderError> {
        self.change(disk, VolumeChange::Detach { droplet_id: droplet_id(machine)? }, owner).await
    }

    pub(crate) async fn delete(&self, disk: &Identity, _owner: Uuid, _request: Uuid) -> Result<Submitted, ProviderError> {
        self.client.delete(["volumes", &volume_id(disk)?.to_string()]).await.map(|()| Submitted::new(&disk.id, None))
    }

    pub(crate) async fn read_snapshot(&self, disk: Option<&Identity>, lookup: Lookup<'_>) -> Result<Option<Found<()>>, ProviderError> {
        match (lookup, disk) {
            (Lookup::Id(id), _) => {
                let id = id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the volume snapshot ID"))?;
                find_snapshot(&self.client, SnapshotId::Volume(id)).await.map(|found| found.map(|snapshot| Found::new(&snapshot.id, &snapshot.id, snapshot.owner(), true, ())))
            }
            (Lookup::Owner(owner), Some(disk)) => recover_snapshot(&self.client, volume_id(disk)?, &volume_name(owner), &owner_tag(owner)).await.map(|found| {
                found.map(|id| {
                    let id = id.to_string();
                    Found::new(&id, &id, Some(owner), true, ())
                })
            }),
            (Lookup::Owner(_), None) => Ok(None),
        }
    }

    pub(crate) async fn create_snapshot(&self, disk: &Identity, disk_owner: Option<Uuid>, owner: Uuid) -> Result<Submitted, ProviderError> {
        let snapshot = create_snapshot(&self.client, volume_id(disk)?, &volume_name(owner), &recorded_tag(disk, disk_owner)?, &owner_tag(owner)).await?;
        Ok(Submitted::new(snapshot.id, None))
    }

    pub(crate) async fn delete_snapshot(&self, snapshot: &Identity, _owner: Uuid, _request: Uuid) -> Result<Submitted, ProviderError> {
        self.client.delete(["snapshots", &volume_id(snapshot)?.to_string()]).await.map(|()| Submitted::new(&snapshot.id, None))
    }

    pub(crate) async fn status(&self, action: &ActionId) -> Result<Progress, ProviderError> { self.client.action(*action).await }

    async fn change(&self, disk: &Identity, change: VolumeChange, owner: Option<Uuid>) -> Result<Submitted, ProviderError> {
        change_volume(&self.client, volume_id(disk)?, change, &recorded_tag(disk, owner)?).await.map(|action| Submitted::new(&disk.id, action.map(Operation::Digitalocean)))
    }

    fn region(&self) -> Result<&str, ProviderError> { self.region.as_deref().ok_or_else(|| ProviderError::configuration(PROVIDER, "a block volume", "the machine has no selected region")) }
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum VolumeChange {
    Attach { droplet_id: NonZero<u64> },
    Detach { droplet_id: NonZero<u64> },
    Resize { size_gigabytes: NonZero<u64> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub(crate) enum SnapshotId {
    #[display("{_0}")]
    Droplet(NonZero<u64>),
    #[display("{_0}")]
    Volume(Uuid),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SnapshotKind {
    Droplet,
    Volume,
}

#[derive(Deserialize)]
struct Volume {
    pub id: Uuid,
    name: Option<String>,
    pub size_gigabytes: Option<NonZero<u64>>,
    pub droplet_ids: Option<Vec<NonZero<u64>>>,
    pub tags: Option<Vec<String>>,
    region: Option<Region>,
}

#[derive(Deserialize)]
pub(crate) struct Region {
    pub(crate) slug: String,
}

#[derive(Deserialize)]
pub(crate) struct Snapshot {
    pub id: String,
    pub(crate) name: String,
    resource_id: String,
    resource_type: SnapshotKind,
    min_disk_size: Option<NonZero<u64>>,
    tags: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct VolumeResponse {
    volume: Volume,
}

#[derive(Deserialize)]
struct Volumes {
    volumes: Vec<Volume>,
}

#[derive(Deserialize)]
struct SnapshotResponse {
    snapshot: Snapshot,
}

#[derive(Deserialize)]
struct Snapshots {
    snapshots: Vec<Snapshot>,
}

impl Snapshot {
    pub(crate) fn owner(&self) -> Option<Uuid> { tagged_owner(self.tags.as_deref().unwrap_or_default()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [VOLUMES]

async fn volume(client: &Client, id: Uuid) -> Result<Option<Volume>, ProviderError> {
    client
        .find::<VolumeResponse>(["volumes", &id.to_string()])
        .await?
        .map(|answer| (answer.volume.id == id).then_some(answer.volume).ok_or_else(|| omitted("observe a block volume", format_args!("volume {id}"))))
        .transpose()
}

async fn recover_volume(client: &Client, name: &str, region: &str, ownership: &str) -> Result<Option<Volume>, ProviderError> {
    let operation = "recover a block volume";
    let volumes = client.list(["volumes"], [("name", name), ("region", region)], |rows: Volumes| rows.volumes).await?;
    let candidate = volumes
        .into_iter()
        .filter(|volume| volume.name.as_deref() == Some(name) && volume.region.as_ref().is_some_and(|found| found.slug == region))
        .at_most_one()
        .map_err(|_| ProviderError::sdk(PROVIDER, operation)(format!("multiple volumes named {name} in {region}")))?;
    candidate
        .map(|found| {
            require_owner(found.tags.as_deref(), ownership, found.id)?;
            Ok(found)
        })
        .transpose()
}

async fn existing(client: &Client, id: Uuid, operation: &'static str) -> Result<Volume, ProviderError> { volume(client, id).await?.ok_or_else(|| omitted(operation, format_args!("volume {id}"))) }

async fn create_volume(client: &Client, name: &str, region: &str, size: NonZero<u64>, source: Option<Uuid>, ownership: &str) -> Result<Uuid, ProviderError> {
    let operation = "create a block volume";
    let body = match source {
        Some(id) => {
            let held = find_snapshot(client, SnapshotId::Volume(id)).await?.ok_or_else(|| omitted(operation, format_args!("snapshot {id}")))?;
            let minimum = held.min_disk_size.ok_or_else(|| omitted(operation, format_args!("minimum size for snapshot {id}")))?;
            (size >= minimum).ok_or_else(|| ProviderError::sdk(PROVIDER, operation)(format!("snapshot {id} requires at least {minimum} GiB")))?;
            serde_json::json!({ "name": name, "region": region, "tags": [ownership], "snapshot_id": id, "size_gigabytes": size })
        }
        None => serde_json::json!({ "name": name, "region": region, "tags": [ownership], "size_gigabytes": size }),
    };
    let found = client.write::<VolumeResponse>(Method::POST, ["volumes"], &body).await?.volume;
    (found.name.as_deref() == Some(name) && found.region.as_ref().is_some_and(|location| location.slug == region))
        .then_some(found.id)
        .ok_or_else(|| omitted(operation, format_args!("new volume {name} in {region}")).unconfirmed())
}

async fn change_volume(client: &Client, id: Uuid, change: VolumeChange, ownership: &str) -> Result<Option<ActionId>, ProviderError> {
    let operation = "change a block volume";
    let held = existing(client, id, operation).await?;
    require_owner(held.tags.as_deref(), ownership, id)?;
    let attached = |droplet| held.droplet_ids.as_deref().map(|ids| ids.contains(&droplet)).ok_or_else(|| omitted(operation, "attached Droplets"));
    let change = match change {
        VolumeChange::Attach { droplet_id } => (!attached(droplet_id)?).then_some(change),
        VolumeChange::Detach { droplet_id } => attached(droplet_id)?.then_some(change),
        VolumeChange::Resize { size_gigabytes } => {
            let size = held.size_gigabytes.ok_or_else(|| omitted(operation, "current volume size"))?;
            (size_gigabytes >= size).ok_or_else(|| ProviderError::sdk(PROVIDER, operation)(format!("volume {id} cannot shrink from {size} to {size_gigabytes} GiB")))?;
            (size_gigabytes != size).then_some(change)
        }
    };
    match change {
        None => Ok(None),
        Some(change) => {
            #[derive(Serialize)]
            struct Request<'attachment> {
                #[serde(flatten)]
                change: VolumeChange,
                region: &'attachment str,
            }
            let region = held.region.as_ref().ok_or_else(|| omitted(operation, "volume region"))?;
            start_action(client, &["volumes", &id.to_string(), "actions"], &Request { change, region: &region.slug }).await.map(Some)
        }
    }
}

fn describe(held: Volume) -> Result<Found<Disk>, ProviderError> {
    let error = ProviderError::sdk(Provider::Digitalocean, "observe the block volume");
    let id = held.id.to_string();
    let size = held.size_gigabytes.map(NonZero::get).ok_or_else(|| error("the provider omitted the volume capacity"))?;
    let attach = held.droplet_ids.ok_or_else(|| error("the provider omitted the Droplet attachments"))?;
    let attached = attach.into_iter().map(|machine| Attachment { machine: machine.to_string(), interface: None }).collect();
    Ok(Found::new(&id, &id, tagged_owner(held.tags.as_deref().unwrap_or_default()), true, Disk { bytes: Some(ByteSize::gib(size).as_u64()), attached }))
}

fn volume_id(identity: &Identity) -> Result<Uuid, ProviderError> {
    let parse = |id: &str| id.parse::<Uuid>().map_err(ProviderError::sdk(PROVIDER, "decode a block storage ID"));
    let id = parse(&identity.id)?;
    (id == parse(&identity.immutable)?).then_some(id).ok_or_else(|| ProviderError::configuration(PROVIDER, id, "the resource differs from its recorded identity"))
}

fn volume_name(owner: Uuid) -> String { format!("volume-{}", owner.simple()) }

fn recorded_tag(disk: &Identity, owner: Option<Uuid>) -> Result<String, ProviderError> {
    owner.map(owner_tag).ok_or_else(|| ProviderError::configuration(PROVIDER, &disk.id, "changing a volume requires its recorded owner"))
}

fn require_owner(tags: Option<&[String]>, ownership: &str, asset: impl fmt::Display) -> Result<(), ProviderError> {
    is_tagged(tags.unwrap_or_default(), ownership, &asset)?.ok_or_else(|| ProviderError::sdk(PROVIDER, "match the volume owner")(format!("{asset} does not carry tag {ownership}")))
}

// --- [SNAPSHOTS]

pub(crate) async fn find_snapshot(client: &Client, id: SnapshotId) -> Result<Option<Snapshot>, ProviderError> {
    let expected = id.to_string();
    let kind = match id {
        SnapshotId::Droplet(_) => SnapshotKind::Droplet,
        SnapshotId::Volume(_) => SnapshotKind::Volume,
    };
    let found = client.find::<SnapshotResponse>(["snapshots", &expected]).await?;
    found
        .map(|found| (found.snapshot.id == expected && found.snapshot.resource_type == kind).then_some(found.snapshot).ok_or_else(|| omitted("observe the snapshot", format_args!("snapshot {id}"))))
        .transpose()
}

async fn create_snapshot(client: &Client, id: Uuid, name: &str, volume_owner: &str, snapshot_owner: &str) -> Result<Snapshot, ProviderError> {
    let operation = "snapshot a block volume";
    let held = existing(client, id, operation).await?;
    require_owner(held.tags.as_deref(), volume_owner, id)?;
    let body = serde_json::json!({ "name": name, "tags": [snapshot_owner] });
    let found = client.write::<SnapshotResponse>(Method::POST, ["volumes", &id.to_string(), "snapshots"], &body).await?.snapshot;
    (found.resource_id.parse::<Uuid>().ok() == Some(id) && found.name == name && found.resource_type == SnapshotKind::Volume)
        .then_some(found)
        .ok_or_else(|| omitted(operation, format_args!("snapshot {name} for volume {id}")).unconfirmed())
}

async fn recover_snapshot(client: &Client, source: Uuid, name: &str, snapshot_owner: &str) -> Result<Option<Uuid>, ProviderError> {
    let operation = "recover a block volume snapshot";
    let snapshots = client.list(["volumes", &source.to_string(), "snapshots"], [], |rows: Snapshots| rows.snapshots).await?;
    snapshots
        .into_iter()
        .filter(|snapshot| snapshot.resource_type == SnapshotKind::Volume && snapshot.resource_id.parse::<Uuid>().ok() == Some(source) && snapshot.name == name)
        .at_most_one()
        .map_err(|_| ProviderError::sdk(PROVIDER, operation)(format!("volume {source} has multiple snapshots named {name}")))?
        .map(|found| {
            require_owner(found.tags.as_deref(), snapshot_owner, &found.id)?;
            found.id.parse().map_err(ProviderError::sdk(PROVIDER, operation))
        })
        .transpose()
}
