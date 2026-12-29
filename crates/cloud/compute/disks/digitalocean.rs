use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, TryStreamExt, future::OptionFuture};
use jiff::Timestamp;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Answer, Endpoint, Team, marks, owner_tag};
use zirbana_accounts::{Kind, Location, Lookup, MutationBatch, Observation, Operation, Owner, ProviderError, Refusal, Replay, Scope, Submission, http::omit_nulls};

use super::{Attachment, Change, Disk, DiskKind, GuestDevice, Image, Request, Snapshot, bytes, require_stopped_machine};
use crate::machines::Machine;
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
struct Taken {
    id: String,
    name: String,
    resource_id: Option<String>,
    resource_type: String,
    created_at: Option<Timestamp>,
    regions: Option<Vec<String>>,
    min_disk_size: Option<u64>,
    tags: Option<Vec<String>>,
}

impl Taken {
    fn observe(team: &Team, native: Value, (source, kind): (&str, &str)) -> Result<Observation<Self>, ProviderError> {
        let taken = PROVIDER.decode::<Self>(native)?;
        (taken.resource_type == source).ok_or_else(|| PROVIDER.refuse(&taken.id, Refusal::Unsupported("it is of another kind")))?;
        let owner = Owner::among_or(marks(taken.tags.iter().flatten()), || Owner::named(kind, &taken.name));
        let regions = || taken.regions.iter().flatten();
        let region = regions().find(|region| team.location.region.as_ref() == Some(*region)).or_else(|| regions().next()).cloned();
        Ok(Observation { name: Some(taken.name.clone()), location: Location { region, zone: None }, ..Observation::new(taken.id.clone(), taken.id.clone(), owner, true, taken) })
    }
}

// --- [DISKS]

#[async_trait]
impl Kind<Team> for Disk {
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "volumes", listings: &[("volumes", &[])], tagged_as: Some("volume") };

    async fn observe(_: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let volume = PROVIDER.decode::<Volume>(native)?;
        let device = GuestDevice { links: vec![format!("/dev/disk/by-id/scsi-0DO_Volume_{}", volume.name).into()], .. };
        let attached = volume.droplet_ids.into_iter().flatten().map(|droplet| Attachment { machine: droplet.to_string(), device: Some(device.clone()), .. }).collect();
        let kind = volume.performance_class.map(|name| DiskKind { name, .. });
        let owner = Owner::among_or(marks(volume.tags.iter().flatten()), || Owner::named("volume", &volume.name));
        let observed = Self { bytes: bytes(Some(volume.size_gigabytes)), kind, attached, .. };
        let location = Location { region: Some(volume.region.slug), zone: None };
        Ok(Observation { name: Some(volume.name), location, ..Observation::new(volume.id.clone(), volume.id, owner, true, observed) })
    }

    async fn find_order(team: &Team, request: &Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        Ok(ordered(team, owner).await?.filter(|disk| !is_smaller(disk.observed.bytes, request)))
    }

    async fn create(team: &Team, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        (!request.kind.is_some_and(DiskKind::has_rates)).ok_or_else(|| PROVIDER.refuse("the volume", Refusal::Unsupported("its performance class fixes its IOPS and throughput")))?;
        let size = PROVIDER.gibibytes::<u64>(request.bytes)?;
        let snapshot = request.source(team).await?;
        let copy = OptionFuture::from(snapshot.as_ref().map(|_| ordered(team, owner))).await.transpose()?.flatten();
        let (id, current) = match copy {
            Some(copy) => (copy.identity.id, copy.observed.bytes),
            None => {
                let body = json!({
                    "name": Owner::name("volume", owner),
                    "region": team.region()?,
                    "tags": [owner_tag(owner)],
                    "size_gigabytes": size,
                    "performance_class": request.kind.map(|kind| &kind.name),
                    "snapshot_id": snapshot.map(|snapshot| snapshot.id),
                });
                let Volume { id, size_gigabytes, .. } = team.client.write::<Answer<Volume>>(Method::POST, ["volumes"], &omit_nulls(body)).await?.item;
                (id, bytes(Some(size_gigabytes)))
            }
        };
        let created = MutationBatch { is_begun: true, operation: None };
        let growth = is_smaller(current, &request).then(|| team.act::<Self>(&id, json!({ "type": "resize", "size_gigabytes": size })).map_ok(Some));
        let operation = created.then(growth).await?.operation;
        Ok(Submission::new(id, operation))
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

async fn ordered(team: &Team, owner: Uuid) -> Result<Option<Observation<Disk>>, ProviderError> {
    let named = team.client.rows(["volumes"], [("name", Owner::name("volume", owner).as_str()), ("region", team.region()?)]).and_then(|native| Disk::observe(team, native));
    Lookup::Owner(owner).select(PROVIDER, named.boxed()).await
}

fn is_smaller(current: Option<u64>, request: &Request<'_>) -> bool { current.is_some_and(|current| current < request.bytes.get()) }

// --- [SNAPSHOTS]

#[async_trait]
impl Kind<Team> for Snapshot {
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "snapshots", listings: &[("snapshots", &[("resource_type", "volume")])], tagged_as: Some("volume_snapshot") };
    const REPLAY: Replay = Replay::Mark;

    async fn observe(team: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        Ok(Taken::observe(team, native, ("volume", "volume"))?.map(|taken| Self { bytes: bytes(taken.min_disk_size), source: taken.resource_id, created_at: taken.created_at }))
    }

    async fn create(team: &Team, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        team.post(&["volumes", &disk.identity.id, "snapshots"], json!({ "name": Owner::name("volume", owner), "tags": [owner_tag(owner)] })).await
    }
}

// --- [IMAGES]

#[async_trait]
impl Kind<Team> for Image {
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "snapshots", listings: &[("snapshots", &[("resource_type", "droplet")])], tagged_as: Some("image") };
    const REPLAY: Replay = Replay::Mark;

    async fn observe(team: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        Ok(Taken::observe(team, native, ("droplet", "image"))?.map(|taken| Self { architecture: None, minimum_disk_bytes: bytes(taken.min_disk_size), created_at: taken.created_at }))
    }

    async fn create(team: &Team, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        require_stopped_machine(machine, PROVIDER)?;
        let started = team.act::<Machine>(&machine.identity.id, json!({ "type": "snapshot", "name": Owner::name("image", owner) })).await?;
        Ok(Submission { id: None, operation: Some(started) })
    }
}
