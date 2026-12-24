use async_trait::async_trait;
use bytesize::ByteSize;
use futures::{StreamExt, TryStreamExt};
use jiff::Timestamp;
use reqwest::Method;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::Deserialize;
use serde_json::json;
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, ProviderError, Refusal, Replay, Scope, Submission, Supplier};

use super::{Attachment, Change, Disk, Request, Snapshot, gibibytes};
use crate::machines::digitalocean::{PROVIDER, RegionSlug, mark, marked, numeric, owner_tag};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Deserialize)]
struct Volume {
    id: String,
    name: String,
    size_gigabytes: u64,
    region: RegionSlug,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    droplet_ids: Vec<u64>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    tags: Vec<String>,
}

impl From<Volume> for Observation<Disk> {
    fn from(volume: Volume) -> Self {
        let attached = volume.droplet_ids.iter().map(|droplet| Attachment { machine: droplet.to_string(), interface: None }).collect();
        let observed = Disk { bytes: Some(ByteSize::gib(volume.size_gigabytes).as_u64()), kind: None, attached };
        let location = Location { region: Some(volume.region.slug), zone: None };
        Self { name: Some(volume.name), location, ..Self::new(volume.id.clone(), volume.id, marked(&volume.tags), true, observed) }
    }
}

#[serde_as]
#[derive(Deserialize)]
pub(crate) struct Taken {
    pub id: String,
    name: String,
    resource_id: Option<String>,
    pub resource_type: String,
    created_at: Option<Timestamp>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    regions: Vec<String>,
    pub min_disk_size: Option<u64>,
    size_gigabytes: Option<Decimal>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    tags: Vec<String>,
}

impl Taken {
    pub(crate) fn observe<T>(self, team: &Team, describe: impl FnOnce(&Self) -> T) -> Observation<T> {
        let observed = describe(&self);
        let selected = team.location().region.as_ref().filter(|region| self.regions.contains(region));
        let owner = marked(&self.tags).or_else(|| self.name.split_once('-')?.1.parse().ok().map(Owner::Request));
        let location = Location { region: selected.or(self.regions.first()).cloned(), zone: None };
        Observation { name: Some(self.name), location, ..Observation::new(self.id.clone(), self.id, owner, true, observed) }
    }

    pub(crate) const fn created_at(&self) -> Option<Timestamp> { self.created_at }

    fn snapshot(&self) -> Snapshot {
        Snapshot { bytes: self.size_gigabytes.and_then(|size| (size * Decimal::from(bytesize::GIB)).to_u64()), source: self.resource_id.clone(), created_at: self.created_at }
    }
}

#[derive(Deserialize)]
pub(crate) struct SnapshotAnswer {
    pub snapshot: Taken,
}

#[derive(Deserialize)]
struct VolumeAnswer {
    volume: Volume,
}

// --- [DISKS] ---------------------------------------------------------------------------

#[async_trait]
impl Supplier<Disk> for Team {
    fn list(&self) -> Discovery<'_, Disk> { self.client.rows::<Volume>(["volumes"], []).map_ok(Observation::from).boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => Ok(self.client.find::<VolumeAnswer>(["volumes", id]).await?.map(|answer| answer.volume.into())),
            Lookup::Owner(_) => lookup.select(PROVIDER, Supplier::<Disk>::list(self)).await,
        }
    }

    fn replay(&self) -> Replay { Replay::Mark }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let name = Lookup::Owner(owner).name("volume");
        request.kind.is_none().ok_or_else(|| PROVIDER.refuse(&name, Refusal::Unsupported("DigitalOcean sells one kind of volume")))?;
        let mut body = json!({ "name": name, "region": self.region()?, "tags": [owner_tag(owner)], "size_gigabytes": gibibytes::<u64>(PROVIDER, request.bytes)? });
        if let (Some(snapshot), Some(fields)) = (request.snapshot, body.as_object_mut()) {
            fields.insert("snapshot_id".to_owned(), json!(snapshot.id));
        }
        self.client.write::<VolumeAnswer>(Method::POST, ["volumes"], &body).await.map(|answer| Submission::new(answer.volume.id, None))
    }

    async fn mark(&self, found: &Observation<Disk>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { mark(self, "volume", &found.identity.id, owner).await }

    async fn apply(&self, found: &Observation<Disk>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let body = match change {
            Change::Grow(bytes) => json!({ "type": "resize", "size_gigabytes": gibibytes::<u64>(PROVIDER, *bytes)? }),
            Change::Attach(place) if place.interface.is_some() => return Err(PROVIDER.refuse(id, Refusal::Unsupported("DigitalOcean names the volume's device"))),
            Change::Attach(place) => json!({ "type": "attach", "droplet_id": numeric(&place.machine.identity.id)? }),
            Change::Detach(place) => json!({ "type": "detach", "droplet_id": numeric(&place.machine.identity.id)? }),
        };
        self.client.act(["volumes", id, "actions"], &body).await.map(Some)
    }

    async fn delete(&self, found: &Observation<Disk>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(["volumes", &found.identity.id]).await.map(|()| None) }
}

// --- [SNAPSHOTS] -----------------------------------------------------------------------

#[async_trait]
impl Supplier<Snapshot> for Team {
    fn list(&self) -> Discovery<'_, Snapshot> { self.client.rows::<Taken>(["snapshots"], [("resource_type", "volume")]).map_ok(|taken| taken.observe(self, Taken::snapshot)).boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Snapshot>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => Ok(taken(self, id, "volume").await?.map(|taken| taken.observe(self, Taken::snapshot))),
            Lookup::Owner(_) => lookup.select(PROVIDER, Supplier::<Snapshot>::list(self)).await,
        }
    }

    fn replay(&self) -> Replay { Replay::Mark }

    async fn create(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({ "name": Lookup::Owner(owner).name("volume"), "tags": [owner_tag(owner)] });
        self.client.write::<SnapshotAnswer>(Method::POST, ["volumes", &disk.identity.id, "snapshots"], &body).await.map(|answer| Submission::new(answer.snapshot.id, None))
    }

    async fn mark(&self, found: &Observation<Snapshot>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { mark(self, "volume_snapshot", &found.identity.id, owner).await }

    async fn delete(&self, found: &Observation<Snapshot>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(["snapshots", &found.identity.id]).await.map(|()| None) }
}

pub(crate) async fn taken(team: &Team, id: &str, kind: &str) -> Result<Option<Taken>, ProviderError> {
    let found = team.client.find::<SnapshotAnswer>(["snapshots", id]).await?.map(|answer| answer.snapshot);
    found.as_ref().is_none_or(|snapshot| snapshot.resource_type == kind).then_some(found).ok_or_else(|| PROVIDER.refuse(id, "it is a snapshot of another kind"))
}
