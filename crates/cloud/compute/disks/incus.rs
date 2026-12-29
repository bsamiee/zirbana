use core::{future::ready, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use bytesize::ByteSize;
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream, stream::BoxStream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zirbana_accounts::incus::{Endpoint, Native, Project, Row, snapshots};
use zirbana_accounts::{Discovery, Identity, Kind, Lookup, Observation, Operation, Owner, ProviderError, Refusal, Replay, Submission, Supplier, observed_with};

use super::{Attachment, Capabilities, Change, Disk, DiskKind, GuestDevice, Image, Request, Snapshot, require_stopped_machine};
use crate::machines::incus::{InstanceSnapshot, PROVIDER, Properties, VIRTUAL_MACHINE, edit, is_volume, mark_key, marked, member, tasks, volume};
use crate::{hardware::architecture, machines::Machine};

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

impl Native<Disk> for Volume {
    fn identified(&self, id: &str) -> Result<Observation<()>, ProviderError> {
        let name = id.split_once('/').map(|(_, name)| name.to_owned());
        Ok(Observation { name, location: member(&self.location), ..Observation::new(id, self.immutable(id), marked(self.config.as_ref()), true, ()) })
    }
}

impl Native<Snapshot> for Volume {
    fn identified(&self, id: &str) -> Result<Observation<()>, ProviderError> {
        let name = id.rsplit_once('/').map_or(id, |(_, name)| name);
        let inscription = self.inscription();
        let words = || self.description.split_whitespace();
        let is_marked = words().any(|word| word == inscription);
        let owner = Owner::among_or(words().filter(|_| is_marked).filter_map(|word| word.split_once('=')), || Owner::named("volume", name));
        Ok(Observation { name: Some(name.to_owned()), ..Observation::new(id, self.immutable(id), owner, true, ()) })
    }
}

#[derive(Deserialize)]
struct Holder {
    name: String,
    #[serde(default)]
    location: String,
    expanded_devices: Option<BTreeMap<String, Properties>>,
}

#[derive(Deserialize)]
struct LocalImage {
    fingerprint: String,
    #[serde(rename = "type")]
    kind: String,
    architecture: Option<String>,
    created_at: Option<Timestamp>,
    properties: Option<Properties>,
    aliases: Option<Vec<Named>>,
    profiles: Option<Vec<String>>,
}

impl Native<Image> for LocalImage {
    fn identified(&self, _: &str) -> Result<Observation<()>, ProviderError> {
        let owner = Owner::among(self.properties.iter().flatten());
        let description = || self.properties.as_ref()?.get("description");
        let name = self.aliases.iter().flatten().next().map(|alias| &alias.name).or_else(description).cloned();
        Ok(Observation { name, ..Observation::new(&self.fingerprint, &self.fingerprint, owner, true, ()) })
    }
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

// --- [DISKS]

#[async_trait]
impl Kind<Project> for Disk {
    type Native = Row;

    const ENDPOINT: Endpoint = Endpoint { names: &["storage-pools", "volumes/custom"], query: &[] };

    fn capabilities() -> Capabilities { Capabilities { allocation_unit: NonZero::<u64>::MIN } }

    fn id(project: &Project, _: &Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { volume_id(project, owner).map(Some) }

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Row, ProviderError>> { volumes(project, "1") }

    async fn observe(project: &Project, native: Row) -> Result<Observation<Self>, ProviderError> {
        let holders = holders(project, users(&native).collect()).await?;
        observed(project, native, &holders)
    }

    fn discover<'scope>(project: &'scope Project, lookup: Option<Lookup<'_>>) -> Discovery<'scope, Self> {
        observed_with(
            Self::rows(project, lookup),
            |volumes| holders(project, volumes.iter().flatten().flat_map(users).collect()),
            |native, holders| ready(observed(project, native, &holders.unwrap_or_default())),
        )
    }

    async fn find_order(project: &Project, request: &Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let Some(row) = <Self as Kind<Project>>::fetch(project, &volume_id(project, owner)?).await? else { return Ok(None) };
        let Volume { created_at, .. } = PROVIDER.decode(&row.native)?;
        let is_copying = request.snapshot.is_some() && tasks(project).await?.any(|task| task.created_at <= created_at && task.resources.as_ref().is_none_or(BTreeMap::is_empty));
        let found = <Self as Kind<Project>>::observe(project, row).await?;
        Ok(Some(Observation { ready: !is_copying, ..found }))
    }

    async fn create(project: &Project, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = volume_id(project, owner)?;
        (!request.kind.is_some_and(DiskKind::has_rates)).ok_or_else(|| PROVIDER.refuse(&id, Refusal::Unsupported("Incus limits the rate of a volume on the device of its instance")))?;
        let (content, config, source) = match request.source(project).await? {
            None => (request.kind.map_or("block", |kind| kind.name.as_str()).to_owned(), Properties::new(), json!({})),
            Some(source) => copied(project, &request, &source).await?,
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

fn guest_device(label: &str, content_type: &str) -> Option<GuestDevice> {
    (content_type == "block").then(|| {
        let escaped = label.replace('-', "--").replace('/', "-");
        let hashed = URL_SAFE_NO_PAD.encode(Sha256::digest(&escaped));
        let serials = [14, 30]
            .into_iter()
            .map(|limit| {
                let name = if escaped.len() > limit { hashed.get(..limit).unwrap_or(&hashed) } else { &escaped };
                format!("incus_{name}")
            })
            .unique()
            .collect::<Vec<_>>();
        let links = serials.iter().flat_map(|serial| ["scsi-0QEMU_QEMU_HARDDISK_", "virtio-"].map(|prefix| Path::new("/dev/disk/by-id").join(format!("{prefix}{serial}")))).collect();
        GuestDevice { links, serials }
    })
}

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
    let held = move |pool: String| {
        let listed = async move {
            let pool = pool.rsplit('/').next().unwrap_or_default().to_owned();
            let read = project.client.read::<Vec<Value>>(&["storage-pools", &pool, "volumes", "custom"], &[("recursion", recursion)]).await;
            let volumes = read.map_err(ProviderError::unread(format!("storage pool {pool}")))?;
            Ok(stream::iter(volumes).map(move |native| PROVIDER.decode::<Named>(&native).map(|held| Row { id: format!("{pool}/{}", held.name), native })))
        };
        listed.try_flatten_stream().boxed()
    };
    pools.map_ok(|pools| stream::iter(pools).map(Ok)).try_flatten_stream().map_ok(held).try_flatten_unordered(None).boxed()
}

fn users(row: &Row) -> impl Iterator<Item = String> + use<> { row.native.get("used_by").and_then(|users| Vec::<String>::deserialize(users).ok()).into_iter().flatten() }

async fn holders(project: &Project, users: BTreeSet<String>) -> Result<Vec<Holder>, ProviderError> {
    let near = users.iter().filter(|address| address.starts_with("/1.0/profiles/") || instance(project, address).is_some()).collect::<Vec<_>>();
    let named = near.iter().exactly_one().ok().and_then(|address| instance(project, address)).map(|name| format!("name eq {name}"));
    let query = iter::chain([("recursion", "1")], named.as_deref().map(|filter| ("filter", filter))).collect::<Vec<_>>();
    if near.is_empty() { Ok(Vec::new()) } else { project.client.read(&["instances"], &query).await.map_err(ProviderError::unread("the use of the Incus volumes")) }
}

fn observed(project: &Project, Row { id, native }: Row, holders: &[Holder]) -> Result<Observation<Disk>, ProviderError> {
    let volume = PROVIDER.decode::<Volume>(native)?;
    let identified = Native::<Disk>::identified(&volume, &id)?;
    let near = holders.iter().filter(|machine| volume.location.is_empty() || volume.location == machine.location);
    let devices = near.flat_map(|machine| machine.expanded_devices.iter().flatten().map(move |(label, device)| (&machine.name, label, device))).filter(|(.., device)| is_volume(device, &id));
    let seen = devices.map(|(machine, label, _)| Attachment { machine: machine.clone(), interface: Some(label.clone()), device: guest_device(label, &volume.content_type) }).collect::<Vec<_>>();
    let users = volume.used_by.iter().flatten().map(|address| instance(project, address).unwrap_or_else(|| address.clone()));
    let unseen = users.filter(|user| seen.iter().all(|held| held.machine != *user)).map(|machine| Attachment { machine, .. }).collect::<Vec<_>>();
    let disk = Disk { bytes: volume.bytes()?, kind: Some(DiskKind { name: volume.content_type, .. }), attached: iter::chain(seen, unseen).collect(), default_interface: identified.name.clone() };
    Ok(identified.map(|()| disk))
}

fn instance(project: &Project, address: &str) -> Option<String> {
    let place = Url::parse("http://localhost").ok()?.join(address).ok()?;
    let holder = place.query_pairs().find_map(|(key, named)| (key == "project").then_some(named));
    let name = place.path().strip_prefix("/1.0/instances/")?;
    (holder.as_deref().unwrap_or("default") == project.client.project()).then(|| name.to_owned())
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
    let (held, _) = project.current::<_, Volume>(disk).await?;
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
    let (held, etag) = project.current::<_, Volume>(disk).await?;
    let config = held.config.into_iter().flatten().chain([(key, value)]).collect::<Properties>();
    project.client.submit(Method::PUT, &<Disk as Kind<Project>>::ENDPOINT.at(id)?, Some(etag), Some(json!({ "description": held.description, "config": config }))).await
}

// --- [SNAPSHOTS]

#[async_trait]
impl Kind<Project> for Snapshot {
    type Native = Row;

    const ENDPOINT: Endpoint = Endpoint { names: &["storage-pools", "volumes/custom", "snapshots"], query: &[] };

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Row, ProviderError>> {
        let reported = |row: Result<Row, ProviderError>| {
            let row = row?;
            let location = row.native.get("location").and_then(Value::as_str).unwrap_or_default();
            let is_read = row.native.get("state").is_some_and(Value::is_object) || member(location).region.is_none();
            is_read.ok_or_else(|| PROVIDER.refuse(&row.id, Refusal::State("its cluster member is offline, so its snapshots are unknown"))).map(|()| row)
        };
        snapshots(volumes(project, "2").map(reported).boxed())
    }

    fn id(_: &Project, disk: &&Observation<Disk>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(format!("{}/{}", disk.identity.id, Owner::name("volume", owner)))) }

    async fn observe(_: &Project, Row { id, native }: Row) -> Result<Observation<Self>, ProviderError> {
        let taken = PROVIDER.decode::<Volume>(native)?;
        let source = id.rsplit_once('/').map(|(source, _)| source.to_owned());
        let snapshot = Self { bytes: taken.bytes()?, source, created_at: Some(taken.created_at) };
        Ok(Native::<Self>::identified(&taken, &id)?.map(|()| snapshot))
    }

    async fn create(project: &Project, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (id, name) = (&disk.identity.id, Owner::name("volume", owner));
        project.current::<_, Volume>(disk).await?;
        project.post::<Self>(format!("{id}/{name}"), json!({ "name": name })).await
    }

    async fn mark(project: &Project, found: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let (held, etag) = project.current::<_, Volume>(found).await?;
        let kept = held.description.split_whitespace().filter(|word| !word.starts_with(INSCRIBED)).join(" ");
        let description = format!("{} {}", Owner::inscribe(Some(&kept), owner), held.inscription());
        project.client.submit(Method::PATCH, &<Self as Kind<Project>>::ENDPOINT.at(id)?, Some(etag), Some(json!({ "description": description }))).await
    }
}

// --- [IMAGES]

#[async_trait]
impl Kind<Project> for Image {
    type Native = Row;

    const ENDPOINT: Endpoint = Endpoint { names: &["images"], query: &[] };
    const REPLAY: Replay = Replay::Mark;

    async fn observe(_: &Project, Row { native, .. }: Row) -> Result<Observation<Self>, ProviderError> {
        let image = PROVIDER.decode::<LocalImage>(native)?;
        let created_at = image.created_at.filter(|at| *at > Timestamp::UNIX_EPOCH);
        let observed = Self { architecture: image.architecture.as_deref().map(architecture), minimum_disk_bytes: None, created_at };
        Ok(image.identified(&image.fingerprint)?.map(|()| observed))
    }

    async fn create(project: &Project, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        require_stopped_machine(&current(project, machine).await?, PROVIDER)?;
        publish(project, "instance", &machine.identity.id, owner).await
    }

    async fn mark(project: &Project, found: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (_, etag) = project.current::<_, LocalImage>(found).await?;
        project.client.submit(Method::PATCH, &["images", &found.identity.id], Some(etag), Some(json!({ "properties": { (Owner::KEY): owner } }))).await
    }
}

pub async fn publish_snapshot(project: &Project, snapshot: &Observation<InstanceSnapshot>, owner: Uuid) -> Result<Submission, ProviderError> {
    current(project, snapshot).await?;
    publish(project, "snapshot", &snapshot.identity.id, owner).await
}

async fn current<T: Kind<Project, Native = Row>>(project: &Project, source: &Observation<T>) -> Result<Observation<T>, ProviderError> {
    source.confirm(PROVIDER, Supplier::<T>::find(project, Lookup::Id(&source.identity.id)).await?)
}

async fn publish(project: &Project, kind: &str, name: &str, owner: Uuid) -> Result<Submission, ProviderError> {
    let alias = Owner::name("image", owner);
    let body = json!({ "source": { "type": kind, "name": name }, "aliases": [{ "name": alias }], "properties": { (Owner::KEY): owner } });
    project.client.submit(Method::POST, &["images"], None, Some(body)).await.map(|operation| Submission { id: None, operation })
}

pub(crate) async fn launch_source(project: &Project, image: &str, remote: Option<&Url>) -> Result<(Value, Option<Vec<String>>), ProviderError> {
    #[derive(Deserialize)]
    struct Target {
        target: String,
    }

    match remote {
        Some(server) => Ok((json!({ "type": "image", "alias": image, "server": server.as_str(), "protocol": "simplestreams" }), None)),
        None => {
            let alias = project.client.find::<Target>(&["images", "aliases", image], &[]).await?;
            let fingerprint = alias.as_ref().map_or(image, |alias| &alias.target);
            let held = project.client.find::<LocalImage>(&["images", fingerprint], &[]).await?.ok_or_else(|| PROVIDER.refuse(image, "the project holds no such image. Name the server that does"))?;
            (held.kind == VIRTUAL_MACHINE).ok_or_else(|| PROVIDER.refuse(image, Refusal::Unsupported("it starts a container. Name an image of a virtual machine")))?;
            Ok((json!({ "type": "image", "fingerprint": held.fingerprint }), held.profiles))
        }
    }
}
