use async_trait::async_trait;
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt};
use jiff::Timestamp;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Answer, Endpoint, Team, marked, owner_tag};
use zirbana_accounts::http::stated;
use zirbana_accounts::{Kind, Location, Lookup, Observation, Operation, Owner, ProviderError, Refusal, Replay, Scope, Submission};

use super::{Attachment, Change, Disk, DiskKind, Request, Snapshot, bytes};
use crate::machines::digitalocean::{PROVIDER, RegionSlug, numeric};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Volume {
    id: String,
    name: String,
    size_gigabytes: u64,
    performance_class: Option<String>,
    region: RegionSlug,
    droplet_ids: Option<Vec<u64>>,
    tags: Option<Vec<String>>,
}

#[derive(Deserialize)]
pub(crate) struct Taken {
    id: String,
    name: String,
    resource_id: Option<String>,
    resource_type: String,
    pub(crate) created_at: Option<Timestamp>,
    regions: Option<Vec<String>>,
    pub(crate) min_disk_size: Option<u64>,
    tags: Option<Vec<String>>,
}

impl Taken {
    pub(crate) fn observe<T>(self, team: &Team, (source, kind): (&str, &str), describe: impl FnOnce(&Self) -> T) -> Result<Observation<T>, ProviderError> {
        (self.resource_type == source).ok_or_else(|| PROVIDER.refuse(&self.id, Refusal::Unsupported("it is of another kind")))?;
        let observed = describe(&self);
        let owner = marked(self.tags.iter().flatten()).or_else(|| Owner::named(kind, &self.name));
        let regions = self.regions.unwrap_or_default();
        let selected = team.location.region.as_ref().filter(|region| regions.contains(region)).or(regions.first()).cloned();
        Ok(Observation { name: Some(self.name), location: Location { region: selected, zone: None }, ..Observation::new(self.id.clone(), self.id, owner, true, observed) })
    }
}

// --- [DISKS] ---------------------------------------------------------------------------

#[async_trait]
impl Kind<Team> for Disk {
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "volumes", listings: &[("volumes", &[])], tagged_as: Some("volume") };

    async fn observe(_: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let volume = PROVIDER.decode::<Volume>(native)?;
        let attached = volume.droplet_ids.into_iter().flatten().map(|droplet| Attachment { machine: droplet.to_string(), interface: None }).collect();
        let kind = volume.performance_class.map(|name| DiskKind { name, iops: None, throughput: None });
        let owner = marked(volume.tags.iter().flatten()).or_else(|| Owner::named("volume", &volume.name));
        let observed = Self { bytes: bytes(Some(volume.size_gigabytes)), kind, attached };
        let location = Location { region: Some(volume.region.slug), zone: None };
        Ok(Observation { name: Some(volume.name), location, ..Observation::new(volume.id.clone(), volume.id, owner, true, observed) })
    }

    async fn recover(team: &Team, _: &Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let named = team.client.rows(["volumes"], [("name", Owner::name("volume", owner).as_str())]).and_then(|native| Self::observe(team, native));
        Lookup::Owner(owner).select(PROVIDER, named.boxed()).await
    }

    async fn create(team: &Team, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let is_plain = request.kind.is_none_or(|kind| kind.iops.is_none() && kind.throughput.is_none());
        is_plain.ok_or_else(|| PROVIDER.refuse("the volume", Refusal::Unsupported("its performance class fixes its IOPS and throughput")))?;
        let size = PROVIDER.gibibytes::<u64>(request.bytes)?;
        let body = json!({
            "name": Owner::name("volume", owner),
            "region": team.region()?,
            "tags": [owner_tag(owner)],
            "size_gigabytes": size,
            "performance_class": request.kind.map(|kind| &kind.name),
            "snapshot_id": request.snapshot.map(|snapshot| &snapshot.id),
        });
        let made = team.client.write::<Answer<Volume>>(Method::POST, ["volumes"], &stated(body)).await?.item;
        let grown = OptionFuture::from((made.size_gigabytes < size).then(|| team.act::<Self>(&made.id, json!({ "type": "resize", "size_gigabytes": size }))));
        let operation = grown.await.transpose().map_err(ProviderError::unconfirmed)?;
        Ok(Submission::new(made.id, operation))
    }

    async fn apply(team: &Team, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let body = match change {
            Change::Grow(bytes) => json!({ "type": "resize", "size_gigabytes": PROVIDER.gibibytes::<u64>(*bytes)? }),
            Change::Attach(place) if place.interface.is_some() => return Err(PROVIDER.refuse(id, Refusal::Unsupported("DigitalOcean names the volume's device"))),
            Change::Attach(place) => json!({ "type": "attach", "droplet_id": numeric(&place.machine.identity.id)? }),
            Change::Detach(place) => json!({ "type": "detach", "droplet_id": numeric(&place.machine.identity.id)? }),
        };
        team.act::<Self>(id, body).await.map(Some)
    }
}

// --- [SNAPSHOTS] -----------------------------------------------------------------------

#[async_trait]
impl Kind<Team> for Snapshot {
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "snapshots", listings: &[("snapshots", &[("resource_type", "volume")])], tagged_as: Some("volume_snapshot") };
    const REPLAY: Replay = Replay::Mark;

    async fn observe(team: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let describe = |taken: &Taken| Self { bytes: bytes(taken.min_disk_size), source: taken.resource_id.clone(), created_at: taken.created_at };
        PROVIDER.decode::<Taken>(native)?.observe(team, ("volume", "volume"), describe)
    }

    async fn create(team: &Team, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        team.post::<Self>(&["volumes", &disk.identity.id, "snapshots"], json!({ "name": Owner::name("volume", owner), "tags": [owner_tag(owner)] })).await
    }
}
