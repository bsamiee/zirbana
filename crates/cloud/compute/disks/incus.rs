use std::collections::BTreeMap;

use async_trait::async_trait;
use bytesize::ByteSize;
use futures::future::join_all;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::incus::{Project, VersionedResource};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, ProviderError, Refusal, Replay, Submission, Supplier};

use super::{Attachment, Change, Disk, DiskKind, Request, Snapshot};
use crate::machines::Machine;
use crate::machines::incus::{PROVIDER, edit, is_volume, marked, member, native, volume};

// --- [VALUES] --------------------------------------------------------------------------

const BLOCK: &str = "block";
const FILESYSTEM: &str = "filesystem";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct VolumeMount<'mount> {
    pub device: &'mount str,
    pub path: &'mount str,
    pub read_only: bool,
}

#[serde_as]
#[derive(Deserialize)]
struct StorageVolume {
    name: String,
    content_type: String,
    created_at: Timestamp,
    description: String,
    #[serde(default)]
    location: String,
    #[serde_as(as = "DefaultOnNull")]
    config: BTreeMap<String, String>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    used_by: Vec<String>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    snapshots: Vec<VolumeSnapshot>,
}

impl StorageVolume {
    fn immutable(&self, pool: &str) -> String { format!("{pool}/{}@{}", self.name, self.created_at) }

    fn bytes(&self) -> Result<Option<u64>, ProviderError> {
        let size = self.config.get("size").filter(|size| !size.is_empty()).map(|size| size.parse::<ByteSize>());
        size.map(|size| size.map(|size| size.as_u64())).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the Incus volume size"))
    }
}

#[serde_as]
#[derive(Deserialize)]
struct VolumeSnapshot {
    name: String,
    content_type: String,
    created_at: Timestamp,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    config: BTreeMap<String, String>,
}

impl VolumeSnapshot {
    fn observe(self, pool: &str, volume: &str) -> Observation<Snapshot> {
        let name = self.name.rsplit('/').next().unwrap_or_default().to_owned();
        let owner = name.strip_prefix("volume-").and_then(|owner| owner.parse().ok()).map(Owner::Request);
        let (source, bytes) = (format!("{pool}/{volume}"), self.config.get("size").and_then(|size| size.parse::<ByteSize>().ok()).map(|size| size.as_u64()));
        let id = format!("{source}/{name}");
        let immutable = format!("{id}@{}", self.created_at);
        Observation { name: Some(name), ..Observation::new(id, immutable, owner, true, Snapshot { bytes, source: Some(source), created_at: Some(self.created_at) }) }
    }
}

// --- [DISKS] ---------------------------------------------------------------------------

#[async_trait]
impl Supplier<Disk> for Project {
    fn list(&self) -> Discovery<'_, Disk> { volumes(self).and_then(async move |(pool, native)| observe(self, &pool, native).await).boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> {
        let id = match lookup {
            Lookup::Id(id) => id.to_owned(),
            Lookup::Owner(_) => format!("{}/{}", pool(self)?, lookup.name("volume")),
        };
        let (pool, name) = parts(&id)?;
        match volume_in(self, pool, name).await? {
            Some(found) => observe(self, pool, found.value).await.map(Some),
            None => Ok(None),
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (pool, name) = (pool(self)?, Lookup::Owner(owner).name("volume"));
        let content = request.kind.map_or(BLOCK, |kind| kind.name.as_str());
        let source = match request.snapshot {
            None => json!({}),
            Some(source) => {
                let (origin, path) = parts(&source.id)?;
                let (volume, label) = parts(path)?;
                let found = snapshot_in(self, origin, volume, label).await?.filter(|found| found.value.content_type == content).map(|found| found.value.observe(origin, volume));
                (found.map(|found| found.identity).as_ref() == Some(source)).ok_or_else(|| PROVIDER.refuse(&source.id, "the source differs from its recorded volume snapshot or content type"))?;
                json!({ "type": "copy", "pool": origin, "name": path })
            }
        };
        let config = json!({ (format!("user.{}", Owner::KEY)): owner, "size": format!("{}B", request.bytes) });
        let body = json!({ "name": name, "type": "custom", "content_type": content, "source": source, "config": config });
        let operation = self.client.submit(Method::POST, &["storage-pools", pool, "volumes", "custom"], None, Some(&body)).await?;
        Ok(Submission::new(format!("{pool}/{name}"), operation))
    }

    async fn mark(&self, found: &Observation<Disk>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { configure(self, found, format!("user.{}", Owner::KEY), owner.to_string()).await }

    async fn apply(&self, found: &Observation<Disk>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let (pool, name) = parts(id)?;
        match change {
            Change::Grow(bytes) => {
                found.observed.bytes.is_some().ok_or_else(|| PROVIDER.refuse(id, "growing it requires a known smaller size"))?;
                configure(self, found, "size".to_owned(), format!("{bytes}B")).await
            }
            Change::Attach(place) => {
                let is_block = found.observed.kind.as_ref().is_some_and(|kind| kind.name == BLOCK);
                is_block.ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("a filesystem volume needs an explicit mount path")))?;
                attach(self, place.machine, place.interface.unwrap_or(name), volume(pool, name)).await
            }
            Change::Detach(place) => {
                let held = found.observed.attached.iter().find(|held| held.machine == place.machine.identity.id).and_then(|held| held.interface.as_deref());
                let label = place.interface.or(held).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
                edit(self, place.machine, |instance| match instance.expanded_devices.get(label).map(|current| is_volume(current, pool, name)) {
                    None => Ok(false),
                    Some(true) if instance.devices().remove(label).is_some() => Ok(true),
                    Some(_) => Err(PROVIDER.refuse(label, "the device is inherited or no longer refers to this volume")),
                })
                .await
            }
        }
    }

    async fn delete(&self, found: &Observation<Disk>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (pool, name) = parts(&found.identity.id)?;
        let snapshots = self.client.read::<Vec<String>>(&["storage-pools", pool, "volumes", "custom", name, "snapshots"], &[]).await?;
        snapshots.is_empty().ok_or_else(|| PROVIDER.refuse(name, Refusal::State("the volume still has snapshots")))?;
        let VersionedResource { value, etag } = unchanged(self, found).await?;
        value.used_by.is_empty().ok_or_else(|| PROVIDER.refuse(name, Refusal::State("the volume is still in use")))?;
        self.client.submit(Method::DELETE, &["storage-pools", pool, "volumes", "custom", name], etag, None::<&Value>).await
    }
}

pub async fn mount(project: &Project, disk: &Observation<Disk>, machine: &Observation<Machine>, mount: VolumeMount<'_>) -> Result<Submission, ProviderError> {
    let id = &disk.identity.id;
    let (pool, name) = parts(id)?;
    let held = unchanged(project, disk).await?;
    (held.value.content_type == FILESYSTEM && mount.path.starts_with('/') && mount.path != "/")
        .ok_or_else(|| PROVIDER.refuse(id, "mounting requires a filesystem volume and an absolute guest path below the root"))?;
    let mut device = volume(pool, name);
    device.extend([("path".to_owned(), mount.path.to_owned()), ("readonly".to_owned(), mount.read_only.to_string())]);
    attach(project, machine, mount.device, device).await.map(|operation| Submission::new(id, operation))
}

async fn attach(project: &Project, machine: &Observation<Machine>, label: &str, configuration: BTreeMap<String, String>) -> Result<Option<Operation>, ProviderError> {
    edit(project, machine, |instance| match instance.expanded_devices.get(label) {
        Some(held) if *held == configuration => Ok(false),
        Some(_) => Err(PROVIDER.refuse(label, Refusal::State("the instance already has a device with this name"))),
        None => {
            instance.devices().insert(label.to_owned(), configuration);
            Ok(true)
        }
    })
    .await
}

// --- [VOLUMES]

fn volumes(project: &Project) -> BoxStream<'_, Result<(String, StorageVolume), ProviderError>> {
    let listed = async move {
        let pools = match &project.pool {
            Some(pool) => vec![pool.clone()],
            None => {
                let pools = project.client.read::<Vec<String>>(&["storage-pools"], &[]).await?;
                pools.iter().filter_map(|path| path.rsplit('/').next().map(str::to_owned)).collect()
            }
        };
        let rows = pools.into_iter().map(async |pool| {
            let held = project.client.read::<Vec<StorageVolume>>(&["storage-pools", &pool, "volumes", "custom"], &[("recursion", "2")]).await;
            match held {
                Ok(held) => held.into_iter().filter(|volume| !volume.name.contains('/')).map(|volume| Ok((pool.clone(), volume))).collect::<Vec<_>>(),
                Err(error) => vec![Err(ProviderError::unread(format_args!("storage pool {pool}"))(error))],
            }
        });
        Ok::<_, ProviderError>(stream::iter(join_all(rows).await.into_iter().flatten()))
    };
    listed.into_stream().try_flatten().boxed()
}

async fn observe(project: &Project, pool: &str, native: StorageVolume) -> Result<Observation<Disk>, ProviderError> {
    let attached = join_all(native.used_by.iter().map(async |user| attachments(project, user, pool, &native.name).await)).await.into_iter().flatten_ok().collect::<Result<_, _>>()?;
    let kind = DiskKind { name: native.content_type.clone(), iops: None, throughput: None };
    let observed = Disk { bytes: native.bytes()?, kind: Some(kind), attached };
    let found = Observation::new(format!("{pool}/{}", native.name), native.immutable(pool), marked(&native.config), true, observed);
    Ok(Observation { name: Some(native.name), location: member(&native.location), ..found })
}

async fn attachments(project: &Project, user: &str, pool: &str, name: &str) -> Result<Vec<Attachment>, ProviderError> {
    let user = Url::parse("http://localhost").and_then(|root| root.join(user)).map_err(ProviderError::sdk(PROVIDER, "decode the volume's user"))?;
    let owner = user.query_pairs().find(|(key, _)| key == "project").map_or_else(|| "default".to_owned(), |(_, named)| named.into_owned());
    let machine = user.path().strip_prefix("/1.0/instances/").filter(|machine| !machine.contains('/') && owner == project.client.project());
    let Some(machine) = machine else { return Ok(vec![Attachment { machine: user.to_string(), interface: None }]) };
    let devices = native(project, machine).await?.map_or_default(|held| held.value.expanded_devices);
    let labels = devices.into_iter().filter(|(_, device)| is_volume(device, pool, name)).map(|(label, _)| Some(label)).collect::<Vec<_>>();
    let labels = if labels.is_empty() { vec![None] } else { labels };
    Ok(labels.into_iter().map(|interface| Attachment { machine: machine.to_owned(), interface }).collect())
}

async fn unchanged(project: &Project, disk: &Observation<Disk>) -> Result<VersionedResource<StorageVolume>, ProviderError> {
    let id = &disk.identity.id;
    let (pool, name) = parts(id)?;
    let held = volume_in(project, pool, name).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
    (held.value.immutable(pool) == disk.identity.immutable).then_some(held).ok_or_else(|| PROVIDER.refuse(id, Refusal::Replaced))
}

async fn configure(project: &Project, disk: &Observation<Disk>, key: String, value: String) -> Result<Option<Operation>, ProviderError> {
    let (pool, name) = parts(&disk.identity.id)?;
    let VersionedResource { value: mut held, etag } = unchanged(project, disk).await?;
    let etag = etag.ok_or_else(|| ProviderError::incomplete(PROVIDER, name))?;
    held.config.insert(key, value);
    let body = json!({ "description": held.description, "config": held.config });
    project.client.submit(Method::PUT, &["storage-pools", pool, "volumes", "custom", name], Some(etag), Some(&body)).await
}

async fn volume_in(project: &Project, pool: &str, name: &str) -> Result<Option<VersionedResource<StorageVolume>>, ProviderError> {
    project.client.find(&["storage-pools", pool, "volumes", "custom", name], &[]).await
}

// --- [SNAPSHOTS] -----------------------------------------------------------------------

#[async_trait]
impl Supplier<Snapshot> for Project {
    fn list(&self) -> Discovery<'_, Snapshot> {
        let held = volumes(self).map_ok(|(pool, volume)| stream::iter(volume.snapshots.into_iter().map(move |snapshot| Ok(snapshot.observe(&pool, &volume.name)))));
        held.try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Snapshot>>, ProviderError> {
        match lookup {
            Lookup::Owner(_) => lookup.select(PROVIDER, Supplier::<Snapshot>::list(self)).await,
            Lookup::Id(id) => {
                let (pool, path) = parts(id)?;
                let (volume, name) = parts(path)?;
                Ok(snapshot_in(self, pool, volume, name).await?.map(|found| found.value.observe(pool, volume)))
            }
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    fn marks(&self) -> bool { false }

    async fn create(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let ((pool, volume), name) = (parts(&disk.identity.id)?, Lookup::Owner(owner).name("volume"));
        let operation = self.client.submit(Method::POST, &["storage-pools", pool, "volumes", "custom", volume, "snapshots"], None, Some(&json!({ "name": name }))).await?;
        Ok(Submission::new(format!("{pool}/{volume}/{name}"), operation))
    }

    async fn delete(&self, found: &Observation<Snapshot>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (pool, path) = parts(&found.identity.id)?;
        let (volume, name) = parts(path)?;
        let Some(held) = snapshot_in(self, pool, volume, name).await? else { return Ok(None) };
        self.client.submit(Method::DELETE, &["storage-pools", pool, "volumes", "custom", volume, "snapshots", name], held.etag, None::<&Value>).await
    }
}

async fn snapshot_in(project: &Project, pool: &str, volume: &str, name: &str) -> Result<Option<VersionedResource<VolumeSnapshot>>, ProviderError> {
    project.client.find(&["storage-pools", pool, "volumes", "custom", volume, "snapshots", name], &[]).await
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn pool(project: &Project) -> Result<&str, ProviderError> { project.pool.as_deref().ok_or_else(|| PROVIDER.refuse("a storage volume", "select a storage pool")) }

fn parts(id: &str) -> Result<(&str, &str), ProviderError> {
    id.split_once('/').filter(|(pool, name)| !pool.is_empty() && !name.is_empty()).ok_or_else(|| PROVIDER.refuse(id, "a volume is named by its storage pool and its own name"))
}
