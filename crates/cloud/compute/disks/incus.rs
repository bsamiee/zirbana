use core::future::ready;
use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use async_trait::async_trait;
use bytesize::ByteSize;
use futures::future::OptionFuture;
use futures::stream::BoxStream;
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::incus::{Endpoint, Project, Row, snapshots};
use zirbana_accounts::{Identity, Kind, Lookup, Natives, Observation, Operation, Owner, ProviderError, Refusal, Submission};

use super::{Attachment, Change, Disk, DiskKind, Request, Snapshot};
use crate::machines::Machine;
use crate::machines::incus::{PROVIDER, Properties, edit, is_volume, mark_key, marked, member, tasks, volume};

// --- [VALUES] --------------------------------------------------------------------------

const FILESYSTEM: &str = "filesystem";

const INSCRIBED: &str = "marked-snapshot=";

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

    fn inscription(&self) -> String { format!("{INSCRIBED}{}", self.created_at) }

    fn bytes(&self) -> Result<Option<u64>, ProviderError> {
        let size = self.config.as_ref().and_then(|config| config.get("size")).filter(|size| !size.is_empty()).map(|size| size.parse::<ByteSize>()).transpose();
        Ok(size.map_err(ProviderError::sdk(PROVIDER, "decode the Incus volume size"))?.map(|size| size.as_u64()).filter(|&bytes| bytes > 0))
    }
}

#[derive(Deserialize)]
struct Holder {
    name: String,
    #[serde(default)]
    location: String,
    expanded_devices: Option<BTreeMap<String, Properties>>,
}

// --- [DISKS] ---------------------------------------------------------------------------

#[async_trait]
impl Kind<Project> for Disk {
    type Native = Row;

    const ENDPOINT: Endpoint = Endpoint { names: &["storage-pools", "volumes/custom"], query: &[] };

    fn id(project: &Project, _: &Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { volume_id(project, owner).map(Some) }

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Row, ProviderError>> {
        let listed = async move { attributed(project, volumes(project, "1").collect().await).await.map(stream::iter) };
        listed.try_flatten_stream().boxed()
    }

    async fn fetch(project: &Project, id: &str) -> Result<Option<Row>, ProviderError> {
        let found = project.fetch(<Self as Kind<Project>>::ENDPOINT, id).await.transpose();
        attributed(project, found.into_iter().collect()).await?.next().transpose()
    }

    async fn observe(_: &Project, Row { id, native }: Row) -> Result<Observation<Self>, ProviderError> {
        let (volume, attached) = PROVIDER.decode::<(Volume, Vec<Attachment>)>(native)?;
        let (bytes, immutable) = (volume.bytes()?, volume.immutable(&id));
        let observed = Self { bytes, kind: Some(DiskKind { name: volume.content_type, iops: None, throughput: None }), attached };
        let name = id.split_once('/').map(|(_, name)| name.to_owned());
        Ok(Observation { name, location: member(&volume.location), ..Observation::new(id, immutable, marked(volume.config.as_ref()), true, observed) })
    }

    async fn recover(project: &Project, request: &Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        match <Self as Kind<Project>>::fetch(project, &volume_id(project, owner)?).await? {
            None => Ok(None),
            Some(row) => {
                let (Volume { created_at, .. }, _) = PROVIDER.decode::<(Volume, Vec<Attachment>)>(&row.native)?;
                let is_copying = OptionFuture::from(request.snapshot.map(|_| is_copying(project, created_at))).await.transpose()?.unwrap_or_default();
                let found = <Self as Kind<Project>>::observe(project, row).await?;
                Ok(Some(Observation { ready: !is_copying, ..found }))
            }
        }
    }

    async fn create(project: &Project, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = volume_id(project, owner)?;
        let is_unlimited = request.kind.is_none_or(|kind| (kind.iops, kind.throughput) == (None, None));
        is_unlimited.ok_or_else(|| PROVIDER.refuse(&id, Refusal::Unsupported("Incus limits the rate of a volume on the device of its instance")))?;
        let (content, config, source) = match request.snapshot {
            None => (request.kind.map_or("block", |kind| kind.name.as_str()).to_owned(), Properties::new(), json!({})),
            Some(source) => copied(project, &request, source).await?,
        };
        let stated = [(mark_key(), owner.to_string()), ("size".to_owned(), format!("{}B", request.bytes))];
        let config = config.into_iter().filter(|(key, _)| key != "dependent").chain(stated).collect::<Properties>();
        let body = json!({ "name": Owner::name("volume", owner), "type": "custom", "content_type": content, "source": source, "config": config });
        project.post::<Self>(id, body).await
    }

    async fn mark(project: &Project, found: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { configure(project, found, mark_key(), owner.to_string()).await }

    async fn apply(project: &Project, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        match change {
            Change::Grow(bytes) => {
                found.observed.bytes.is_some().ok_or_else(|| PROVIDER.refuse(id, "growing it requires a known smaller size"))?;
                let grown = configure(project, found, "size".to_owned(), format!("{bytes}B")).await;
                let is_running = matches!(&grown, Err(ProviderError::Unconfirmed(source)) if matches!(&**source, ProviderError::Answered { body, .. } if body.contains(r#""In use""#)));
                if is_running { Err(PROVIDER.refuse(id, Refusal::State("its pool grows a volume while no running instance holds it. Stop the instance first"))) } else { grown }
            }
            Change::Attach(place) => {
                let is_mounted = found.observed.kind.as_ref().is_some_and(|kind| kind.name == FILESYSTEM);
                (!is_mounted).ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("a filesystem volume needs a path in the guest. Mount it with one")))?;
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
        snapshots.is_empty().ok_or_else(|| PROVIDER.refuse(&found.identity.id, Refusal::State("Incus deletes a volume with its snapshots. Remove them first")))
    }
}

// --- [READS]

fn volume_id(project: &Project, owner: Uuid) -> Result<String, ProviderError> {
    let pool = project.pool.as_ref().ok_or_else(|| PROVIDER.refuse("a storage volume", "select a storage pool"))?;
    Ok(format!("{pool}/{}", Owner::name("volume", owner)))
}

fn volumes<'scope>(project: &'scope Project, recursion: &'static str) -> BoxStream<'scope, Result<Row, ProviderError>> {
    let pools = async move {
        match &project.pool {
            Some(pool) => Ok(vec![pool.clone()]),
            None => project.client.read::<Vec<String>>(&["storage-pools"], &[]).await,
        }
    };
    let held = move |pool| pooled(project, pool, recursion).try_flatten_stream().boxed();
    pools.map_ok(|pools| stream::iter(pools).map(Ok)).try_flatten_stream().map_ok(held).try_flatten_unordered(None).boxed()
}

async fn pooled(project: &Project, pool: String, recursion: &str) -> Result<BoxStream<'static, Result<Row, ProviderError>>, ProviderError> {
    #[derive(Deserialize)]
    struct Named {
        name: String,
    }

    let pool = pool.rsplit('/').next().unwrap_or_default().to_owned();
    let read = project.client.read::<Vec<Value>>(&["storage-pools", &pool, "volumes", "custom"], &[("recursion", recursion)]).await;
    let volumes = read.map_err(ProviderError::unread(format!("storage pool {pool}")))?;
    Ok(stream::iter(volumes).map(move |native| PROVIDER.decode::<Named>(&native).map(|held| Row { id: format!("{pool}/{}", held.name), native })).boxed())
}

async fn attributed(project: &Project, rows: Vec<Result<Row, ProviderError>>) -> Result<impl Iterator<Item = Result<Row, ProviderError>>, ProviderError> {
    let read = |row: Result<Row, ProviderError>| row.and_then(|row| Ok((PROVIDER.decode::<Volume>(&row.native)?, row)));
    let volumes = rows.into_iter().map(read).collect::<Vec<_>>();
    let is_near = |address: &&String| address.starts_with("/1.0/profiles/") || instance(project, address).is_some();
    let users = volumes.iter().flatten().flat_map(|(volume, _)| volume.used_by.iter().flatten()).filter(is_near).collect::<BTreeSet<_>>();
    let named = users.iter().exactly_one().ok().and_then(|address| instance(project, address)).map(|name| format!("name eq {name}"));
    let query = iter::chain([("recursion", "1")], named.as_deref().map(|filter| ("filter", filter))).collect::<Vec<_>>();
    let holders = OptionFuture::from((!users.is_empty()).then(|| project.client.read::<Vec<Holder>>(&["instances"], &query))).await.transpose()?.unwrap_or_default();
    Ok(volumes.into_iter().map(move |held| {
        let (volume, Row { id, native }) = held?;
        let attached = attachments(project, &id, &volume, &holders);
        Ok(Row { id, native: json!([native, attached]) })
    }))
}

fn attachments(project: &Project, id: &str, volume: &Volume, holders: &[Holder]) -> Vec<Attachment> {
    let near = holders.iter().filter(|machine| volume.location.is_empty() || volume.location == machine.location);
    let seen = near.flat_map(|machine| {
        let devices = machine.expanded_devices.iter().flatten().filter(|(_, device)| is_volume(device, id));
        devices.map(|(label, _)| Attachment { machine: machine.name.clone(), interface: Some(label.clone()) })
    });
    let seen = seen.collect::<Vec<_>>();
    let users = volume.used_by.iter().flatten().map(|address| instance(project, address).unwrap_or_else(|| address.clone()));
    let unseen = users.filter(|user| seen.iter().all(|held| held.machine != *user)).map(|machine| Attachment { machine, interface: None }).collect::<Vec<_>>();
    iter::chain(seen, unseen).collect()
}

fn instance(project: &Project, address: &str) -> Option<String> {
    let place = Url::parse("http://localhost").ok()?.join(address).ok()?;
    let holder = place.query_pairs().find_map(|(key, named)| (key == "project").then_some(named));
    let name = place.path().strip_prefix("/1.0/instances/")?;
    (holder.as_deref().unwrap_or("default") == project.client.project()).then(|| name.to_owned())
}

async fn is_copying(project: &Project, recorded: Timestamp) -> Result<bool, ProviderError> {
    Ok(tasks(project).await?.any(|task| task.created_at <= recorded && task.resources.as_ref().is_none_or(BTreeMap::is_empty)))
}

// --- [CHANGES]

async fn copied(project: &Project, request: &Request<'_>, source: &Identity) -> Result<(String, Properties, Value), ProviderError> {
    let refuse = |refusal: Refusal| PROVIDER.refuse(&source.id, refusal);
    let held = project.client.find::<Volume>(&<Snapshot as Kind<Project>>::ENDPOINT.at(&source.id)?, &[]).await?.ok_or_else(|| refuse(Refusal::Absent))?;
    let (wanted, (pool, name)) = (request.bytes.get(), source.id.split_once('/').unwrap_or_default());
    match held.bytes()? {
        _ if held.immutable(&source.id) != source.immutable => Err(refuse(Refusal::Replaced)),
        _ if request.kind.is_some_and(|kind| kind.name != held.content_type) => Err(refuse(Refusal::Unsupported("a copy keeps the content type of its snapshot"))),
        Some(bytes) if bytes > wanted => Err(refuse(Refusal::Unsupported("a copy cannot be smaller than its snapshot"))),
        Some(bytes) if bytes < wanted && project.pool.as_deref() != Some(pool) && held.content_type != FILESYSTEM =>
            Err(refuse(Refusal::Unsupported("a copy into another pool keeps the size of its snapshot. Order that size and grow the copy"))),
        _ => Ok((held.content_type, held.config.unwrap_or_default(), json!({ "type": "copy", "pool": pool, "name": name }))),
    }
}

pub async fn mount(project: &Project, disk: &Observation<Disk>, machine: &Observation<Machine>, mount: VolumeMount<'_>) -> Result<Submission, ProviderError> {
    let (id, path) = (&disk.identity.id, Path::new(mount.path));
    let (held, _) = project.unchanged(disk, |held: &Volume| Some(held.immutable(id))).await?;
    (held.content_type == FILESYSTEM && path.is_absolute() && path.parent().is_some())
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

// --- [SNAPSHOTS] -----------------------------------------------------------------------

#[async_trait]
impl Kind<Project> for Snapshot {
    type Native = Row;

    const ENDPOINT: Endpoint = Endpoint { names: &["storage-pools", "volumes/custom", "snapshots"], query: &[] };

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Row, ProviderError>> { snapshots(volumes(project, "2").and_then(|row| ready(reported(row))).boxed()) }

    fn id(_: &Project, disk: &&Observation<Disk>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(format!("{}/{}", disk.identity.id, Owner::name("volume", owner)))) }

    async fn observe(_: &Project, Row { id, native }: Row) -> Result<Observation<Self>, ProviderError> {
        let taken = PROVIDER.decode::<Volume>(native)?;
        let (source, name) = id.rsplit_once('/').unwrap_or_default();
        let own = taken.inscription();
        let inscribed = Owner::inscribed(&taken.description).filter(|_| taken.description.split_whitespace().any(|word| word == own));
        let owner = inscribed.or_else(|| Owner::named("volume", name));
        let observed = Self { bytes: taken.bytes()?, source: Some(source.to_owned()), created_at: Some(taken.created_at) };
        Ok(Observation { name: Some(name.to_owned()), ..Observation::new(&id, taken.immutable(&id), owner, true, observed) })
    }

    async fn create(project: &Project, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (id, name) = (&disk.identity.id, Owner::name("volume", owner));
        project.unchanged(disk, |held: &Volume| Some(held.immutable(id))).await?;
        project.post::<Self>(format!("{id}/{name}"), json!({ "name": name })).await
    }

    async fn mark(project: &Project, found: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let (held, etag) = project.unchanged(found, |held: &Volume| Some(held.immutable(id))).await?;
        let kept = held.description.split_whitespace().filter(|word| !word.starts_with(INSCRIBED)).join(" ");
        let description = format!("{} {}", Owner::inscribe(Some(&kept), owner), held.inscription());
        project.client.submit(Method::PATCH, &<Self as Kind<Project>>::ENDPOINT.at(id)?, Some(etag), Some(json!({ "description": description }))).await
    }
}

fn reported(row: Row) -> Result<Row, ProviderError> {
    let location = row.native.get("location").and_then(Value::as_str).unwrap_or_default();
    let is_read = row.native.get("state").is_some_and(Value::is_object) || member(location).region.is_none();
    is_read.ok_or_else(|| PROVIDER.refuse(&row.id, Refusal::State("its cluster member is offline, so its snapshots are unknown"))).map(|()| row)
}
