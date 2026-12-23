use core::num::NonZero;

use async_trait::async_trait;
use bytesize::ByteSize;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::{Operation, ProviderError};

use super::{Attachment, Disk, DiskProvider, gibibytes};
use crate::machines::Instance;
use crate::machines::digitalocean::{PROVIDER, Region, RegionSlug, owner_tag, refused, tagged_owner, unique};
use crate::resource::{Identity, Lookup, Observation, Submission};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Deserialize)]
struct Volume {
    id: String,
    size_gigabytes: u64,
    region: RegionSlug,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    droplet_ids: Vec<u64>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    tags: Vec<String>,
}

#[serde_as]
#[derive(Deserialize)]
pub(crate) struct Snapshot {
    id: String,
    pub name: String,
    resource_type: String,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    tags: Vec<String>,
}

impl Snapshot {
    pub(crate) fn describe(self) -> Observation<()> {
        let owner = tagged_owner(&self.tags, "owner:").or_else(|| self.name.split_once('-')?.1.parse().ok());
        Observation::new(self.id.clone(), self.id, owner, true, ())
    }
}

#[derive(Deserialize)]
pub(crate) struct Snapshots {
    pub snapshots: Vec<Snapshot>,
}

#[derive(Deserialize)]
struct SnapshotAnswer {
    snapshot: Snapshot,
}

#[derive(Deserialize)]
struct VolumeAnswer {
    volume: Volume,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl DiskProvider for Region {
    async fn create(&self, bytes: NonZero<u64>, snapshot: Option<&Identity>, owner: Uuid) -> Result<Submission, ProviderError> {
        let mut body = json!({ "name": volume_name(owner), "region": self.slug()?, "tags": [owner_tag(owner)], "size_gigabytes": gibibytes(PROVIDER, bytes)? });
        if let (Some(snapshot), Some(fields)) = (snapshot, body.as_object_mut()) {
            fields.insert("snapshot_id".to_owned(), json!(snapshot.id));
        }
        self.client.write::<VolumeAnswer>(Method::POST, ["volumes"], &body).await.map(|answer| Submission::new(answer.volume.id, None))
    }

    async fn adopt(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.tag(&owner_tag(owner), "volume", [disk.identity.id.as_str()]).await.map(|()| None)
    }

    async fn grow(&self, disk: &Observation<Disk>, bytes: NonZero<u64>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.change(disk, &json!({ "type": "resize", "size_gigabytes": gibibytes(PROVIDER, bytes)? })).await
    }

    async fn attach(&self, disk: &Observation<Disk>, machine: &Observation<Instance>, interface: Option<&str>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        interface.is_none().ok_or_else(|| refused(&disk.identity.id, "DigitalOcean names the volume's device"))?;
        self.change(disk, &droplet_action("attach", &machine.identity.id)?).await
    }

    async fn detach(&self, disk: &Observation<Disk>, _: &Observation<Instance>, held: &Attachment, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.change(disk, &droplet_action("detach", &held.machine)?).await
    }

    async fn delete(&self, disk: &Observation<Disk>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(["volumes", &disk.identity.id]).await.map(|()| None) }

    async fn snapshot(&self, disk: Option<&Identity>, lookup: Lookup<'_>) -> Result<Option<Observation<()>>, ProviderError> {
        match (lookup, disk) {
            (Lookup::Id(id), _) => self.find_snapshot(id, "volume").await,
            (Lookup::Owner(owner), Some(disk)) => {
                let taken = self.client.list(["volumes", &disk.id, "snapshots"], [], |page: Snapshots| page.snapshots).await?;
                unique(taken.into_iter().map(Snapshot::describe).filter(|snapshot| snapshot.owner == Some(owner)), lookup)
            }
            (Lookup::Owner(_), None) => Ok(None),
        }
    }

    async fn create_snapshot(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({ "name": volume_name(owner), "tags": [owner_tag(owner)] });
        self.client.write::<SnapshotAnswer>(Method::POST, ["volumes", &disk.identity.id, "snapshots"], &body).await.map(|answer| Submission::new(answer.snapshot.id, None))
    }

    async fn delete_snapshot(&self, snapshot: &Observation<()>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(["snapshots", &snapshot.identity.id]).await.map(|()| None) }
}

impl Region {
    pub(crate) async fn read_disk(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> {
        #[derive(Deserialize)]
        struct Volumes {
            volumes: Vec<Volume>,
        }

        let found = match lookup {
            Lookup::Id(id) => self.client.find::<VolumeAnswer>(["volumes", id]).await?.map(|answer| answer.volume),
            Lookup::Owner(owner) => unique(self.client.list(["volumes"], [("name", volume_name(owner).as_str()), ("region", self.slug()?)], |page: Volumes| page.volumes).await?, lookup)?,
        };
        found
            .map(|volume| {
                let owner = tagged_owner(&volume.tags, "owner:");
                (self.slug.as_deref().is_none_or(|region| volume.region.slug == region)
                    && match lookup {
                        Lookup::Id(expected) => volume.id == expected,
                        Lookup::Owner(expected) => owner == Some(expected),
                    })
                .ok_or_else(|| refused(lookup, "the volume has another identity, owner or region"))?;
                let attached = volume.droplet_ids.iter().map(|droplet| Attachment { machine: droplet.to_string(), interface: None }).collect();
                let disk = Disk { bytes: Some(ByteSize::gib(volume.size_gigabytes).as_u64()), attached };
                Ok(Observation::new(volume.id.clone(), volume.id, owner, true, disk))
            })
            .transpose()
    }

    pub(crate) async fn find_snapshot(&self, id: &str, kind: &str) -> Result<Option<Observation<()>>, ProviderError> {
        let found = self.client.find::<SnapshotAnswer>(["snapshots", id]).await?.map(|answer| answer.snapshot);
        let is_other = found.as_ref().is_some_and(|snapshot| snapshot.resource_type != kind);
        (!is_other).then(|| found.map(Snapshot::describe)).ok_or_else(|| refused(id, "it is a snapshot of another kind"))
    }

    async fn change(&self, disk: &Observation<Disk>, body: &Value) -> Result<Option<Operation>, ProviderError> { self.client.act(["volumes", &disk.identity.id, "actions"], body).await.map(Some) }
}

fn droplet_action(kind: &str, droplet: &str) -> Result<Value, ProviderError> {
    droplet.parse::<u64>().map(|droplet| json!({ "type": kind, "droplet_id": droplet })).map_err(ProviderError::sdk(PROVIDER, "decode the Droplet ID"))
}

fn volume_name(owner: Uuid) -> String { format!("volume-{}", owner.simple()) }
