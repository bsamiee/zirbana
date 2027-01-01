use futures::{StreamExt, TryStreamExt};
use jiff::Timestamp;
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, PROVIDER, Team, marks, owner_tag};
use zirbana_accounts::{Condition, Guarantees, Idempotency, Kind, Location, Lookup, Mutations, Observation, Operation, Owner, ProviderError, Refusal, Scope, Submission};

use super::{Capabilities, Change, Disk, Image, ImageRequest, Snapshot, bytes};
use crate::attachments::Change::{Attach, Detach};
use crate::attachments::{Attachment, GuestDevice};
use crate::hardware::DiskKind;
use crate::machines::Machine;
use crate::machines::digitalocean::{RegionSlug, droplet_id};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct Volume {
    id: String,
    name: String,
    size_gigabytes: u64,
    performance_class: Option<String>,
    region: RegionSlug,
    droplet_ids: Option<Vec<u64>>,
    tags: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SnapshotResource {
    id: String,
    name: String,
    resource_id: Option<String>,
    resource_type: ResourceType,
    created_at: Option<Timestamp>,
    regions: Option<Vec<String>>,
    min_disk_size: Option<u64>,
    tags: Option<Vec<String>>,
}

impl SnapshotResource {
    fn observation<T>(&self, team: &Team, source: ResourceType, observed: T) -> Result<Observation<T>, ProviderError> {
        (self.resource_type == source).ok_or_else(|| PROVIDER.refuse(&self.id, Refusal::Unsupported("it is of another kind")))?;
        let kind = match source {
            ResourceType::Droplet => "image",
            ResourceType::Volume => "volume",
        };
        let owner = Owner::among_or(marks(self.tags.iter().flatten()), || Owner::named(kind, &self.name));
        let regions = || self.regions.iter().flatten();
        let region = regions().find(|region| team.location.region.as_ref() == Some(*region)).or_else(|| regions().next()).cloned();
        Ok(Observation { name: Some(self.name.clone()), location: Location { region, zone: None }, ..Observation::new(&self.id, &self.id, owner, Condition::Ready, observed) })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ResourceType {
    Droplet,
    Volume,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DISKS]

impl Kind<Team> for Disk {
    type Native = Volume;

    const ENDPOINT: Endpoint = Endpoint { collections: &["volumes"], tagged_as: Some("volume"), .. };

    fn guarantees() -> Guarantees { Guarantees { idempotency: Idempotency::Name, .. } }
    fn capabilities() -> Capabilities { Capabilities { sells_rates: false, .. } }

    fn observe(_: &Team, volume: Volume, (): &()) -> Result<Observation<Self>, ProviderError> {
        let device = GuestDevice { links: vec![format!("/dev/disk/by-id/scsi-0DO_Volume_{}", volume.name).into()], .. };
        let attached = volume.droplet_ids.into_iter().flatten().map(|droplet| Attachment { machine: droplet.to_string(), device: Some(device.clone()), .. }).collect();
        let kind = volume.performance_class.map(|name| DiskKind { name, .. });
        let owner = Owner::among_or(marks(volume.tags.iter().flatten()), || Owner::named("volume", &volume.name));
        let observed = Self { bytes: bytes(Some(volume.size_gigabytes)), kind, attached, .. };
        let location = Location { region: Some(volume.region.slug), zone: None };
        Ok(Observation { name: Some(volume.name), location, ..Observation::new(volume.id.clone(), volume.id, owner, Condition::Ready, observed) })
    }

    async fn find_order(team: &Team, request: &Self::Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        Ok(ordered(team, owner).await?.filter(|disk| disk.observed.bytes >= Some(request.bytes.get())))
    }

    async fn create(team: &Team, request: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let disk = match ordered(team, owner).await? {
            Some(copy) => copy,
            None => {
                let body = json!({
                    "name": Owner::name("volume", owner),
                    "region": team.region()?,
                    "tags": [owner_tag(owner)],
                    "size_gigabytes": PROVIDER.gibibytes::<u64>(request.bytes)?,
                    "performance_class": request.kind.map(|kind| &kind.name),
                    "snapshot_id": request.snapshot.map(|snapshot| &snapshot.identity.id),
                });
                Self::observe(team, team.client.write(Method::POST, ["volumes"], &body).await?, &()).map_err(ProviderError::unconfirmed)?
            }
        };
        let change = Change::Grow(request.bytes);
        let growth = (disk.observed.bytes < Some(request.bytes.get())).then(|| Self::apply(team, &disk, &change, owner));
        let operation = Mutations::new().then(growth).await.map_err(ProviderError::unconfirmed)?;
        Ok(Submission::new(&disk.identity.id, operation))
    }

    async fn apply(team: &Team, disk: &Observation<Self>, change: &Self::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let id = &disk.identity.id;
        let body = match change {
            Change::Grow(bytes) => json!({ "type": "resize", "size_gigabytes": PROVIDER.gibibytes::<u64>(*bytes)? }),
            Change::Attachment(Attach { to, .. }) if to.interface.is_some() => return Err(PROVIDER.refuse(id, Refusal::Unsupported("DigitalOcean names the volume's device"))),
            Change::Attachment(Attach { to, .. }) => json!({ "type": "attach", "droplet_id": droplet_id(&to.machine.identity.id)? }),
            Change::Attachment(Detach { from, .. }) => json!({ "type": "detach", "droplet_id": droplet_id(&from.machine)? }),
        };
        team.act::<Self>(id, body).await
    }
}

async fn ordered(team: &Team, owner: Uuid) -> Result<Option<Observation<Disk>>, ProviderError> {
    let named = team.client.rows::<Volume>(["volumes"], [("name", Owner::name("volume", owner).as_str()), ("region", team.region()?)]);
    Lookup::Owner(owner).select(PROVIDER, named.and_then(async |native| Disk::observe(team, native, &())).boxed()).await
}

// --- [SNAPSHOTS]

impl Kind<Team> for Snapshot {
    type Native = SnapshotResource;

    const ENDPOINT: Endpoint = Endpoint { collections: &["snapshots"], queries: &[&[("resource_type", "volume")]], tagged_as: Some("volume_snapshot"), .. };

    fn observe(team: &Team, native: SnapshotResource, (): &()) -> Result<Observation<Self>, ProviderError> {
        let observed = Self { bytes: bytes(native.min_disk_size), source: native.resource_id.clone(), created_at: native.created_at, .. };
        native.observation(team, ResourceType::Volume, observed)
    }

    async fn create(team: &Team, disk: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        team.post(&["volumes", &disk.identity.id, "snapshots"], json!({ "name": Owner::name("volume", owner), "tags": [owner_tag(owner)] })).await
    }
}

// --- [IMAGES]

impl Kind<Team> for Image {
    type Native = SnapshotResource;

    const ENDPOINT: Endpoint = Endpoint { collections: &["snapshots"], queries: &[&[("resource_type", "droplet")]], tagged_as: Some("image"), .. };

    fn observe(team: &Team, native: SnapshotResource, (): &()) -> Result<Observation<Self>, ProviderError> {
        native.observation(team, ResourceType::Droplet, Self { architecture: None, minimum_disk_bytes: bytes(native.min_disk_size), created_at: native.created_at })
    }

    async fn create(team: &Team, ImageRequest { machine, .. }: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let operation = team.act::<Machine>(&machine.identity.id, json!({ "type": "snapshot", "name": Owner::name("image", owner) })).await?;
        Ok(Submission { id: None, operation })
    }
}
