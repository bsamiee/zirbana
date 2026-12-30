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
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zirbana_accounts::incus::{Endpoint, Native, Project, Row, snapshots};
use zirbana_accounts::{Discovery, Guarantees, Idempotency, Identity, Kind, Lookup, Observation, Operation, Owner, Ownership, ProviderError, Refusal, Scope, Submission, Supplier, observed_with};

use super::{Capabilities, Change, Disk, Image, Request, Snapshot, require_stopped_machine};
use crate::attachments::{Attachment, GuestDevice};
use crate::hardware::{DiskKind, architecture};
use crate::machines::Machine;
use crate::machines::incus::devices::{Devices, Properties, Volume};
use crate::machines::incus::{InstanceSnapshot, PROVIDER, edit, member};

// --- [VALUES] --------------------------------------------------------------------------

const INSCRIBED: &str = "marked-snapshot=";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct VolumeMount<'mount> {
    pub device: &'mount str,
    pub path: &'mount str,
    pub read_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
enum ContentType {
    Block,
    Filesystem,
    Iso,
}

#[derive(Deserialize)]
struct StorageVolume {
    content_type: ContentType,
    created_at: Timestamp,
    #[serde(default)]
    description: String,
    #[serde(default)]
    location: String,
    config: Option<Properties>,
    used_by: Option<Vec<String>>,
}

impl StorageVolume {
    fn immutable(&self, id: &str) -> String { format!("{id}@{}", self.created_at) }

    fn inscription(&self) -> String { format!("{INSCRIBED}{}", self.created_at) }

    fn bytes(&self) -> Result<Option<u64>, ProviderError> {
        let size = self.config.as_ref().and_then(|config| config.text("size")).map(str::parse::<ByteSize>).transpose();
        Ok(size.map_err(ProviderError::sdk(PROVIDER, "decode the Incus volume size"))?.map(|size| size.as_u64()).filter(|&bytes| bytes > 0))
    }
}

impl Native<Disk> for StorageVolume {
    fn identified(&self, id: &str) -> Result<Observation<()>, ProviderError> {
        let (name, owner) = (Volume::of(id)?.name.to_owned(), self.config.as_ref().and_then(Properties::owner));
        Ok(Observation { name: Some(name), location: member(&self.location), ..Observation::new(id, self.immutable(id), owner, true, ()) })
    }
}

impl Native<Snapshot> for StorageVolume {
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
    expanded_devices: Option<Devices>,
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
struct LocalImage {
    fingerprint: String,
    architecture: Option<String>,
    created_at: Option<Timestamp>,
    properties: Option<Properties>,
    aliases: Option<Vec<Named>>,
}

impl Native<Image> for LocalImage {
    fn identified(&self, _: &str) -> Result<Observation<()>, ProviderError> {
        let properties = self.properties.as_ref();
        let owner = properties.and_then(|properties| Owner::among([(Owner::KEY, properties.text(Owner::KEY)?)]));
        let name = self.aliases.iter().flatten().next().map(|alias| alias.name.as_str()).or_else(|| properties?.text("description")).map(str::to_owned);
        Ok(Observation { name, ..Observation::new(&self.fingerprint, &self.fingerprint, owner, true, ()) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Project> for Disk {
    type Native = Row;

    const ENDPOINT: Endpoint = Endpoint { names: &["storage-pools", "volumes/custom"], query: &[] };
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn capabilities() -> Capabilities { Capabilities { allocation_unit: NonZero::<u64>::MIN, .. } }

    fn id(project: &Project, _: &Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { volume_id(project, owner).map(Some) }

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Row, ProviderError>> { volumes(project, "1") }

    async fn observe(project: &Project, native: Row) -> Result<Observation<Self>, ProviderError> {
        let holders = holders(project, users(&native).collect()).await?;
        observed(project, native, &holders)
    }

    fn discover<'scope>(project: &'scope Project, lookup: Option<Lookup<'_>>) -> Discovery<'scope, Self> {
        observed_with(
            project.limits(),
            Self::rows(project, lookup),
            |volumes| holders(project, volumes.iter().flatten().flat_map(users).collect()),
            |native, holders| ready(observed(project, native, &holders.unwrap_or_default())),
        )
    }

    async fn find_order(project: &Project, request: &Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let Some(row) = <Self as Kind<Project>>::fetch(project, &volume_id(project, owner)?).await? else { return Ok(None) };
        let StorageVolume { created_at, .. } = PROVIDER.decode(&row.native)?;
        let is_copying = request.snapshot.is_some() && project.client.unfinished().await?.iter().any(|task| task.created_at <= created_at && task.resources.as_ref().is_none_or(BTreeMap::is_empty));
        let volume = <Self as Kind<Project>>::observe(project, row).await?;
        Ok(Some(Observation { ready: !is_copying, ..volume }))
    }

    async fn create(project: &Project, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = volume_id(project, owner)?;
        (!request.kind.is_some_and(DiskKind::has_rates)).ok_or_else(|| PROVIDER.refuse(&id, Refusal::Unsupported("Incus limits the rate of a volume on the device of its instance")))?;
        let (content, config, source) = match request.source(project).await? {
            None => (request.kind.map_or_else(|| ContentType::Block.to_string(), |kind| kind.name.clone()), Properties::default(), json!({})),
            Some(source) => copied(project, &request, &source).await?,
        };
        let config = config.without("dependent").with([Properties::mark(owner), ("size".to_owned(), format!("{}B", request.bytes))]);
        let body = json!({ "name": Owner::name("volume", owner), "type": "custom", "content_type": content, "source": source, "config": config });
        project.post::<Self>(id, body).await
    }

    async fn mark(project: &Project, disk: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { configure(project, disk, Properties::mark(owner)).await }

    async fn apply(project: &Project, disk: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &disk.identity.id;
        match change {
            Change::Grow(bytes) => {
                let grown = configure(project, disk, ("size".to_owned(), format!("{bytes}B"))).await;
                let is_running = matches!(&grown, Err(ProviderError::Unconfirmed(source)) if matches!(&**source, ProviderError::Answered { body, .. } if body.contains(r#""In use""#)));
                if is_running { Err(PROVIDER.refuse(id, Refusal::State("its pool grows a volume while no running instance holds it. Stop the instance first"))) } else { grown }
            }
            Change::Attach(place) | Change::ForceAttach(place) => {
                let is_mounted = disk.observed.kind.as_ref().is_some_and(|kind| kind.name == ContentType::Filesystem.to_string());
                (!is_mounted).ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("a filesystem volume needs a path in the guest. Mount it with one")))?;
                let label = place.interface.or(disk.name.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
                attach(project, place.machine, label, Volume::of(id)?.device()).await
            }
            Change::Detach(place) => detach(project, disk, place.machine, place.interface).await,
            Change::ForceDetach(halted) => match halted.confirm(PROVIDER, Supplier::<Machine>::find(project, Lookup::Id(&halted.server().id)).await?)? {
                None => Ok(None),
                Some(machine) => detach(project, disk, &machine, None).await,
            },
        }
    }

    async fn check_removal(project: &Project, disk: &Observation<Self>) -> Result<(), ProviderError> {
        let path = <Self as Kind<Project>>::ENDPOINT.at(&disk.identity.id)?.into_iter().chain(["snapshots"]).collect::<Vec<_>>();
        let snapshots = project.client.read::<Vec<String>>(&path, &[]).await?;
        snapshots.is_empty().ok_or_else(|| PROVIDER.refuse(&disk.identity.id, Refusal::State("Incus deletes a volume with its snapshots. Remove them first")))
    }
}

// --- [OBSERVATION]

fn guest_device(label: &str) -> GuestDevice {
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
    let contents = move |pool: String| {
        let listed = async move {
            let pool = pool.rsplit('/').next().unwrap_or_default().to_owned();
            let read = project.client.read::<Vec<Value>>(&["storage-pools", &pool, "volumes", "custom"], &[("recursion", recursion)]).await;
            let volumes = read.map_err(ProviderError::unread(format!("storage pool {pool}")))?;
            Ok(stream::iter(volumes).map(move |native| PROVIDER.decode::<Named>(&native).map(|volume| Row { id: format!("{pool}/{}", volume.name), native })))
        };
        listed.try_flatten_stream().boxed()
    };
    pools.map_ok(|pools| stream::iter(pools).map(Ok)).try_flatten_stream().map_ok(contents).try_flatten_unordered(None).boxed()
}

fn users(row: &Row) -> impl Iterator<Item = String> + use<> { row.native.get("used_by").and_then(|users| Vec::<String>::deserialize(users).ok()).into_iter().flatten() }

async fn holders(project: &Project, users: BTreeSet<String>) -> Result<Vec<Holder>, ProviderError> {
    let near = users.iter().filter(|address| address.starts_with("/1.0/profiles/") || instance(project, address).is_some()).collect::<Vec<_>>();
    let named = near.iter().exactly_one().ok().and_then(|address| instance(project, address)).map(|name| format!("name eq {name}"));
    let query = iter::chain([("recursion", "1")], named.as_deref().map(|filter| ("filter", filter))).collect::<Vec<_>>();
    if near.is_empty() { Ok(Vec::new()) } else { project.client.read(&["instances"], &query).await.map_err(ProviderError::unread("the use of the Incus volumes")) }
}

fn observed(project: &Project, Row { id, native }: Row, holders: &[Holder]) -> Result<Observation<Disk>, ProviderError> {
    let volume = PROVIDER.decode::<StorageVolume>(native)?;
    let (identified, reference) = (Native::<Disk>::identified(&volume, &id)?, Volume::of(&id)?);
    let near = holders.iter().filter(|machine| volume.location.is_empty() || volume.location == machine.location);
    let devices = near.flat_map(|machine| machine.expanded_devices.iter().flat_map(Devices::iter).map(move |(label, device)| (&machine.name, label, device)));
    let attachments = devices.filter(|(.., device)| device.volume() == Some(reference)).map(|(machine, label, _)| Attachment {
        machine: machine.clone(),
        interface: Some(label.clone()),
        device: (volume.content_type == ContentType::Block).then(|| guest_device(label)),
        ..
    });
    let attached = attachments.collect::<Vec<_>>();
    let users = volume.used_by.iter().flatten().map(|address| instance(project, address).unwrap_or_else(|| address.clone()));
    let others = users.filter(|user| attached.iter().all(|attachment| attachment.machine != *user)).map(|machine| Attachment { machine, .. }).collect::<Vec<_>>();
    let disk = Disk {
        bytes: volume.bytes()?,
        kind: Some(DiskKind { name: volume.content_type.to_string(), .. }),
        attached: iter::chain(attached, others).collect(),
        default_interface: identified.name.clone(),
    };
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
    let snapshot = project.client.find::<StorageVolume>(&<Snapshot as Kind<Project>>::ENDPOINT.at(&source.id)?, &[]).await?.ok_or_else(|| refuse(Refusal::Absent))?;
    let (ordered, Volume { pool, name }, content) = (request.bytes.get(), Volume::of(&source.id)?, snapshot.content_type.to_string());
    match snapshot.bytes()? {
        _ if snapshot.immutable(&source.id) != source.immutable => Err(refuse(Refusal::Replaced)),
        _ if request.kind.is_some_and(|kind| kind.name != content) => Err(refuse(Refusal::Unsupported("a copy keeps the content type of its snapshot"))),
        Some(bytes) if bytes > ordered => Err(refuse(Refusal::Unsupported("a copy cannot be smaller than its snapshot"))),
        Some(bytes) if bytes < ordered && project.pool.as_deref() != Some(pool) && snapshot.content_type != ContentType::Filesystem =>
            Err(refuse(Refusal::Unsupported("a copy into another pool keeps the size of its snapshot. Order that size and grow the copy"))),
        _ => Ok((content, snapshot.config.unwrap_or_default(), json!({ "type": "copy", "pool": pool, "name": name }))),
    }
}

pub async fn mount(project: &Project, disk: &Observation<Disk>, machine: &Observation<Machine>, mount: VolumeMount<'_>) -> Result<Submission, ProviderError> {
    let (id, path) = (&disk.identity.id, Path::new(mount.path));
    let (volume, _) = project.current::<_, StorageVolume>(disk).await?;
    (volume.content_type == ContentType::Filesystem && path.is_absolute() && path.parent().is_some())
        .ok_or_else(|| PROVIDER.refuse(id, "mounting requires a filesystem volume and an absolute guest path below the root"))?;
    let device = Volume::of(id)?.device().with([("path".to_owned(), mount.path.to_owned()), ("readonly".to_owned(), mount.read_only.to_string())]);
    attach(project, machine, mount.device, device).await.map(|operation| Submission::new(id, operation))
}

async fn attach(project: &Project, machine: &Observation<Machine>, label: &str, device: Properties) -> Result<Option<Operation>, ProviderError> {
    edit(project, machine, |instance| match instance.device(label) {
        Some(current) if *current == device => Ok(instance.settings.clone()),
        Some(_) => Err(PROVIDER.refuse(label, Refusal::State("the instance already has a device with this name"))),
        None => Ok(instance.settings.clone().attached(label, device)),
    })
    .await
}

async fn detach(project: &Project, disk: &Observation<Disk>, machine: &Observation<Machine>, interface: Option<&str>) -> Result<Option<Operation>, ProviderError> {
    let (id, holder) = (&disk.identity.id, &machine.identity.id);
    let attached = disk.observed.attached.iter().find(|attachment| attachment.machine == *holder).and_then(|attachment| attachment.interface.as_deref());
    let (label, volume) = (interface.or(attached).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?, Volume::of(id)?);
    edit(project, machine, |instance| match instance.device(label) {
        None => Ok(instance.settings.clone()),
        Some(device) => {
            let detached = instance.settings.clone().detached(label).filter(|_| device.volume() == Some(volume));
            detached.ok_or_else(|| PROVIDER.refuse(label, "the device is inherited or no longer refers to this volume"))
        }
    })
    .await
}

async fn configure(project: &Project, disk: &Observation<Disk>, setting: (String, String)) -> Result<Option<Operation>, ProviderError> {
    let (volume, etag) = project.current::<_, StorageVolume>(disk).await?;
    let body = json!({ "description": volume.description, "config": volume.config.unwrap_or_default().with([setting]) });
    project.client.submit(Method::PUT, &<Disk as Kind<Project>>::ENDPOINT.at(&disk.identity.id)?, Some(etag), Some(body)).await
}

// --- [SNAPSHOTS]

#[async_trait]
impl Kind<Project> for Snapshot {
    type Native = Row;

    const ENDPOINT: Endpoint = Endpoint { names: &["storage-pools", "volumes/custom", "snapshots"], query: &[] };
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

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
        let volume = PROVIDER.decode::<StorageVolume>(native)?;
        let source = id.rsplit_once('/').map(|(source, _)| source.to_owned());
        let snapshot = Self { bytes: volume.bytes()?, source, created_at: Some(volume.created_at), .. };
        Ok(Native::<Self>::identified(&volume, &id)?.map(|()| snapshot))
    }

    async fn create(project: &Project, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (id, name) = (&disk.identity.id, Owner::name("volume", owner));
        project.current::<_, StorageVolume>(disk).await?;
        project.post::<Self>(format!("{id}/{name}"), json!({ "name": name })).await
    }

    async fn mark(project: &Project, snapshot: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (volume, etag) = project.current::<_, StorageVolume>(snapshot).await?;
        let text = volume.description.split_whitespace().filter(|word| !word.starts_with(INSCRIBED)).join(" ");
        let description = format!("{} {}", Owner::inscribe(Some(&text), owner), volume.inscription());
        project.client.submit(Method::PATCH, &<Self as Kind<Project>>::ENDPOINT.at(&snapshot.identity.id)?, Some(etag), Some(json!({ "description": description }))).await
    }
}

// --- [IMAGES]

#[async_trait]
impl Kind<Project> for Image {
    type Native = Row;

    const ENDPOINT: Endpoint = Endpoint { names: &["images"], query: &[] };
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::None };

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

    async fn mark(project: &Project, image: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (_, etag) = project.current::<_, LocalImage>(image).await?;
        project.client.submit(Method::PATCH, &["images", &image.identity.id], Some(etag), Some(json!({ "properties": { (Owner::KEY): owner } }))).await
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
    let body = json!({ "source": { "type": kind, "name": name }, "aliases": [{ "name": Owner::name("image", owner) }], "properties": { (Owner::KEY): owner } });
    project.client.submit(Method::POST, &["images"], None, Some(body)).await.map(|operation| Submission { id: None, operation })
}
