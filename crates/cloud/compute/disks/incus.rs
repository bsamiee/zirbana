use core::{iter, num::NonZero, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use bytesize::ByteSize;
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream, stream::BoxStream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::Method;
use serde::{Deserialize, Serialize, de::IgnoredAny};
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zirbana_accounts::incus::{Endpoint, PROVIDER, Project, Row};
use zirbana_accounts::{Condition, Guarantees, Kind, Lookup, Observation, Operation, Owner, ProviderError, Refusal, Submission, Supplier};

use super::{Capabilities, Change, Disk, Image, ImageCapabilities, ImageRequest, Request, Snapshot};
use crate::attachments::Change::{Attach, Detach};
use crate::attachments::{Attachment, GuestDevice};
use crate::hardware::{DiskKind, architecture};
use crate::machines::Machine;
use crate::machines::incus::devices::{Properties, Volume};
use crate::machines::incus::{Instance, InstanceType, member};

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

#[derive(Debug, Clone, Deserialize)]
pub struct StorageVolume {
    content_type: ContentType,
    created_at: Timestamp,
    #[serde(default)]
    description: String,
    #[serde(default)]
    location: String,
    config: Option<Properties>,
    used_by: Option<Vec<String>>,
    snapshots: Option<Vec<Row<Self>>>,
    state: Option<IgnoredAny>,
}

impl StorageVolume {
    fn immutable(&self, id: &str) -> String { format!("{id}@{}", self.created_at) }

    fn mark(&self) -> String { format!("{}@{}=", Owner::KEY, self.created_at) }

    fn bytes(&self) -> Result<Option<u64>, ProviderError> {
        let size = self.config.as_ref().and_then(|config| config.text("size")).map(str::parse::<ByteSize>).transpose();
        Ok(size.map_err(ProviderError::sdk(PROVIDER, "decode the Incus volume size"))?.map(|size| size.as_u64()).filter(|&bytes| bytes > 0))
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct LocalImage {
    pub(crate) fingerprint: String,
    #[serde(rename = "type")]
    pub(crate) kind: InstanceType,
    pub(crate) profiles: Option<Vec<String>>,
    architecture: Option<String>,
    created_at: Option<Timestamp>,
    properties: Option<Properties>,
    aliases: Option<Vec<Alias>>,
}

#[derive(Debug, Clone, Deserialize)]
struct Alias {
    name: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Kind<Project> for Disk {
    type Native = Row<StorageVolume>;
    type Related = Vec<Row<Instance>>;

    const ENDPOINT: Endpoint = Endpoint { names: &["storage-pools", "volumes/custom"], .. };

    fn capabilities() -> Capabilities { Capabilities { allocation_unit: NonZero::<u64>::MIN, sells_rates: false, .. } }

    fn id(project: &Project, _: &Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { volume_id(project, owner).map(Some) }

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Row<StorageVolume>, ProviderError>> { volumes(project, "1") }

    async fn related(project: &Project, volumes: &[Row<StorageVolume>]) -> Result<Vec<Row<Instance>>, ProviderError> {
        let users = volumes.iter().flat_map(|row| row.native.used_by.iter().flatten()).collect::<BTreeSet<_>>();
        let near = users.into_iter().filter(|address| address.starts_with("/1.0/profiles/") || instance(project, address).is_some()).collect::<Vec<_>>();
        let named = near.iter().exactly_one().ok().and_then(|address| instance(project, address)).map(|name| format!("name eq {name}"));
        let query = iter::chain([("recursion", "1")], named.as_deref().map(|filter| ("filter", filter))).collect::<Vec<_>>();
        if near.is_empty() { Ok(Vec::new()) } else { project.client.get(["instances"], &query).await.map_err(ProviderError::unread("the use of the Incus volumes")) }
    }

    fn observe(project: &Project, Row { id, native: volume, .. }: Row<StorageVolume>, holders: &Vec<Row<Instance>>) -> Result<Observation<Self>, ProviderError> {
        let (reference, owner) = (Volume::of(&id)?, volume.config.as_ref().and_then(Properties::owner));
        let near = holders.iter().filter(|holder| volume.location.is_empty() || volume.location == holder.native.location);
        let devices = near.flat_map(|holder| holder.native.expanded_devices.iter().flatten().map(move |(label, device)| (holder, label, device)));
        let attached = devices.filter(|(.., device)| device.volume() == Some(reference)).map(|(holder, label, _)| Attachment {
            machine: holder.id.clone(),
            immutable: holder.native.uuid().map(str::to_owned),
            interface: Some(label.clone()),
            device: (volume.content_type == ContentType::Block).then(|| guest_device(label)),
            ..
        });
        let attached = attached.collect::<Vec<_>>();
        let users = volume.used_by.iter().flatten().map(|address| instance(project, address).unwrap_or_else(|| address.clone()));
        let others = users.filter(|user| attached.iter().all(|attachment| attachment.machine != *user)).map(|machine| Attachment { machine, .. }).collect::<Vec<_>>();
        let disk = Self {
            bytes: volume.bytes()?,
            kind: Some(DiskKind { name: volume.content_type.to_string(), .. }),
            attached: iter::chain(attached, others).collect(),
            default_interface: Some(reference.name.to_owned()),
        };
        Ok(Observation { name: Some(reference.name.to_owned()), location: member(&volume.location), ..Observation::new(&id, volume.immutable(&id), owner, Condition::Ready, disk) })
    }

    async fn find_order(project: &Project, request: &Self::Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let Some(row) = Self::fetch(project, &volume_id(project, owner)?).await? else { return Ok(None) };
        let created_at = row.native.created_at;
        let is_copying = request.snapshot.is_some() && project.tasks().await?.iter().any(|task| task.created_at <= created_at && task.resources.as_ref().is_none_or(BTreeMap::is_empty));
        let holders = Self::related(project, slice::from_ref(&row)).await?;
        Ok(Some(Observation { condition: (!is_copying).into(), ..Self::observe(project, row, &holders)? }))
    }

    fn check(project: &Project, request: &Request<'_>) -> Result<(), ProviderError> {
        let Some(Observation { identity, observed: source, .. }) = request.snapshot else { return Ok(()) };
        let is_moved = project.pool.as_deref() != Some(Volume::of(&identity.id)?.pool) && source.kind != Some(ContentType::Filesystem.to_string());
        let refusal = match (request.kind, source.bytes) {
            (Some(kind), _) if source.kind.as_ref() != Some(&kind.name) => "a copy keeps the content type of its snapshot",
            (_, Some(bytes)) if is_moved && bytes < request.bytes.get() => "a copy into another pool keeps the size of its snapshot. Order that size and grow the copy",
            _ => return Ok(()),
        };
        Err(PROVIDER.refuse(&identity.id, Refusal::Unsupported(refusal)))
    }

    async fn create(project: &Project, request: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = async {
            let (content, config, source) = match request.snapshot {
                None => (request.kind.map_or_else(|| ContentType::Block.to_string(), |kind| kind.name.clone()), Properties::default(), json!({})),
                Some(snapshot) => {
                    let (Volume { pool, name }, native) = (Volume::of(&snapshot.identity.id)?, Snapshot::current(project, snapshot).await?.native);
                    (native.content_type.to_string(), native.config.unwrap_or_default(), json!({ "type": "copy", "pool": pool, "name": name }))
                }
            };
            let config = config.without("dependent").owned(owner).with([("size", format!("{}B", request.bytes))]);
            Ok(json!({ "name": Owner::name("volume", owner), "type": "custom", "content_type": content, "source": source, "config": config }))
        };
        project.order::<Self>(&request, owner, body).await
    }

    async fn mark(project: &Project, disk: &Observation<Self>, owner: Uuid) -> Result<Operation, ProviderError> { configure(project, disk, |config| config.owned(owner)).await }

    async fn apply(project: &Project, disk: &Observation<Self>, change: &Self::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let id = &disk.identity.id;
        match change {
            Change::Grow(bytes) => {
                let grown = configure(project, disk, |config| config.with([("size", format!("{bytes}B"))])).await;
                let is_running = matches!(&grown, Err(ProviderError::Unconfirmed(source)) if matches!(&**source, ProviderError::Answered { body, .. } if body.contains(r#""In use""#)));
                if is_running { Err(PROVIDER.refuse(id, Refusal::State("its pool grows a volume while no running instance holds it. Stop the instance first"))) } else { grown }
            }
            Change::Attachment(Attach { to, .. }) => {
                let is_mounted = disk.observed.kind.as_ref().is_some_and(|kind| kind.name == ContentType::Filesystem.to_string());
                (!is_mounted).ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("a filesystem volume needs a path in the guest. Mount it with one")))?;
                let label = to.interface.or(disk.name.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
                attach(project, to.machine, label, Volume::of(id)?.device()).await
            }
            Change::Attachment(Detach { from, .. }) => {
                let held = from.among(&disk.observed.attached).and_then(|held| Some((&held.machine, held.interface.as_deref()?)));
                let Some((name, label)) = held else { return Ok(Operation::default()) };
                let Some(machine) = Supplier::<Machine>::find_by_id(project, name).await? else { return Ok(Operation::default()) };
                let detached = |instance: Instance| {
                    let is_held = instance.device(label).and_then(Properties::volume) == Some(Volume::of(id)?);
                    instance.detached(label).filter(|_| is_held).map(Some).ok_or_else(|| PROVIDER.refuse(label, "the device is inherited or no longer refers to this volume"))
                };
                project.revise(Method::PUT, &machine, detached).await
            }
        }
    }

    async fn check_removal(project: &Project, disk: &Observation<Self>) -> Result<(), ProviderError> {
        let path = <Self as Kind<Project>>::ENDPOINT.at(&disk.identity.id)?.into_iter().chain(["snapshots"]);
        let snapshots = project.client.get::<Vec<String>>(path, &[]).await?;
        snapshots.is_empty().ok_or_else(|| PROVIDER.refuse(&disk.identity.id, Refusal::State("Incus deletes a volume with its snapshots. Remove them first")))
    }
}

// --- [OBSERVATION]

fn guest_device(label: &str) -> GuestDevice {
    let escaped = label.replace('-', "--").replace('/', "-");
    let hashed = URL_SAFE_NO_PAD.encode(Sha256::digest(&escaped));
    let named = |limit: usize| format!("incus_{}", if escaped.len() > limit { hashed.get(..limit).unwrap_or(&hashed) } else { &escaped });
    let serials = [14, 30].map(named).into_iter().unique().collect::<Vec<_>>();
    let links = serials.iter().flat_map(|serial| ["scsi-0QEMU_QEMU_HARDDISK_", "virtio-"].map(|prefix| Path::new("/dev/disk/by-id").join(format!("{prefix}{serial}")))).collect();
    GuestDevice { links, serials }
}

fn volume_id(project: &Project, owner: Uuid) -> Result<String, ProviderError> {
    let pool = project.pool.as_ref().ok_or_else(|| PROVIDER.refuse("a storage volume", "select a storage pool"))?;
    Ok(format!("{pool}/{}", Owner::name("volume", owner)))
}

fn volumes<'scope>(project: &'scope Project, recursion: &'static str) -> BoxStream<'scope, Result<Row<StorageVolume>, ProviderError>> {
    let pools = async move {
        match &project.pool {
            Some(pool) => Ok(vec![pool.clone()]),
            None => project.client.get::<Vec<String>>(["storage-pools"], &[]).await,
        }
    };
    let contents = move |pool: String| {
        let pool = pool.rsplit('/').next().unwrap_or_default().to_owned();
        let volumes = project.client.rows::<Row<StorageVolume>>(["storage-pools", &pool, "volumes", "custom"], [("recursion", recursion)]);
        volumes.map_err(ProviderError::unread(format!("storage pool {pool}"))).map_ok(move |volume| volume.below(&pool)).boxed()
    };
    pools.map_ok(|pools| stream::iter(pools).map(Ok)).try_flatten_stream().map_ok(contents).try_flatten_unordered(None).boxed()
}

fn instance(project: &Project, address: &str) -> Option<String> { project.local_path(address)?.strip_prefix("/1.0/instances/").map(str::to_owned) }

// --- [CHANGES]

pub async fn mount(project: &Project, disk: &Observation<Disk>, machine: &Observation<Machine>, mount: VolumeMount<'_>) -> Result<Submission, ProviderError> {
    let (id, path) = (&disk.identity.id, Path::new(mount.path));
    let volume = Disk::current(project, disk).await?.native;
    (volume.content_type == ContentType::Filesystem && path.is_absolute() && path.parent().is_some())
        .ok_or_else(|| PROVIDER.refuse(id, "mounting requires a filesystem volume and an absolute guest path below the root"))?;
    let device = Volume::of(id)?.device().with([("path", mount.path)]).with([("readonly", mount.read_only)]);
    attach(project, machine, mount.device, device).await.map(|operation| Submission::new(id, operation))
}

async fn attach(project: &Project, machine: &Observation<Machine>, label: &str, device: Properties) -> Result<Operation, ProviderError> {
    project
        .revise(Method::PATCH, machine, |instance: Instance| match instance.device(label) {
            Some(current) if *current == device => Ok(None),
            Some(_) => Err(PROVIDER.refuse(label, Refusal::State("the instance already has a device with this name"))),
            None => Ok(Some(json!({ "devices": { (label): device } }))),
        })
        .await
}

async fn configure(project: &Project, disk: &Observation<Disk>, change: impl Fn(Properties) -> Properties + Send + Sync) -> Result<Operation, ProviderError> {
    let settings = |volume: StorageVolume| Ok(Some(json!({ "description": volume.description, "config": change(volume.config.unwrap_or_default()) })));
    project.revise(Method::PUT, disk, settings).await
}

// --- [SNAPSHOTS]

impl Kind<Project> for Snapshot {
    type Native = Row<StorageVolume>;

    const ENDPOINT: Endpoint = Endpoint { names: &["storage-pools", "volumes/custom", "snapshots"], .. };

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Row<StorageVolume>, ProviderError>> {
        let taken = volumes(project, "2").and_then(async |Row { id, native: volume, .. }| {
            let is_read = volume.state.is_some() || member(&volume.location).region.is_none();
            is_read.ok_or_else(|| PROVIDER.refuse(&id, Refusal::State("its cluster member is offline, so its snapshots are unknown")))?;
            Ok(stream::iter(volume.snapshots.unwrap_or_default().into_iter().map(move |snapshot| Ok(snapshot.below(&id)))))
        });
        taken.try_flatten().boxed()
    }

    fn id(_: &Project, disk: &&Observation<Disk>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(format!("{}/{}", disk.identity.id, Owner::name("volume", owner)))) }

    fn observe(_: &Project, Row { id, native: volume, .. }: Row<StorageVolume>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let (source, name) = id.rsplit_once('/').ok_or_else(|| ProviderError::incomplete(PROVIDER, &id))?;
        let mark = volume.mark();
        let marked = volume.description.split_whitespace().find_map(|word| word.strip_prefix(mark.as_str()));
        let owner = marked.map_or_else(|| Owner::named("volume", name), Owner::parse);
        let snapshot = Self { bytes: volume.bytes()?, kind: Some(volume.content_type.to_string()), source: Some(source.to_owned()), created_at: Some(volume.created_at) };
        Ok(Observation { name: Some(name.to_owned()), ..Observation::new(&id, volume.immutable(&id), owner, Condition::Ready, snapshot) })
    }

    async fn create(project: &Project, disk: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = async { Disk::current(project, disk).await.map(|_| json!({ "name": Owner::name("volume", owner) })) };
        project.order::<Self>(&disk, owner, body).await
    }

    async fn mark(project: &Project, snapshot: &Observation<Self>, owner: Uuid) -> Result<Operation, ProviderError> {
        let marked = |volume: StorageVolume| {
            let mark = format!("{}{owner}", volume.mark());
            let description = volume.description.split_whitespace().filter(|word| !word.starts_with(Owner::KEY)).chain([mark.as_str()]).join(" ");
            Ok(Some(json!({ "description": description })))
        };
        project.revise(Method::PATCH, snapshot, marked).await
    }
}

// --- [IMAGES]

impl Kind<Project> for Image {
    type Native = Row<LocalImage>;

    const ENDPOINT: Endpoint = Endpoint { names: &["images"], .. };

    fn guarantees() -> Guarantees { Guarantees { .. } }

    fn capabilities() -> ImageCapabilities { ImageCapabilities { captures_snapshots: true } }

    fn observe(_: &Project, Row { native: image, .. }: Row<LocalImage>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let properties = image.properties.as_ref();
        let owner = properties.and_then(|properties| Owner::among([(Owner::KEY, properties.text(Owner::KEY)?)]));
        let name = image.aliases.iter().flatten().next().map(|alias| alias.name.as_str()).or_else(|| properties?.text("description")).map(str::to_owned);
        let created_at = image.created_at.filter(|at| *at > Timestamp::UNIX_EPOCH);
        let observed = Self { architecture: image.architecture.as_deref().map(architecture), minimum_disk_bytes: None, created_at };
        Ok(Observation { name, ..Observation::new(&image.fingerprint, &image.fingerprint, owner, Condition::Ready, observed) })
    }

    async fn create(project: &Project, ImageRequest { machine, snapshot }: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        Machine::current(project, machine).await?;
        let id = &machine.identity.id;
        let source = snapshot.map_or_else(|| json!({ "type": "instance", "name": id }), |snapshot| json!({ "type": "snapshot", "name": format!("{id}/{snapshot}") }));
        let body = json!({ "source": source, "aliases": [{ "name": Owner::name("image", owner) }], "properties": { (Owner::KEY): owner } });
        project.client.submit(Method::POST, ["images"], Some(&body)).await.map(|operation| Submission { id: None, operation })
    }

    async fn mark(project: &Project, image: &Observation<Self>, owner: Uuid) -> Result<Operation, ProviderError> {
        project.revise(Method::PATCH, image, |_: LocalImage| Ok(Some(json!({ "properties": { (Owner::KEY): owner } })))).await
    }
}
