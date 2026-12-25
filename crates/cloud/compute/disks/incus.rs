use core::future::ready;
use core::iter;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use bytesize::ByteSize;
use futures::future::{OptionFuture, join_all};
use futures::stream::BoxStream;
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream};
use jiff::Timestamp;
use reqwest::{Method, Url};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana_accounts::incus::{Endpoint, Project, Row, snapshots};
use zirbana_accounts::{Identity, Kind, Lookup, Natives, Observation, Operation, Owner, ProviderError, Refusal, Submission, Supplier};

use super::{Attachment, Change, Disk, DiskKind, Request, Snapshot};
use crate::machines::incus::{PROVIDER, Properties, edit, is_volume, mark_key, marked, member, volume};
use crate::machines::{Machine, PowerState};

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
    #[serde(default)]
    attached: Vec<Attachment>,
}

impl Volume {
    fn immutable(&self, id: &str) -> String { format!("{id}@{}", self.created_at) }

    fn bytes(&self) -> Result<Option<u64>, ProviderError> {
        let size = self.config.as_ref().and_then(|config| config.get("size")).filter(|size| !size.is_empty()).map(|size| size.parse::<ByteSize>()).transpose();
        Ok(size.map_err(ProviderError::sdk(PROVIDER, "decode the Incus volume size"))?.map(|size| size.as_u64()).filter(|&bytes| bytes > 0))
    }
}

enum User<'volume> {
    Machine(String),
    Profile(&'volume str),
    Other(&'volume str),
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
        let machines = Arc::new(OnceCell::new());
        volumes(project, "1").and_then(move |row| attributed(project, Some(Arc::clone(&machines)), row)).boxed()
    }

    async fn fetch(project: &Project, id: &str) -> Result<Option<Row>, ProviderError> {
        let found = project.fetch(<Self as Kind<Project>>::ENDPOINT, id).await?;
        OptionFuture::from(found.map(|row| attributed(project, None, row))).await.transpose()
    }

    async fn observe(_: &Project, Row { id, native }: Row) -> Result<Observation<Self>, ProviderError> {
        let native = PROVIDER.decode::<Volume>(native)?;
        let (bytes, immutable) = (native.bytes()?, native.immutable(&id));
        let observed = Self { bytes, kind: Some(DiskKind { name: native.content_type, iops: None, throughput: None }), attached: native.attached };
        let name = id.split_once('/').map(|(_, name)| name.to_owned());
        Ok(Observation { name, location: member(&native.location), ..Observation::new(id, immutable, marked(native.config.as_ref()), true, observed) })
    }

    async fn recover(project: &Project, request: &Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let is_copying = OptionFuture::from(request.snapshot.map(|_| is_copying(project))).await.transpose()?.unwrap_or_default();
        let found = Supplier::<Self>::find(project, Lookup::Id(&volume_id(project, owner)?)).await?;
        Ok(found.map(|found| Observation { ready: !is_copying, ..found }))
    }

    async fn create(project: &Project, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = volume_id(project, owner)?;
        let is_unlimited = request.kind.is_none_or(|kind| kind.iops.is_none() && kind.throughput.is_none());
        is_unlimited.ok_or_else(|| PROVIDER.refuse(&id, Refusal::Unsupported("Incus limits the rate of a volume on the device of its instance")))?;
        let (content, config, source) = match request.snapshot {
            None => (request.kind.map_or(BLOCK, |kind| kind.name.as_str()).to_owned(), Properties::new(), json!({})),
            Some(source) => {
                let held = copied(project, &request, source).await?;
                let (pool, name) = source.id.split_once('/').unwrap_or_default();
                (held.content_type, held.config.unwrap_or_default(), json!({ "type": "copy", "pool": pool, "name": name }))
            }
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
                let is_held = holds(found, BLOCK) && !found.observed.attached.is_empty();
                OptionFuture::from(is_held.then(|| check_growth(project, found))).await.transpose()?;
                configure(project, found, "size".to_owned(), format!("{bytes}B")).await
            }
            Change::Attach(place) => {
                (!holds(found, FILESYSTEM)).ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("a filesystem volume needs a path in the guest. Mount it with one")))?;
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

fn holds(disk: &Observation<Disk>, content: &str) -> bool { disk.observed.kind.as_ref().is_some_and(|kind| kind.name == content) }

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

async fn attributed(project: &Project, listed: Option<Arc<OnceCell<Vec<Holder>>>>, Row { id, mut native }: Row) -> Result<Row, ProviderError> {
    let attached = attachments(project, &id, &PROVIDER.decode::<Volume>(&native)?, listed.as_deref()).await?;
    native.as_object_mut().into_iter().for_each(|fields| fields.extend([("attached".to_owned(), json!(attached))]));
    Ok(Row { id, native })
}

async fn attachments(project: &Project, id: &str, volume: &Volume, listed: Option<&OnceCell<Vec<Holder>>>) -> Result<Vec<Attachment>, ProviderError> {
    let users = volume.used_by.iter().flatten().map(|address| user(project, address)).collect::<Result<Vec<_>, _>>()?;
    let machines = match (users.as_slice(), listed) {
        (users, _) if users.iter().all(|user| matches!(user, User::Other(_))) => &Vec::new(),
        (_, Some(listed)) => listed.get_or_try_init(|| holders(project, None)).await?,
        ([User::Machine(name)], None) => &holders(project, Some(&format!("name eq {name}"))).await?,
        (_, None) => &holders(project, None).await?,
    };
    let is_near = |machine: &&Holder| volume.location.is_empty() || volume.location == machine.location;
    let seen = machines.iter().filter(is_near).flat_map(|machine| {
        let devices = machine.expanded_devices.iter().flatten().filter(move |(_, device)| is_volume(device, id));
        devices.map(move |(label, _)| Attachment { machine: machine.name.clone(), interface: Some(label.clone()) })
    });
    let seen = seen.collect::<Vec<_>>();
    let unseen = users.into_iter().filter_map(|user| match user {
        User::Machine(name) => seen.iter().all(|held| held.machine != name).then_some(name),
        User::Profile(address) => seen.is_empty().then(|| address.to_owned()),
        User::Other(address) => Some(address.to_owned()),
    });
    let unseen = unseen.map(|machine| Attachment { machine, interface: None }).collect::<Vec<_>>();
    Ok(iter::chain(seen, unseen).collect())
}

fn user<'volume>(project: &Project, address: &'volume str) -> Result<User<'volume>, ProviderError> {
    let place = Url::parse("http://localhost").and_then(|root| root.join(address)).map_err(ProviderError::sdk(PROVIDER, "decode the volume's user"))?;
    let holder = place.query_pairs().find(|(key, _)| key == "project").map_or_else(|| "default".into(), |(_, named)| named);
    Ok(match place.path_segments().into_iter().flatten().collect::<Vec<_>>().as_slice() {
        [_, "instances", name] if holder == project.client.project() => User::Machine((*name).to_owned()),
        [_, "profiles", _] => User::Profile(address),
        _ => User::Other(address),
    })
}

async fn holders(project: &Project, filter: Option<&str>) -> Result<Vec<Holder>, ProviderError> {
    let query = iter::chain([("recursion", "1")], filter.map(|filter| ("filter", filter))).collect::<Vec<_>>();
    project.client.read(&["instances"], &query).await
}

async fn is_copying(project: &Project) -> Result<bool, ProviderError> {
    #[derive(Deserialize)]
    struct Operations {
        #[serde(default)]
        running: Vec<Task>,
    }

    #[derive(Deserialize)]
    struct Task {
        description: String,
    }

    let operations = project.client.read::<Operations>(&["operations"], &[("recursion", "1")]).await?;
    Ok(operations.running.iter().any(|task| task.description == "Copying storage volume"))
}

// --- [CHANGES]

async fn copied(project: &Project, request: &Request<'_>, source: &Identity) -> Result<Volume, ProviderError> {
    let refuse = |refusal: Refusal| PROVIDER.refuse(&source.id, refusal);
    let held = project.client.find::<Volume>(&<Snapshot as Kind<Project>>::ENDPOINT.at(&source.id)?, &[]).await?.ok_or_else(|| refuse(Refusal::Absent))?;
    let (wanted, is_same_pool) = (request.bytes.get(), source.id.split_once('/').map(|(pool, _)| pool) == project.pool.as_deref());
    match held.bytes()? {
        _ if held.immutable(&source.id) != source.immutable => Err(refuse(Refusal::Replaced)),
        _ if request.kind.is_some_and(|kind| kind.name != held.content_type) => Err(refuse(Refusal::Unsupported("a copy keeps the content type of its snapshot"))),
        Some(bytes) if bytes > wanted => Err(refuse(Refusal::Unsupported("a copy cannot be smaller than its snapshot"))),
        Some(bytes) if bytes < wanted && !is_same_pool && held.content_type != FILESYSTEM =>
            Err(refuse(Refusal::Unsupported("a copy into another pool keeps the size of its snapshot. Order that size and grow the copy"))),
        _ => Ok(held),
    }
}

async fn check_growth(project: &Project, disk: &Observation<Disk>) -> Result<(), ProviderError> {
    #[derive(Deserialize)]
    struct Pool {
        driver: String,
    }

    let (pool, _) = disk.identity.id.split_once('/').unwrap_or_default();
    let Pool { driver } = project.client.read(&["storage-pools", pool], &[]).await?;
    let holders = disk.observed.attached.iter().filter(|held| matches!(driver.as_str(), "btrfs" | "dir") && held.interface.is_some());
    let checks = holders.map(async |held| {
        let machine = Supplier::<Machine>::find(project, Lookup::Id(&held.machine)).await?;
        let is_idle = machine.is_none_or(|machine| machine.observed.power == PowerState::Stopped);
        is_idle.ok_or_else(|| PROVIDER.refuse(&held.machine, Refusal::State("its pool keeps block volumes in files, which grow while the instance is stopped. Stop it first")))
    });
    join_all(checks).await.into_iter().collect()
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
        let owner = Owner::named("volume", name).or_else(|| Owner::inscribed(&taken.description));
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
        let description = Owner::inscribe(Some(&held.description), owner);
        project.client.submit(Method::PATCH, &<Self as Kind<Project>>::ENDPOINT.at(id)?, Some(etag), Some(json!({ "description": description }))).await
    }
}

fn reported(row: Row) -> Result<Row, ProviderError> {
    #[derive(Deserialize)]
    struct Held {
        #[serde(default)]
        location: String,
        state: Option<IgnoredAny>,
    }

    let Held { location, state } = PROVIDER.decode(&row.native)?;
    let is_read = state.is_some() || member(&location).region.is_none();
    is_read.ok_or_else(|| PROVIDER.refuse(&row.id, Refusal::State("its cluster member is offline, so its snapshots are unknown"))).map(|()| row)
}
