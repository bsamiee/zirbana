use core::future::ready;

use async_trait::async_trait;
use bytesize::ByteSize;
use futures::future::join_all;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::incus::{Endpoint, Project, Row, snapshots};
use zirbana_accounts::{Kind, Lookup, Observation, Operation, Owner, ProviderError, Refusal, Submission};

use super::{Attachment, Change, Disk, DiskKind, Request, Snapshot};
use crate::machines::Machine;
use crate::machines::incus::{Instance, PROVIDER, Properties, edit, is_volume, mark_key, marked, member, volume};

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

#[derive(Deserialize)]
struct Volume {
    content_type: String,
    created_at: Timestamp,
    #[serde(default)]
    description: String,
    #[serde(default)]
    location: String,
    config: Option<Properties>,
    used_by: Option<Vec<String>>,
}

impl Volume {
    fn immutable(&self, id: &str) -> String { format!("{id}@{}", self.created_at) }

    fn bytes(&self) -> Result<Option<u64>, ProviderError> {
        let size = self.config.as_ref().and_then(|config| config.get("size")).filter(|size| !size.is_empty()).map(|size| size.parse::<ByteSize>());
        size.map(|size| size.map(|size| size.as_u64())).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the Incus volume size"))
    }
}

// --- [DISKS] ---------------------------------------------------------------------------

#[async_trait]
impl Kind<Project> for Disk {
    type Native = Row;

    const ENDPOINT: Endpoint = Endpoint { names: &["storage-pools", "volumes/custom"], query: &[] };

    fn id(project: &Project, _: &Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { volume_id(project, owner).map(Some) }

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Row, ProviderError>> { volumes(project) }

    async fn observe(project: &Project, Row { id, native }: Row) -> Result<Observation<Self>, ProviderError> {
        let native = PROVIDER.decode::<Volume>(native)?;
        let attached = join_all(native.used_by.iter().flatten().map(async |user| attachments(project, user, &id).await)).await.into_iter().flatten_ok().collect::<Result<_, _>>()?;
        let (bytes, immutable) = (native.bytes()?, native.immutable(&id));
        let observed = Self { bytes, kind: Some(DiskKind { name: native.content_type, iops: None, throughput: None }), attached };
        let name = id.split_once('/').map(|(_, name)| name.to_owned());
        Ok(Observation { name, location: member(&native.location), ..Observation::new(id, immutable, marked(native.config.as_ref()), true, observed) })
    }

    async fn create(project: &Project, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = volume_id(project, owner)?;
        let content = request.kind.map_or(BLOCK, |kind| kind.name.as_str());
        let source = match request.snapshot {
            None => json!({}),
            Some(source) => {
                let held = project.client.find::<Volume>(&<Snapshot as Kind<Project>>::ENDPOINT.at(&source.id)?, &[]).await?;
                let is_same = held.is_some_and(|held| held.content_type == content && held.immutable(&source.id) == source.immutable);
                is_same.ok_or_else(|| PROVIDER.refuse(&source.id, "the source differs from its recorded volume snapshot or content type"))?;
                let (pool, name) = source.id.split_once('/').unwrap_or_default();
                json!({ "type": "copy", "pool": pool, "name": name })
            }
        };
        let config = json!({ (mark_key()): owner, "size": format!("{}B", request.bytes) });
        let body = json!({ "name": Owner::name("volume", owner), "type": "custom", "content_type": content, "source": source, "config": config });
        project.post::<Self>(id, body).await
    }

    async fn mark(project: &Project, found: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { configure(project, found, mark_key(), owner.to_string()).await }

    async fn apply(project: &Project, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        match change {
            Change::Grow(bytes) => {
                found.observed.bytes.is_some().ok_or_else(|| PROVIDER.refuse(id, "growing it requires a known smaller size"))?;
                configure(project, found, "size".to_owned(), format!("{bytes}B")).await
            }
            Change::Attach(place) => {
                let is_block = found.observed.kind.as_ref().is_some_and(|kind| kind.name == BLOCK);
                is_block.ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("a filesystem volume needs an explicit mount path")))?;
                let label = place.interface.or(found.name.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
                attach(project, place.machine, label, volume(id)).await
            }
            Change::Detach(place) => {
                let held = found.observed.attached.iter().find(|held| held.machine == place.machine.identity.id).and_then(|held| held.interface.as_deref());
                let label = place.interface.or(held).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
                edit(project, place.machine, |instance| match instance.device(label).map(|device| is_volume(device, id)) {
                    None => Ok(()),
                    Some(true) if instance.devices().remove(label).is_some() => Ok(()),
                    Some(_) => Err(PROVIDER.refuse(label, "the device is inherited or no longer refers to this volume")),
                })
                .await
            }
        }
    }

    async fn check_removal(project: &Project, found: &Observation<Self>) -> Result<(), ProviderError> {
        let path = <Self as Kind<Project>>::ENDPOINT.at(&found.identity.id)?.into_iter().chain(["snapshots"]).collect::<Vec<_>>();
        let snapshots = project.client.read::<Vec<String>>(&path, &[]).await?;
        snapshots.is_empty().ok_or_else(|| PROVIDER.refuse(&found.identity.id, Refusal::State("the volume still has snapshots")))
    }
}

fn volume_id(project: &Project, owner: Uuid) -> Result<String, ProviderError> {
    let pool = project.pool.as_ref().ok_or_else(|| PROVIDER.refuse("a storage volume", "select a storage pool"))?;
    Ok(format!("{pool}/{}", Owner::name("volume", owner)))
}

fn volumes(project: &Project) -> BoxStream<'_, Result<Row, ProviderError>> {
    let pools = async move {
        match &project.pool {
            Some(pool) => Ok(vec![pool.clone()]),
            None => project.client.read::<Vec<String>>(&["storage-pools"], &[]).await,
        }
    };
    let volumes = async move |pool: String| {
        let pool = pool.rsplit('/').next().unwrap_or_default();
        let rows = project.client.rows(vec!["storage-pools", pool, "volumes", "custom"]).map_err(ProviderError::unread(format!("storage pool {pool}")));
        let volumes = rows.try_filter(|row| ready(!row.id.contains('/'))).map_ok(|row| Row { id: format!("{pool}/{}", row.id), ..row });
        Ok(stream::iter(volumes.collect::<Vec<_>>().await))
    };
    pools.into_stream().map_ok(|pools| stream::iter(pools.into_iter().map(Ok))).try_flatten().and_then(volumes).try_flatten().boxed()
}

pub async fn mount(project: &Project, disk: &Observation<Disk>, machine: &Observation<Machine>, mount: VolumeMount<'_>) -> Result<Submission, ProviderError> {
    let id = &disk.identity.id;
    let (held, _) = project.unchanged(disk, |held: &Volume| Some(held.immutable(id))).await?;
    (held.content_type == FILESYSTEM && mount.path.starts_with('/') && mount.path != "/")
        .ok_or_else(|| PROVIDER.refuse(id, "mounting requires a filesystem volume and an absolute guest path below the root"))?;
    let placed = [("path".to_owned(), mount.path.to_owned()), ("readonly".to_owned(), mount.read_only.to_string())];
    attach(project, machine, mount.device, volume(id).into_iter().chain(placed).collect()).await.map(|operation| Submission::new(id, operation))
}

async fn attach(project: &Project, machine: &Observation<Machine>, label: &str, device: Properties) -> Result<Option<Operation>, ProviderError> {
    edit(project, machine, |instance| match instance.device(label) {
        Some(held) if *held == device => Ok(()),
        Some(_) => Err(PROVIDER.refuse(label, Refusal::State("the instance already has a device with this name"))),
        None => {
            instance.devices().insert(label.to_owned(), device);
            Ok(())
        }
    })
    .await
}

async fn configure(project: &Project, disk: &Observation<Disk>, key: String, value: String) -> Result<Option<Operation>, ProviderError> {
    let id = &disk.identity.id;
    let (held, etag) = project.unchanged(disk, |held: &Volume| Some(held.immutable(id))).await?;
    let config = held.config.into_iter().flatten().chain([(key, value)]).collect::<Properties>();
    project.client.submit(Method::PUT, &<Disk as Kind<Project>>::ENDPOINT.at(id)?, Some(etag), Some(json!({ "description": held.description, "config": config }))).await
}

async fn attachments(project: &Project, user: &str, volume: &str) -> Result<Vec<Attachment>, ProviderError> {
    let user = Url::parse("http://localhost").and_then(|root| root.join(user)).map_err(ProviderError::sdk(PROVIDER, "decode the volume's user"))?;
    let holder = user.query_pairs().find(|(key, _)| key == "project").map_or_else(|| "default".into(), |(_, named)| named);
    let machine = user.path().strip_prefix("/1.0/instances/").filter(|machine| !machine.contains('/') && holder == project.client.project());
    let Some(machine) = machine else { return Ok(vec![Attachment { machine: user.to_string(), interface: None }]) };
    let devices = project.client.find::<Instance>(&["instances", machine], &[]).await?.and_then(|held| held.expanded_devices).unwrap_or_default();
    let labels = devices.into_iter().filter(|(_, device)| is_volume(device, volume)).map(|(label, _)| Some(label)).collect::<Vec<_>>();
    let labels = if labels.is_empty() { vec![None] } else { labels };
    Ok(labels.into_iter().map(|interface| Attachment { machine: machine.to_owned(), interface }).collect())
}

// --- [SNAPSHOTS] -----------------------------------------------------------------------

#[async_trait]
impl Kind<Project> for Snapshot {
    type Native = Row;

    const ENDPOINT: Endpoint = Endpoint { names: &["storage-pools", "volumes/custom", "snapshots"], query: &[] };
    const MARKS: bool = false;

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Row, ProviderError>> { snapshots(volumes(project)) }

    fn id(_: &Project, disk: &&Observation<Disk>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(format!("{}/{}", disk.identity.id, Owner::name("volume", owner)))) }

    async fn observe(_: &Project, Row { id, native }: Row) -> Result<Observation<Self>, ProviderError> {
        let taken = PROVIDER.decode::<Volume>(native)?;
        let (source, name) = id.rsplit_once('/').unwrap_or_default();
        let observed = Self { bytes: taken.bytes()?, source: Some(source.to_owned()), created_at: Some(taken.created_at) };
        Ok(Observation { name: Some(name.to_owned()), ..Observation::new(&id, taken.immutable(&id), Owner::named("volume", name), true, observed) })
    }

    async fn create(project: &Project, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let name = Owner::name("volume", owner);
        project.post::<Self>(format!("{}/{name}", disk.identity.id), json!({ "name": name })).await
    }
}
