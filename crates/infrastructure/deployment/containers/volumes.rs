use core::fmt::Display;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use itertools::{Either, Itertools};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::declaration::Listed;
use zirbana::file::{FileMode, FileOwner, MountPath};
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, FormerAddress, Id, Kind, ResourceOptions, Segment};
use zirbana::volume::{Access, Storage, Volume};
use zirbana_accounts::ObjectReference;
use zirbana_docker::{Docker, DockerError, Label, Project, ProjectClient, projects::Observation, volumes};
use zirbana_machine::files::{Content, Owner};
use zirbana_machine::{Machine, facts};
use zirbana_placement::candidates::{Assignment, Located};
use zirbana_provisioning::desired::Desired;
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::{Data, Dataset, Permissions, VolumeRefusal};

use crate::DeploymentError;
use crate::errors::refused;
use crate::host::paths::{EngineHome, Location};
use crate::machines::bootstrap::while_locked;
use crate::machines::removal::Inventory;
use crate::state::volumes::{Layout, Place, StoredVolume, VolumeEntry, VolumeKey, VolumeSource, Volumes, created};
use crate::state::work::Infrastructure;
use crate::state::work::continuity::Restoration;
use crate::state::work::storage::MountedDisk;
use crate::state::{Claim, Snapshot, work};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod claims;
pub(crate) mod shared;
pub mod transfer;
pub mod versions;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RECORDS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Directory {
    pub(crate) owner: Address,
    pub(crate) mount: Mount,
    pub(crate) id: Uuid,
}

impl Directory {
    pub(crate) fn path(&self) -> PathBuf { self.mount.directory(self.id) }

    pub(crate) async fn open<C: zirbana_volumes::Kind>(&self, machine: &Machine) -> Result<zirbana_volumes::Volume<C>, DeploymentError> {
        let lost = || refused(&self.owner, format!("has lost its directory `{}`", self.path().display()));
        self.mount.volume(machine, self.id).await?.ok_or_else(lost)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Origin {
    Docker { created: Timestamp },
    Disk { disk: ObjectReference, filesystem: Option<Uuid> },
    Shared,
}

impl Origin {
    pub fn disk(disk: &ObjectReference, mount: &Mount) -> Self {
        Self::Disk { disk: ObjectReference { owner: None, ..disk.clone() }, filesystem: mount.source.try_as_device_ref().map(|filesystem| filesystem.uuid) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Receipt {
    volume: String,
    owner: Id<{ Kind::Volume }>,
    archive: Option<FormerAddress>,
    origin: Origin,
}

impl Receipt {
    async fn read_all(machine: &Machine, home: EngineHome<'_>, volumes: impl IntoIterator<Item = &bollard::models::Volume>) -> Result<Vec<Self>, DeploymentError> {
        let volumes = volumes.into_iter().map(|volume| (Self::path(&volume.name, home), volume)).collect::<BTreeMap<_, _>>();
        let files = machine.with_privilege(home.scope().into()).contents::<Vec<u8>>(volumes.keys()).await?;
        let receipts = files.into_iter().map(|(path, bytes)| {
            let receipt: Self = zirbana::decoding::read(&bytes)?;
            let is_made = |volume: &&bollard::models::Volume| receipt.volume == volume.name && created(volume).is_some_and(|created| receipt.origin == Origin::Docker { created });
            volumes.get(&path).is_some_and(is_made).ok_or_else(|| refused(&(&receipt.owner).into(), format!("Docker volume {} no longer matches its machine record", receipt.volume)))?;
            Ok(receipt)
        });
        receipts.collect()
    }

    async fn save(&self, machine: &Machine, home: EngineHome<'_>) -> Result<(), DeploymentError> {
        machine.with_privilege(home.scope().into()).place([(Self::path(&self.volume, home), Content::file(serde_json::to_vec(self)?, 0o600))]).await?;
        Ok(())
    }

    fn path(volume: &str, home: EngineHome<'_>) -> PathBuf { home.path(Location::Volumes).join(volume) }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct RecordedVolume {
    key: VolumeKey,
    stored: StoredVolume,
    receipt: Option<Receipt>,
    directory: Option<Directory>,
}

impl RecordedVolume {
    pub(crate) fn of(state: &Snapshot, volume: VolumeEntry<'_>, attached: Option<&Name>) -> Result<Self, DeploymentError> {
        let (owner, VolumeEntry { key, stored }) = (volume.owner(), volume);
        let (origin, directory) = match &stored.place {
            Place::Docker { created } => (created.map(|created| Origin::Docker { created }), None),
            Place::Claim { .. } => return Err(refused(&owner, format!("is in {}, where no Docker volume holds it", stored.on.iter().format(", ")))),
            Place::Directory { storage, id, .. } => {
                let unmounted = || refused(&owner, format!("is on {storage}, which no machine of this volume has mounted. A whole `apply` mounts it"));
                let on = attached.or_else(|| volume.machines().find(|on| state.reaches(stored, on))).ok_or_else(unmounted)?;
                let (origin, mount) = state.mounted(storage, on)?;
                (Some(origin), Some(Directory { owner: owner.clone(), mount: mount.clone(), id: *id }))
            }
        };
        let receipt = volume.id().zip(origin).map(|(id, origin)| Receipt { volume: stored.volume.clone(), owner: id.clone(), archive: stored.archive.clone(), origin });
        Ok(Self { key: key.clone(), stored: stored.clone(), receipt, directory })
    }

    pub(crate) const fn entry(&self) -> VolumeEntry<'_> { VolumeEntry { key: &self.key, stored: &self.stored } }
    pub(crate) fn on_disk(&self) -> Option<&Directory> { self.directory.as_ref().filter(|_| self.stored.disk().is_some()) }

    pub(crate) fn paths(&self) -> impl Iterator<Item = PathBuf> {
        let linked = self.directory.iter().filter(|_| self.stored.shared_filesystem().is_some());
        self.directory.iter().map(Directory::path).chain(linked.map(|directory| shared::link(directory.id)))
    }

    pub(crate) fn mismatch(&self, project: &Project, observed: &bollard::models::Volume) -> Option<String> {
        let volume = self.entry();
        let is_recorded = volume.id().map_or_else(|| project.owns_volume(observed, None), |_| matches(project, observed, self.paths().last().as_deref()));
        volume.refusal(Some(observed)).or_else(|| (!is_recorded).then(|| format!("volume {} no longer has the owner or mount recorded for {volume}", volume.name())))
    }

    pub(crate) async fn observe(&self, docker: &ProjectClient, home: EngineHome<'_>) -> Result<Option<bollard::models::Volume>, DeploymentError> {
        let owner = self.entry().owner();
        let observing = async {
            let volume = docker.volume(&self.stored.volume).await?;
            match &self.directory {
                None => self.require_docker_receipt(docker, home, volume.as_ref()).await?,
                Some(directory) => {
                    let record = directory.mount.records::<Receipt>(&docker.host().machine).await?.remove(&directory.id);
                    let refusal = record.as_ref().map_or(Some(VolumeRefusal::Vacant), |record| record.contents.as_ref().err().cloned());
                    refusal.map_or(Ok(()), |refusal| Err(refused(&owner, format!("cannot be read from `{}`: {refusal}", directory.path().display()))))?;
                    self.require_receipt(record.and_then(|record| record.owner).as_ref(), self.receipt.as_ref())?;
                }
            }
            volume.as_ref().and_then(|observed| self.mismatch(&docker.project, observed)).map_or(Ok(volume), |reason| Err(refused(&owner, reason)))
        };
        observing.await.map_err(|error: DeploymentError| error.at(owner.clone()))
    }

    pub(crate) async fn require_removable(&self, docker: &Docker, volume: Option<&bollard::models::Volume>) -> Result<(), DeploymentError> {
        let reviewing = async {
            let Some(Directory { mount, id, .. }) = &self.directory else { return self.require_docker_receipt(docker, EngineHome::System, volume).await };
            let stored = mount.removable::<Receipt>(&docker.host().machine, *id).await?;
            self.require_receipt(stored.as_ref(), stored.as_ref().and(self.receipt.as_ref()))
        };
        reviewing.await.map_err(|error: DeploymentError| error.at(self.entry().owner()))
    }

    pub(crate) async fn remove(&self, docker: &Docker, volume: Option<&bollard::models::Volume>, unregister: impl AsyncFnOnce() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let machine = &docker.host().machine;
        if let Some(Directory { mount, id, .. }) = self.on_disk() {
            let admit = async |stored: Option<Receipt>| {
                self.require_receipt(stored.as_ref(), stored.as_ref().and(self.receipt.as_ref()))?;
                unregister().await
            };
            return mount.remove(machine, *id, admit).await;
        }
        let unregistering = async {
            self.require_removable(docker, volume).await?;
            unregister().await
        };
        let Some(directory) = &self.directory else {
            let removing = async {
                unregistering.await?;
                let left = self.receipt.iter().map(|receipt| (Receipt::path(&receipt.volume, EngineHome::System), Content::Absent));
                Ok(machine.root().place(left).await.map(drop)?)
            };
            return while_locked(machine, EngineHome::System, removing).await;
        };
        unregistering.await?;
        shared::disconnect(machine, [directory.id]).await
    }

    fn require_receipt(&self, stored: Option<&Receipt>, recorded: Option<&Receipt>) -> Result<(), DeploymentError> {
        (stored == recorded).ok_or_else(|| refused(&self.entry().owner(), format!("the receipt of volume {} differs from the one the deployment recorded", self.stored.volume)))
    }

    async fn require_docker_receipt(&self, docker: &Docker, home: EngineHome<'_>, volume: Option<&bollard::models::Volume>) -> Result<(), DeploymentError> {
        let Some(receipt) = &self.receipt else { return Ok(()) };
        self.require_receipt(Receipt::read_all(&docker.host().machine, home, volume).await?.first(), volume.map(|_| receipt))
    }
}

// --- [DECLARATIONS]

#[derive(Debug)]
pub struct Declaration<'run, M> {
    pub docker: &'run ProjectClient,
    pub observed: &'run Observation,
    pub volume: &'run Volume<M>,
    pub request: Uuid,
    pub on: Option<&'run Id<{ Kind::Machine }>>,
    pub machine: &'run Machine,
    pub home: EngineHome<'run>,
}

impl<M> Declaration<'_, M> {
    pub async fn open(&self, state: &Snapshot, mounted: Option<(Origin, &Mount)>) -> Result<StoredVolume, DeploymentError> {
        match (&self.volume.storage, self.on, mounted) {
            (None, ..) => while_locked(self.machine, self.home, self.open_in_docker(state)).await,
            (Some(storage), Some(on), Some((origin, mount))) => self.open_on(state, on, storage, mount, origin).await,
            (Some(storage), ..) => Err(self.refuse(format!("needs {storage}, which is not mounted"))),
        }
    }

    pub(crate) async fn provide(&self, claim: &Claim) -> Result<(), DeploymentError>
    where M: Clone {
        let (state, owner) = (claim.state(), Address::from(&self.volume.id));
        require_in_place(&state.volumes, self.volume, self.on.cloned().map(ComputeTarget::from))?;
        let mounted = self.volume.storage.as_ref().zip(self.on).map(|(storage, on)| state.mounted(storage, on.name())).transpose()?;
        let opened = self.open(&state, mounted).await.map_err(|error| error.at(owner))?;
        claim.record_volume(&self.volume.id, opened).await
    }

    fn refuse(&self, reason: impl Display) -> DeploymentError { refused(&(&self.volume.id).into(), reason) }

    fn select<'known>(&'known self, state: &'known Snapshot, receipts: impl IntoIterator<Item = &'known Receipt>, root: Option<&Path>) -> Result<Selection<'known>, DeploymentError> {
        let (id, prefix, owner) = (&self.volume.id, prefix(&self.docker.project), Address::from(&self.volume.id));
        let receipts = receipts.into_iter().map(|receipt| (receipt.volume.as_str(), receipt)).filter(|(name, _)| name.starts_with(&prefix)).collect::<BTreeMap<_, _>>();
        let volumes = self.observed.volumes.iter().map(|volume| (volume.name.as_str(), volume)).collect::<BTreeMap<_, _>>();
        let record = state.volumes.at(&owner);
        let registered = receipts.iter().map(|(name, receipt)| (*name, receipt.owner.name().as_ref(), true));
        let unregistered = volumes.iter().filter(|(name, _)| !receipts.contains_key(*name)).filter_map(|(name, volume)| {
            let is_here = root.map_or(device(volume).is_none(), |root| device(volume).is_some_and(|device| device.starts_with(root)));
            Some((*name, allocation(&prefix, name)?.0, is_here))
        });
        let survivors = registered.chain(unregistered).filter(|(volume, owner, _)| self.volume.names().any(|name| *owner == name.as_ref()) && state.volumes.find(volume).is_none());
        let (here, elsewhere): (Vec<_>, Vec<_>) = survivors.partition_map(|(volume, _, is_here)| if is_here { Either::Left(volume) } else { Either::Right(volume) });
        let volume = match (record, here.as_slice(), elsewhere.as_slice()) {
            (Some(recorded), ..) => recorded.name().to_owned(),
            (None, ..) if !self.observed.volumes_complete => return Err(self.refuse("Docker could not list all volumes for recovery")),
            (None, [survivor], _) => (*survivor).to_owned(),
            (None, [_, _, ..], _) => return Err(self.refuse("more than one surviving volume matches its name and aliases")),
            (None, [], [survivor, ..]) => return Err(self.refuse(format!("surviving volume {survivor} uses different storage"))),
            (None, [], []) if root.is_some() => format!("{prefix}{}.{}", id.name(), self.request.simple()),
            (None, [], []) => available(&prefix, id.name(), &state.volumes, &self.observed.volumes),
        };
        let (written, observed) = (receipts.get(volume.as_str()).copied(), volumes.get(volume.as_str()).copied());
        let others = receipts.values().filter(|receipt| receipt.volume != volume).collect::<Vec<_>>();
        let namesake = others.iter().find(|receipt| receipt.owner == *id);
        namesake.map_or(Ok(()), |receipt| Err(self.refuse(format!("volume {} still belongs to this name. Apply its rename first", receipt.volume))))?;

        let known = state.archive_owners.get(&owner);
        let (former, archived) = match (written, record) {
            (Some(written), _) => (Address::from(&written.owner), written.archive.clone()),
            (None, Some(recorded)) => (owner.clone(), recorded.archive.clone()),
            (None, None) => {
                let allocated = allocation(&prefix, &volume).and_then(|(allocated, _)| Id::<{ Kind::Volume }>::parse_name(allocated).ok());
                let former = allocated.map_or_else(|| owner.clone(), |allocated| (&allocated).into());
                let archive = known.cloned().unwrap_or_else(|| former.clone().into());
                (former, Some(archive))
            }
        };
        let continues = |recorded: VolumeEntry<'_>| archived == recorded.archive || recorded.archive.is_none() && archived.as_deref() == Some(&former);
        record.is_none_or(continues).ok_or_else(|| self.refuse(format!("the receipt of volume {volume} and the deployment disagree about its owner")))?;
        let is_taken = |original: &Address| {
            let is_recorded = state.archive_owners.iter().any(|(current, held)| *current != owner && **held == *original);
            is_recorded || others.iter().any(|receipt| receipt.archive.as_deref() == Some(original))
        };
        let archive = match archived {
            Some(original) if !is_taken(&original) => Some(original),
            Some(original) if *original != former => return Err(self.refuse("another volume already holds its archives")),
            None if former == owner => None,
            Some(_) | None => Some(FormerAddress::from(id)).filter(|original| !is_taken(original)),
        };
        (known.is_none() || known == archive.as_ref()).ok_or_else(|| self.refuse("the volume and the deployment disagree about its original archive"))?;
        Ok(Selection { record, written, observed, volume, archive })
    }

    fn permissions(&self, state: &Snapshot) -> Result<Option<Permissions>, DeploymentError> {
        let Volume { id, owner, mode, .. } = self.volume;
        let recorded = state.volumes.declared(id).and_then(|_| state.work_of::<work::storage::Volume>(&id.into()));
        let is_given = recorded.is_some_and(|given| (&given.declared.owner, &given.declared.mode) == (owner, mode));
        let declared = permissions(self.volume)?;
        Ok((!is_given && declared != Permissions { .. }).then_some(declared))
    }

    async fn open_in_docker(&self, state: &Snapshot) -> Result<StoredVolume, DeploymentError> {
        let Self { docker, observed, on, machine, home, .. } = *self;
        let permissions = self.permissions(state)?;
        let receipts = Receipt::read_all(machine, home, &observed.volumes).await?;
        let selection = self.select(state, &receipts, None)?;
        let name = &selection.volume;
        let current = docker.volume(name).await?;
        DeploymentError::retained(selection.record.and_then(|recorded| recorded.refusal(current.as_ref())))?;
        selection.require_unchanged(&docker.project, current.as_ref(), None)?;
        let volume = match current {
            Some(volume) => volume,
            None => docker.ensure_volume(docker.project.volume(name.clone(), name, None)).await?,
        };
        let created = created(&volume).ok_or_else(|| self.refuse("Docker supplied no creation time to identify this volume"))?;
        if let Some(permissions) = permissions {
            docker.with_volume(&volume, None, async |mounted| mounted.permit(permissions.owner.as_ref(), permissions.mode).await).await?;
        }
        let receipt = Receipt { volume: selection.volume, owner: self.volume.id.clone(), archive: selection.archive, origin: Origin::Docker { created } };
        receipt.save(machine, home).await?;
        let on = on.cloned().map(ComputeTarget::from).into_iter().collect();
        Ok(StoredVolume { archive: receipt.archive, on, ..StoredVolume::in_docker(volume.name, Some(created)) })
    }

    async fn open_on(&self, state: &Snapshot, on: &Id<{ Kind::Machine }>, storage: &Storage, mount: &Mount, origin: Origin) -> Result<StoredVolume, DeploymentError> {
        let is_shared = origin == Origin::Shared;
        let records = mount.records::<Receipt>(self.machine).await?;
        let receipts = || records.values().filter_map(|record| record.owner.as_ref());
        receipts().all(|receipt| receipt.origin == origin).ok_or_else(|| self.refuse("the disk or filesystem differs from the one its volumes were recorded on"))?;
        let selection = self.select(state, receipts(), Some(if is_shared { Path::new(shared::LINKS) } else { &mount.path }))?;
        let name = &selection.volume;
        let id = request(&self.docker.project, name).ok_or_else(|| self.refuse(format!("volume {name} has no name of a directory on its disk")))?;
        let recorded_there = records.get(&id).and_then(|record| record.owner.as_ref());
        (recorded_there == selection.written).ok_or_else(|| self.refuse(format!("volume {name} and the record of its directory {id} disagree")))?;
        let source = if is_shared { shared::link(id) } else { mount.directory(id) };
        self.require_exclusive(&selection, &source).await?;
        let unreadable = records.iter().find(|(_, record)| !is_shared && selection.written.is_none() && record.owner.is_none());
        unreadable.map_or(Ok(()), |(id, _)| Err(self.refuse(format!("disk directory {id} has no readable record of its owner. Repair that before creating a volume"))))?;
        let recorded = state.volumes.declared(&self.volume.id);
        let directory = &Directory { owner: (&self.volume.id).into(), mount: mount.clone(), id };
        let layout = match self.volume.access {
            Access::Versions(_) => {
                self.settle::<Dataset>(state, directory, &selection, origin).await?;
                Layout::Versions { published: recorded.and_then(StoredVolume::published) }
            }
            access @ (Access::SingleMachine | Access::Shared) => {
                let several = access == Access::Shared;
                let stays = several || recorded.is_none_or(|recorded| recorded.on.len() <= 1);
                stays.ok_or_else(|| self.refuse("is mounted on several machines. Place its programs on one of them before it takes `single-machine`"))?;
                let mut data = self.settle::<Data>(state, directory, &selection, origin).await?;
                let is_open = |restore: &Uuid| state.open_works::<Restoration>().any(|(.., restoration)| restoration.id == *restore);
                let ended = data.contents.restorations.keys().copied().filter(|restore| !is_open(restore)).collect::<Vec<_>>();
                for restore in ended {
                    data.discard(restore).await?;
                }
                Layout::Files { folder: data.contents.current, several }
            }
        };
        if !is_shared {
            self.docker.ensure_volume(self.docker.project.volume(name.clone(), name, Some(volumes::directory(&source)?))).await?;
        }
        let on = if is_shared { recorded.map_or_default(|recorded| recorded.on.clone()) } else { BTreeSet::from([on.clone().into()]) };
        Ok(StoredVolume { volume: name.clone(), archive: selection.archive.clone(), place: Place::Directory { storage: storage.clone(), id, layout }, on })
    }

    async fn settle<C: zirbana_volumes::Kind>(&self, state: &Snapshot, directory: &Directory, selection: &Selection<'_>, origin: Origin) -> Result<zirbana_volumes::Volume<C>, DeploymentError> {
        let Directory { mount, id, .. } = directory;
        let receipt = Receipt { volume: selection.volume.clone(), owner: self.volume.id.clone(), archive: selection.archive.clone(), origin };
        let permissions = self.permissions(state)?;
        let mut volume = match selection {
            Selection { written: Some(_), .. } => directory.open(self.machine).await?.change_owner(&receipt).await?,
            Selection { written: None, record: None, observed: None, .. } => mount.create(self.machine, *id, permissions.as_ref().unwrap_or(&Permissions { .. }), &receipt).await?,
            Selection { written: None, .. } => return Err(self.refuse(format!("`{}` has no record of its owner, although volume {} is known", directory.path().display(), receipt.volume))),
        };
        if let Some(permissions) = &permissions {
            volume.permit(permissions).await?;
        }
        Ok(volume)
    }

    async fn require_exclusive(&self, selection: &Selection<'_>, source: &Path) -> Result<(), DeploymentError> {
        let Selection { record, written, observed, volume: name, .. } = selection;
        let (inventory, paths) = (Inventory::read(self.docker).await?, [source.to_owned()]);
        DeploymentError::retained(inventory.sharing(name, &paths).map(|volume| format!("Docker volume {} also mounts the directory of {}", volume.name, self.volume.id)))?;
        selection.require_unchanged(&self.docker.project, inventory.volume(name), Some(source))?;
        let mut mounts = inventory.containers.iter().flat_map(|container| container.mounts.iter().flatten());
        let is_unregistered = written.is_none() && record.is_none() && observed.is_some();
        let is_mounted = is_unregistered && mounts.any(|mount| mount.name.as_ref() != Some(name) && mount.source.as_ref().is_some_and(|source| overlaps(&paths, Path::new(source))));
        (!is_mounted).ok_or_else(|| self.refuse("a container also mounts the unregistered disk directory"))
    }
}

struct Selection<'known> {
    record: Option<VolumeEntry<'known>>,
    written: Option<&'known Receipt>,
    observed: Option<&'known bollard::models::Volume>,
    volume: String,
    archive: Option<FormerAddress>,
}

impl Selection<'_> {
    fn require_unchanged(&self, project: &Project, current: Option<&bollard::models::Volume>, directory: Option<&Path>) -> Result<(), DeploymentError> {
        let difference = match (self.observed, current) {
            (None, None) => None,
            (Some(before), Some(now)) if volumes::identity(before) == volumes::identity(now) => (!matches(project, now, directory)).then_some("has another owner or mount"),
            (Some(_), Some(_) | None) | (None, Some(_)) => Some("changed during recovery"),
        };
        DeploymentError::retained(difference.map(|reason| format!("volume {} {reason}", self.volume)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

pub(crate) fn name(project: &Project, volumes: &Volumes, id: &Id<{ Kind::Volume }>) -> String {
    volumes.declared(id).map_or_else(|| available(&prefix(project), id.name(), volumes, &[]), |recorded| recorded.volume.clone())
}

fn prefix(project: &Project) -> String { project.container_name(format_args!("{}.", Kind::Volume)) }
fn request(project: &Project, volume: &str) -> Option<Uuid> { allocation(&prefix(project), volume)?.1.parse().ok() }

fn allocation<'name>(prefix: &str, volume: &'name str) -> Option<(&'name str, &'name str)> {
    let name = volume.strip_prefix(prefix)?;
    Some(name.split_once('.').unwrap_or((name, "0")))
}

fn available(prefix: &str, name: &Name, recorded: &Volumes, observed: &[bollard::models::Volume]) -> String {
    let volumes = recorded.iter().map(VolumeEntry::name).chain(observed.iter().map(|volume| volume.name.as_str()));
    let allocations = volumes.filter_map(|volume| allocation(prefix, volume)).filter(|(allocated, _)| *allocated == name.as_ref());
    let numbers = allocations.filter_map(|(_, number)| number.parse::<usize>().ok()).collect::<BTreeSet<_>>();
    match (0..).zip(numbers).take_while(|(next, number)| next == number).count() {
        0 => format!("{prefix}{name}"),
        next => format!("{prefix}{name}.{next}"),
    }
}

fn matches(project: &Project, volume: &bollard::models::Volume, directory: Option<&Path>) -> bool {
    let is_mounted = directory.map(volumes::directory).transpose().is_ok_and(|driver| project.owns_volume(volume, driver.as_ref()));
    let label = |key| project.namespace.value(Some(&volume.labels), key);
    let is_allocated = directory.and_then(Path::file_name) == request(project, &volume.name).map(|request| OsString::from(request.to_string())).as_deref();
    is_allocated && label(Label::Name) == Some(volume.name.as_str()) && label(Label::Folder) == project.folder.as_deref() && is_mounted
}

// --- [MOUNTS]

impl Snapshot {
    pub(crate) fn mounted(&self, storage: &Storage, on: &Name) -> Result<(Origin, &Mount), DeploymentError> {
        match storage {
            Storage::Disk(disk) => self.mounted_disk(&disk.into(), Some(on)).map(|(object, MountedDisk { mount, .. })| (Origin::disk(object, mount), mount)),
            Storage::Filesystem(filesystem) => self.shared_mount(filesystem, on).map(|mount| (Origin::Shared, mount)),
        }
    }

    pub(crate) fn directory(&self, volume: VolumeEntry<'_>, on: &Name) -> Option<Result<Directory, DeploymentError>> {
        let (storage, id) = volume.directory()?;
        Some(self.mounted(storage, on).map(|(_, mount)| Directory { owner: volume.owner(), mount: mount.clone(), id }))
    }

    pub(crate) fn reaches(&self, volume: &StoredVolume, on: &Name) -> bool { volume.shared_filesystem().is_none_or(|filesystem| self.is_mounted(filesystem, on)) }
}

impl VolumeSource {
    pub(crate) async fn lend<T>(&self, docker: &ProjectClient, work: impl AsyncFnOnce(volumes::MountedVolume<'_>) -> Result<T, DockerError>) -> Result<T, DockerError> {
        let volume = docker.volume(&self.volume).await?.ok_or_else(|| DockerError::missing(&self.volume))?;
        docker.with_volume(&volume, self.subpath.as_deref(), work).await
    }
}

pub(crate) fn source(project: &Project, volumes: &Volumes, id: &Id<{ Kind::Volume }>) -> VolumeSource {
    volumes.declared(id).map_or_else(|| VolumeSource::whole(name(project, volumes, id)), StoredVolume::source)
}

pub(crate) fn mounts(project: &Project, volumes: &Volumes, paths: &BTreeMap<MountPath, Id<{ Kind::Volume }>>) -> Vec<bollard::models::Mount> {
    paths.iter().map(|(target, volume)| source(project, volumes, volume).mount(target.to_string())).collect()
}

pub(crate) async fn filesystem(docker: &Docker, volume: &bollard::models::Volume) -> Result<facts::storage::Filesystem, DeploymentError> {
    let path = device(volume).unwrap_or_else(|| Path::new(&volume.mountpoint));
    Ok(facts::storage::Filesystem::observe(&docker.host().machine.root(), path).await?)
}

pub(crate) fn overlaps(paths: &[PathBuf], source: &Path) -> bool {
    let is_indirect = source.components().any(|part| part == Component::ParentDir);
    source.is_absolute() && paths.iter().any(|path| is_indirect || path.starts_with(source) || source.starts_with(path))
}

impl Inventory {
    pub(crate) fn volume(&self, name: &str) -> Option<&bollard::models::Volume> { self.volumes.iter().find(|volume| volume.name == name) }

    pub(crate) fn sharing(&self, name: &str, paths: &[PathBuf]) -> impl Iterator<Item = &bollard::models::Volume> {
        self.volumes.iter().filter(move |volume| volume.name != name && device(volume).is_some_and(|source| overlaps(paths, source)))
    }
}

fn device(volume: &bollard::models::Volume) -> Option<&Path> { volume.options.get("device").map(Path::new) }

// --- [RECONCILIATION]

pub(crate) fn permissions<M>(Volume { id, owner, mode, .. }: &Volume<M>) -> Result<Permissions, DeploymentError> {
    let numbered = |stated: &FileOwner| {
        let (user, group) = stated.as_ref().split_once(':').unwrap_or((stated.as_ref(), "0"));
        let numbers = user.parse::<u32>().ok().zip(group.parse::<u32>().ok());
        let named = || {
            let reason =
                format!("gives its root directory to `{stated}`, and a name means another number in each image and on each machine. State the number, which `docker run --rm <image> id` prints");
            refused(&id.into(), reason)
        };
        numbers.and_then(|(user, group)| format!("{user}:{group}").parse::<Owner>().ok()).ok_or_else(named)
    };
    Ok(Permissions { owner: owner.as_ref().map(numbered).transpose()?, mode: mode.map(FileMode::bits) })
}

pub(crate) fn change<M: Located + Clone>(volume: &Volume<M>) -> Desired<Infrastructure> {
    let on = if volume.shared_filesystem().is_some() { Assignment::default() } else { volume.on.places() };
    let declared = Volume { size: volume.size.filter(|_| on.clusters().next().is_some()), options: ResourceOptions::default(), on: (), ..volume.clone() };
    Desired::recorded((&volume.id).into(), work::storage::Volume { on, declared }.into()).needing(volume.disk().map(|disk| Address::from(disk).child(Segment::Filesystem)))
}

pub(crate) fn require_in_place<M: Clone>(volumes: &Volumes, volume: &Volume<M>, target: Option<ComputeTarget>) -> Result<(), DeploymentError> {
    let volume = &*volumes.in_place(volume);
    let targets = target.into_iter().collect::<BTreeSet<_>>();
    let is_elsewhere = |recorded: &VolumeEntry<'_>| recorded.storage() != volume.storage.as_ref() || volume.storage.is_none() && recorded.on != targets;
    let moved = volumes.at(&(&volume.id).into()).filter(is_elsewhere);
    DeploymentError::retained(moved.map(|recorded| format!("volume {} holds {recorded}. Moving it to other storage requires a volume transfer", recorded.name())))
}

impl Claim {
    async fn record_volume(&self, id: &Id<{ Kind::Volume }>, opened: StoredVolume) -> Result<(), DeploymentError> {
        let owner = Address::from(id);
        let archive = opened.archive.clone().filter(|archive| **archive != owner);
        let recording = self.try_update(|next| {
            let rival = next.archive_owners.iter().find(|(other, original)| **other != owner && archive.as_ref() == Some(*original));
            DeploymentError::retained(rival.map(|(other, original)| format!("{other} already holds the archives of {original}")))?;
            next.archive_owners.remove(&owner);
            next.archive_owners.extend(archive.map(|original| (owner, original)));
            next.volumes.stored.insert(id.clone().into(), opened);
            Ok(())
        });
        recording.await
    }
}
