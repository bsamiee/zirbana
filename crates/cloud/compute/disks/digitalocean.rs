use core::num::NonZero;

use bytesize::ByteSize;
use futures::future::OptionFuture;
use itertools::Itertools;
use reqwest::Method;
use serde::Deserialize;
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Client, omitted};
use zirbana_accounts::{Provider, ProviderError};

use super::{Attachment, Disk, Slot, gibibytes};
use crate::machines::MachineIdentity;
use crate::machines::digitalocean::{OWNER_TAG, Region, RegionSlug, assign_tag, droplet_id, is_tagged, owner_tag, start_action, tagged_owner};
use crate::resource::{Found, Identity, Lookup, Submitted};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SnapshotKind {
    Droplet,
    Volume,
}

#[serde_as]
#[derive(Deserialize)]
struct Volume {
    id: Uuid,
    size_gigabytes: Option<NonZero<u64>>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    droplet_ids: Vec<NonZero<u64>>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    tags: Vec<String>,
    region: RegionSlug,
}

#[serde_as]
#[derive(Deserialize)]
pub(crate) struct Snapshot {
    pub id: String,
    pub name: String,
    resource_type: SnapshotKind,
    min_disk_size: Option<NonZero<u32>>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    tags: Vec<String>,
}

impl Snapshot {
    pub(crate) fn owner(&self) -> Option<Uuid> { tagged_owner(&self.tags, OWNER_TAG) }
}

#[derive(Deserialize)]
struct VolumeAnswer {
    volume: Volume,
}

#[derive(Deserialize)]
struct Volumes {
    volumes: Vec<Volume>,
}

#[derive(Deserialize)]
struct SnapshotAnswer {
    snapshot: Snapshot,
}

#[derive(Deserialize)]
pub(crate) struct Snapshots {
    pub snapshots: Vec<Snapshot>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Region {
    pub(crate) async fn read_disk(&self, lookup: Lookup<'_>) -> Result<Option<Found<Disk>>, ProviderError> {
        let found = match lookup {
            Lookup::Id(id) => self.volume(id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the block volume ID"))?).await?,
            Lookup::Owner(owner) => {
                let (name, slug) = (volume_name(owner), self.slug("a block volume")?);
                let named = self.client.list(["volumes"], [("name", name.as_str()), ("region", slug)], |page: Volumes| page.volumes).await?;
                let found = named.into_iter().at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, &name))?;
                found.map(|volume| require_owner(&volume.tags, Some(owner), &name).map(|()| volume)).transpose()?
            }
        };
        found
            .map(|volume| {
                let size = volume.size_gigabytes.ok_or_else(|| omitted("observe the block volume", "its capacity"))?;
                let attached = volume.droplet_ids.iter().map(|machine| Attachment { machine: machine.to_string(), interface: None }).collect();
                let id = volume.id.to_string();
                Ok(Found::new(&id, &id, tagged_owner(&volume.tags, OWNER_TAG), true, Disk { bytes: Some(ByteSize::gib(size.get()).as_u64()), attached }))
            })
            .transpose()
    }

    pub(crate) async fn create_disk(&self, bytes: NonZero<u64>, snapshot: Option<&Identity>, owner: Uuid) -> Result<Submitted, ProviderError> {
        let size = gibibytes(PROVIDER, bytes)?;
        let (name, region, tag) = (volume_name(owner), self.slug("a block volume")?, owner_tag(owner));
        let body = match snapshot {
            None => serde_json::json!({ "name": name, "region": region, "tags": [tag], "size_gigabytes": size }),
            Some(Identity { id, .. }) => {
                let held = find_snapshot(&self.client, id, SnapshotKind::Volume).await?.ok_or_else(|| ProviderError::configuration(PROVIDER, id, "the snapshot does not exist"))?;
                held.min_disk_size.is_none_or(|minimum| size >= minimum).ok_or_else(|| ProviderError::configuration(PROVIDER, id, "the disk is smaller than its snapshot"))?;
                serde_json::json!({ "name": name, "region": region, "tags": [tag], "size_gigabytes": size, "snapshot_id": id })
            }
        };
        self.client.write::<VolumeAnswer>(Method::POST, ["volumes"], &body).await.map(|answer| Submitted::unchanged(answer.volume.id.to_string()))
    }

    pub(crate) async fn adopt_disk(&self, disk: &Identity, owner: Uuid) -> Result<Submitted, ProviderError> {
        let (held, tag) = (self.recorded_volume(disk).await?, owner_tag(owner));
        if !is_tagged(&held.tags, &tag, format_args!("volume {}", held.id))? {
            assign_tag(&self.client, &tag, "volume", held.id).await?;
        }
        Ok(Submitted::unchanged(&disk.id))
    }

    pub(crate) async fn grow_disk(&self, disk: &Identity, bytes: NonZero<u64>, owner: Option<Uuid>, _request: Uuid) -> Result<Submitted, ProviderError> {
        let held = self.owned_volume(disk, owner).await?;
        let (size, current) = (NonZero::<u64>::from(gibibytes(PROVIDER, bytes)?), held.size_gigabytes.ok_or_else(|| omitted("grow a block volume", "its capacity"))?);
        (size >= current).ok_or_else(|| ProviderError::configuration(PROVIDER, &disk.id, "a block volume cannot shrink"))?;
        self.change_volume(&held, (size != current).then(|| serde_json::json!({ "type": "resize", "region": held.region.slug, "size_gigabytes": size }))).await
    }

    pub(crate) async fn attach_disk(&self, disk: &Identity, machine: MachineIdentity<'_>, slot: Option<&Slot>, owner: Option<Uuid>, _request: Uuid) -> Result<Submitted, ProviderError> {
        slot.is_none().ok_or_else(|| ProviderError::configuration(PROVIDER, &disk.id, "DigitalOcean assigns the block volume's device name"))?;
        let (held, droplet) = (self.owned_volume(disk, owner).await?, droplet_id(machine)?);
        self.change_volume(&held, (!held.droplet_ids.contains(&droplet)).then(|| serde_json::json!({ "type": "attach", "region": held.region.slug, "droplet_id": droplet }))).await
    }

    pub(crate) async fn detach_disk(&self, disk: &Identity, machine: MachineIdentity<'_>, _interface: Option<&str>, owner: Option<Uuid>, _request: Uuid) -> Result<Submitted, ProviderError> {
        let (held, droplet) = (self.owned_volume(disk, owner).await?, droplet_id(machine)?);
        self.change_volume(&held, held.droplet_ids.contains(&droplet).then(|| serde_json::json!({ "type": "detach", "region": held.region.slug, "droplet_id": droplet }))).await
    }

    pub(crate) async fn delete_disk(&self, disk: &Identity, _owner: Uuid, _request: Uuid) -> Result<Submitted, ProviderError> {
        self.client.delete(["volumes", &disk.id]).await.map(|()| Submitted::unchanged(&disk.id))
    }

    pub(crate) async fn read_snapshot(&self, disk: Option<&Identity>, lookup: Lookup<'_>) -> Result<Option<Found<()>>, ProviderError> {
        let found = match (lookup, disk) {
            (Lookup::Id(id), _) => find_snapshot(&self.client, id, SnapshotKind::Volume).await?,
            (Lookup::Owner(owner), Some(disk)) => {
                let name = volume_name(owner);
                let taken = self.client.list(["volumes", &disk.id, "snapshots"], [], |page: Snapshots| page.snapshots).await?;
                let found = taken.into_iter().filter(|snapshot| snapshot.name == name).at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, &name))?;
                found.map(|snapshot| require_owner(&snapshot.tags, Some(owner), &name).map(|()| snapshot)).transpose()?
            }
            (Lookup::Owner(_), None) => None,
        };
        Ok(found.map(|snapshot| Found::new(&snapshot.id, &snapshot.id, snapshot.owner(), true, ())))
    }

    pub(crate) async fn create_snapshot(&self, disk: &Identity, disk_owner: Option<Uuid>, owner: Uuid) -> Result<Submitted, ProviderError> {
        self.owned_volume(disk, disk_owner).await?;
        let body = serde_json::json!({ "name": volume_name(owner), "tags": [owner_tag(owner)] });
        self.client.write::<SnapshotAnswer>(Method::POST, ["volumes", &disk.id, "snapshots"], &body).await.map(|answer| Submitted::unchanged(answer.snapshot.id))
    }

    pub(crate) async fn delete_snapshot(&self, snapshot: &Identity, _owner: Uuid, _request: Uuid) -> Result<Submitted, ProviderError> {
        self.client.delete(["snapshots", &snapshot.id]).await.map(|()| Submitted::unchanged(&snapshot.id))
    }

    async fn volume(&self, id: Uuid) -> Result<Option<Volume>, ProviderError> { Ok(self.client.find::<VolumeAnswer>(["volumes", &id.to_string()]).await?.map(|answer| answer.volume)) }

    async fn recorded_volume(&self, disk: &Identity) -> Result<Volume, ProviderError> {
        (disk.id == disk.immutable).ok_or_else(|| ProviderError::configuration(PROVIDER, &disk.id, "the volume differs from its recorded identity"))?;
        let id = disk.id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the block volume ID"))?;
        self.volume(id).await?.ok_or_else(|| ProviderError::configuration(PROVIDER, id, "the volume does not exist"))
    }

    async fn owned_volume(&self, disk: &Identity, owner: Option<Uuid>) -> Result<Volume, ProviderError> {
        let held = self.recorded_volume(disk).await?;
        require_owner(&held.tags, owner, &disk.id).map(|()| held)
    }

    async fn change_volume(&self, held: &Volume, change: Option<serde_json::Value>) -> Result<Submitted, ProviderError> {
        let id = held.id.to_string();
        let action = OptionFuture::from(change.map(async |body| start_action(&self.client, &["volumes", &id, "actions"], &body).await)).await.transpose()?;
        Ok(Submitted::new(id, action))
    }
}

pub(crate) async fn find_snapshot(client: &Client, id: &str, kind: SnapshotKind) -> Result<Option<Snapshot>, ProviderError> {
    let found = client.find::<SnapshotAnswer>(["snapshots", id]).await?;
    found.map(|answer| (answer.snapshot.resource_type == kind).then_some(answer.snapshot).ok_or_else(|| ProviderError::configuration(PROVIDER, id, "it is a snapshot of another kind"))).transpose()
}

fn volume_name(owner: Uuid) -> String { format!("volume-{}", owner.simple()) }

fn require_owner(tags: &[String], owner: Option<Uuid>, resource: &str) -> Result<(), ProviderError> {
    let owner = owner.ok_or_else(|| ProviderError::configuration(PROVIDER, resource, "changing a volume requires its recorded owner"))?;
    is_tagged(tags, &owner_tag(owner), resource)?.ok_or_else(|| ProviderError::configuration(PROVIDER, resource, "it carries no tag of its recorded owner"))
}
