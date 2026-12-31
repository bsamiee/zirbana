use core::{borrow::Borrow, fmt, iter, mem};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{Mount, MountType, MountVolumeOptions, Volume};
use futures::future::{OptionFuture, join_all};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, FormerAddress, Id, Kind};
use zirbana::volume::Storage;
use zirbana_docker::{Docker, DockerError, Project, projects::Observation};
use zirbana_state::StateFailure;
use zirbana_volumes::VersionId;

use super::Claim;
use super::release::Replica;
use super::work::{Infrastructure, stored};
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [KEYS]

#[stored(PartialOrd, Ord, schemars::JsonSchema)]
pub struct MountPoint {
    pub replica: Replica,
    pub path: String,
}

impl fmt::Display for MountPoint {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "`{}` of {}", self.path, self.replica) }
}

#[stored(PartialOrd, Ord, schemars::JsonSchema, derive_more::Display, derive_more::From, strum::EnumTryAs)]
pub enum VolumeKey {
    Image(MountPoint),
    Declared(Id<{ Kind::Volume }>),
}

impl From<&VolumeKey> for Address {
    fn from(key: &VolumeKey) -> Self {
        match key {
            VolumeKey::Image(point) => point.replica.owner.clone(),
            VolumeKey::Declared(id) => id.into(),
        }
    }
}

// --- [PLACES]

#[stored(schemars::JsonSchema)]
pub struct StoredVolume {
    pub volume: String,
    pub archive: Option<FormerAddress> = None,
    pub place: Place,
    pub on: BTreeSet<ComputeTarget> = BTreeSet::new(),
}

#[stored(schemars::JsonSchema)]
#[schemars(rename = "VolumePlace")]
pub enum Place {
    Docker {
        #[schemars(with = "Option<String>")]
        created: Option<Timestamp>,
    },
    Claim {
        uid: String,
    },
    Directory {
        storage: Storage,
        id: Uuid,
        layout: Layout,
    },
}

#[stored(Copy, schemars::JsonSchema)]
#[schemars(rename = "VolumeLayout")]
pub enum Layout {
    Files { folder: Uuid, several: bool },
    Versions { published: Option<Published> },
}

#[stored(Copy, schemars::JsonSchema)]
pub struct Published {
    pub version: VersionId,
    pub folder: Uuid,
}

impl StoredVolume {
    pub const fn in_docker(volume: String, created: Option<Timestamp>) -> Self { Self { volume, place: Place::Docker { created }, .. } }

    pub fn source(&self) -> VolumeSource {
        let has_versions = matches!(self.layout(), Some(Layout::Versions { .. }));
        let folder = self.folder().or_else(|| has_versions.then(Uuid::nil));
        VolumeSource { volume: self.volume.clone(), subpath: folder.map(|folder| zirbana_volumes::subpath(folder).display().to_string()), read_only: has_versions }
    }

    fn at(&self, path: String) -> Mount { Mount { typ: Some(MountType::VOLUME), source: Some(self.volume.clone()), target: Some(path), ..Mount::default() } }

    // --- [STORAGE]

    pub(crate) const fn is_local(&self) -> bool { matches!(self.place, Place::Docker { .. }) }

    pub(crate) const fn created(&self) -> Option<Timestamp> { if let Place::Docker { created } = self.place { created } else { None } }

    pub(crate) const fn directory(&self) -> Option<(&Storage, Uuid)> { if let Place::Directory { storage, id, .. } = &self.place { Some((storage, *id)) } else { None } }

    pub(crate) fn storage(&self) -> Option<&Storage> { self.directory().map(|(storage, _)| storage) }

    pub(crate) fn filesystem(&self) -> Option<Address> {
        self.storage().map(|storage| match storage {
            Storage::Disk(disk) => disk.into(),
            Storage::Filesystem(filesystem) => filesystem.into(),
        })
    }

    pub(crate) fn disk(&self) -> Option<&Id<{ Kind::Disk }>> { self.storage()?.try_as_disk_ref() }

    pub(crate) fn shared_filesystem(&self) -> Option<&Id<{ Kind::SharedFilesystem }>> { self.storage()?.try_as_filesystem_ref() }

    pub(crate) fn claim(&self) -> Option<(&Id<{ Kind::Cluster }>, &str)> {
        let Place::Claim { uid } = &self.place else { return None };
        Some((self.on.iter().find_map(ComputeTarget::try_as_cluster_ref)?, uid))
    }

    // --- [LAYOUT]

    pub(crate) const fn layout(&self) -> Option<Layout> { if let Place::Directory { layout, .. } = self.place { Some(layout) } else { None } }

    pub(crate) fn folder(&self) -> Option<Uuid> {
        match self.layout()? {
            Layout::Files { folder, .. } => Some(folder),
            Layout::Versions { published } => published.map(|published| published.folder),
        }
    }

    pub(crate) const fn published(&self) -> Option<Published> { if let Some(Layout::Versions { published }) = self.layout() { published } else { None } }

    pub(crate) const fn awaits_version(&self) -> bool { matches!(self.layout(), Some(Layout::Versions { published: None })) }

    pub(crate) const fn publish(&mut self, version: Option<Published>) {
        if let Place::Directory { layout: Layout::Versions { published }, .. } = &mut self.place {
            *published = version;
        }
    }

    // --- [MOUNTS]

    pub(crate) const fn takes_several(&self) -> bool { matches!(self.layout(), Some(Layout::Files { several: true, .. } | Layout::Versions { .. })) }

    pub(crate) fn join(&mut self, on: ComputeTarget) {
        if !self.takes_several() {
            self.on.clear();
        }
        self.on.insert(on);
    }

    pub(crate) fn leave(&mut self, machine: &Name) {
        if self.shared_filesystem().is_some() {
            self.on.retain(|on| on.try_as_machine_ref().is_none_or(|on| on.name() != machine));
        }
    }

    pub(crate) fn mounted_on(mut self, machine: Id<{ Kind::Machine }>, volume: &Volume) -> Option<Self> {
        self.volume.clone_from(&volume.name);
        self.join(machine.into());
        match self.place {
            Place::Docker { .. } => Some(Self { place: Place::Docker { created: Some(created(volume)?) }, ..self }),
            Place::Claim { .. } => None,
            Place::Directory { .. } => Some(self),
        }
    }
}

#[stored(schemars::JsonSchema)]
pub struct VolumeSource {
    pub volume: String,
    pub subpath: Option<String> = None,
    pub read_only: bool = false,
}

impl VolumeSource {
    pub(crate) const fn whole(volume: String) -> Self { Self { volume, subpath: None, read_only: false } }

    pub(crate) fn mount(self, target: String) -> Mount {
        let Self { volume, subpath, read_only } = self;
        let options = MountVolumeOptions { no_copy: Some(true), subpath, ..MountVolumeOptions::default() };
        Mount { typ: Some(MountType::VOLUME), source: Some(volume), target: Some(target), read_only: read_only.then_some(true), volume_options: Some(options), ..Mount::default() }
    }
}

impl fmt::Display for VolumeSource {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.volume)?;
        self.subpath.iter().try_for_each(|subpath| write!(out, "/{subpath}"))
    }
}

// --- [MOVES]

#[stored(schemars::JsonSchema)]
pub struct Move {
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub beside: StoredVolume,
    pub stage: MoveStage,
}

#[stored(Copy, schemars::JsonSchema)]
#[schemars(rename = "VolumeMoveStage")]
pub enum MoveStage {
    Copying,
    Following,
    Moved {
        #[schemars(with = "String")]
        at: Timestamp,
    },
}

impl fmt::Display for Move {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        const OPEN: &str = "`zirbana volume move` with `--apply` finishes that, and with `--withdraw --apply` takes it back";
        let beside = self.beside.storage().into_iter().format("");
        match self.stage {
            MoveStage::Copying => write!(out, "moves to {beside} since {}. {OPEN}", self.since),
            MoveStage::Following => write!(out, "moves from {beside} since {}. {OPEN}", self.since),
            MoveStage::Moved { at } => write!(out, "moved from {beside} at {at}, and its versions are still there as well. `zirbana volume move` with `--forget --apply` deletes them"),
        }
    }
}

// --- [ENTRIES]

#[derive(Debug, Clone, Copy, derive_more::Deref, derive_more::From)]
pub(crate) struct VolumeEntry<'state> {
    pub key: &'state VolumeKey,
    #[deref]
    pub stored: &'state StoredVolume,
}

impl<'state> VolumeEntry<'state> {
    pub(crate) fn owner(self) -> Address { self.key.into() }

    pub(crate) const fn id(self) -> Option<&'state Id<{ Kind::Volume }>> { self.key.try_as_declared_ref() }

    pub(crate) const fn name(self) -> &'state str { self.stored.volume.as_str() }

    pub(crate) fn is_selected(self, address: &Address) -> bool {
        match self.key {
            VolumeKey::Image(point) => point.replica.selected(address),
            VolumeKey::Declared(id) => Address::from(id) == *address,
        }
    }

    // --- [MOUNTS]

    pub(crate) fn machines(self) -> impl Iterator<Item = &'state Name> {
        let own = self.key.try_as_image_ref().and_then(|point| point.replica.target.as_ref());
        own.into_iter().chain(&self.stored.on).filter_map(ComputeTarget::try_as_machine_ref).map(Id::name)
    }

    pub(crate) fn machine(self) -> Option<&'state Name> { self.machines().next().filter(|_| !self.takes_several()) }

    pub(crate) fn host(self) -> Option<&'state Name> { self.machine().filter(|_| self.shared_filesystem().is_none()) }

    pub(crate) fn local_machine(self) -> Option<&'state Name> { self.machine().filter(|_| self.is_local()) }

    // --- [LOSS]

    pub(crate) fn refusal(self, observed: Option<&Volume>) -> Option<String> {
        let name = self.name();
        Loss::of(self.created(), observed).map(|loss| match loss {
            Loss::Gone => format!("retained volume {name} is missing, which held {self}"),
            Loss::Remade { made: Some(made), expected } => format!("retained volume {name} was created at {made}, expected {expected}, so it is not the one that held {self}"),
            Loss::Remade { made: None, expected } => format!("retained volume {name} held {self}, and has no creation timestamp to match {expected}"),
        })
    }

    pub(crate) fn lost(self, observed: &Observation) -> Option<String> {
        let current = observed.volumes.iter().find(|volume| volume.name == self.name());
        self.refusal(current).filter(|_| current.is_some() || observed.volumes_complete)
    }
}

impl fmt::Display for VolumeEntry<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.key)?;
        iter::zip(&self.stored.on, iter::once(" on ").chain(iter::repeat(", "))).try_for_each(|(target, lead)| write!(out, "{lead}{target}"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loss {
    Gone,
    Remade { made: Option<Timestamp>, expected: Timestamp },
}

impl Loss {
    pub fn of(expected: Option<Timestamp>, observed: Option<&Volume>) -> Option<Self> {
        let expected = expected?;
        match observed.map(created) {
            None => Some(Self::Gone),
            Some(made) => (made != Some(expected)).then_some(Self::Remade { made, expected }),
        }
    }
}

// --- [VOLUMES]

#[stored(Default, schemars::JsonSchema)]
pub struct Volumes {
    #[schemars(with = "Vec<(VolumeKey, StoredVolume)>")]
    #[serde_as(as = "Vec<(_, _)>")]
    pub stored: BTreeMap<VolumeKey, StoredVolume> = BTreeMap::new(),
    #[schemars(with = "Vec<(VolumeKey, Move)>")]
    #[serde_as(as = "Vec<(_, _)>")]
    pub moves: BTreeMap<VolumeKey, Move> = BTreeMap::new(),
}

impl<'state> FromIterator<VolumeEntry<'state>> for Volumes {
    fn from_iter<T: IntoIterator<Item = VolumeEntry<'state>>>(entries: T) -> Self {
        Self { stored: entries.into_iter().map(|VolumeEntry { key, stored }| (key.clone(), stored.clone())).collect(), ..Self::default() }
    }
}

impl Volumes {
    pub const fn is_empty(&self) -> bool { self.stored.is_empty() && self.moves.is_empty() }

    pub(crate) fn iter(&self) -> impl Iterator<Item = VolumeEntry<'_>> { self.stored.iter().map(VolumeEntry::from) }

    pub(crate) fn places(&self) -> impl Iterator<Item = VolumeEntry<'_>> { self.iter().chain(self.moves.iter().map(|(key, moving)| VolumeEntry { key, stored: &moving.beside })) }

    fn images(&self) -> impl Iterator<Item = (&MountPoint, VolumeEntry<'_>)> { self.iter().filter_map(|volume| Some((volume.key.try_as_image_ref()?, volume))) }

    // --- [LOOKUPS]

    pub fn declared(&self, id: &Id<{ Kind::Volume }>) -> Option<&StoredVolume> { self.stored.get(&VolumeKey::Declared(id.clone())) }

    pub(crate) fn at(&self, address: &Address) -> Option<VolumeEntry<'_>> { self.stored.get_key_value(&VolumeKey::Declared(Id::try_from(address).ok()?)).map(VolumeEntry::from) }

    pub(crate) fn find(&self, name: &str) -> Option<VolumeEntry<'_>> { self.places().find(|volume| volume.name() == name) }

    pub(crate) fn mounted_by(&self, owner: impl Borrow<Address>) -> impl Iterator<Item = (&MountPoint, VolumeEntry<'_>)> {
        self.images().filter(move |(point, _)| point.replica.owner == *owner.borrow())
    }

    pub(crate) fn selected<'state>(&'state self, address: &Address) -> impl Iterator<Item = VolumeEntry<'state>> { self.iter().filter(move |volume| volume.is_selected(address)) }

    pub(crate) fn on<'state>(&'state self, machine: &Name) -> impl Iterator<Item = VolumeEntry<'state>> { self.places().filter(move |volume| volume.machines().any(|on| on == machine)) }

    pub(crate) fn stored_on<'state>(&'state self, machine: &Name) -> impl Iterator<Item = VolumeEntry<'state>> { self.iter().filter(move |volume| volume.host() == Some(machine)) }

    pub(crate) fn local_to<'state>(&'state self, machine: &Name) -> impl Iterator<Item = VolumeEntry<'state>> { self.iter().filter(move |volume| volume.local_machine() == Some(machine)) }

    pub(crate) fn owners_on(&self, machine: &Name) -> BTreeSet<Address> { self.local_to(machine).map(VolumeEntry::owner).collect() }

    // --- [CHANGES]

    pub(crate) fn require_exclusive(&self) -> Result<(), StateFailure> {
        let volumes = self.iter().map(|volume| (Either::Left(volume.name()), volume.owner()));
        let directories = self.iter().filter_map(|volume| Some((Either::Right((volume.filesystem()?, volume.directory()?.1)), volume.owner())));
        let owners = volumes.chain(directories).into_grouping_map().collect::<BTreeSet<_>>();
        let shared = owners.into_iter().filter(|(_, owners)| owners.len() > 1).min();
        shared.map_or(Ok(()), |(place, owners)| {
            let place = place.either(|name| format!("volume {name}"), |(filesystem, directory)| format!("directory {directory} on {filesystem}"));
            Err(StateFailure::conflict(&owners.iter().format(" and "), format_args!("would keep their data in one {place}")))
        })
    }

    pub(crate) fn adopt<'other>(&mut self, volumes: impl IntoIterator<Item = VolumeEntry<'other>>) {
        volumes.into_iter().for_each(|VolumeEntry { key, stored }| _ = self.stored.entry(key.clone()).or_insert_with(|| stored.clone()));
    }

    pub(crate) fn switch(&mut self, key: &VolumeKey, published: Option<Published>, stage: MoveStage) {
        if let Some((volume, moving)) = self.stored.get_mut(key).zip(self.moves.get_mut(key)) {
            mem::swap(volume, &mut moving.beside);
            volume.publish(published);
            moving.stage = stage;
        }
    }

    pub(crate) fn retain(&mut self, is_kept: impl Fn(VolumeEntry<'_>) -> bool) { self.stored.retain(|key, stored| is_kept(VolumeEntry { key, stored })); }

    pub(crate) fn lose(&mut self, machine: &Name) {
        self.retain(|volume| volume.local_machine() != Some(machine));
        self.leave(machine);
    }

    pub(crate) fn leave(&mut self, machine: &Name) {
        let moving = self.moves.values_mut().map(|moving| &mut moving.beside);
        self.stored.values_mut().chain(moving).for_each(|volume| volume.leave(machine));
    }

    // --- [IMAGES]

    pub(crate) fn mount(&mut self, project: &Project, replica: &Replica, paths: impl IntoIterator<Item = String>) -> Vec<Mount> {
        let mounted = paths.into_iter().map(|path| {
            let point = MountPoint { replica: replica.clone(), path: path.clone() };
            self.stored.entry(point.into()).or_insert_with(|| StoredVolume::in_docker(project.container_name(Uuid::new_v4().simple()), None)).at(path)
        });
        mounted.collect()
    }

    pub(crate) fn mounted(&self, replica: &Replica, path: &str) -> Option<Mount> {
        let (_, volume) = self.images().find(|(point, _)| point.replica == *replica && point.path == path)?;
        Some(volume.at(path.to_owned()))
    }

    pub(crate) fn stranded<'state>(&'state self, placed: &'state BTreeSet<Replica>, runs: impl Fn(&Replica) -> bool) -> impl Iterator<Item = (&'state Address, String)> {
        let is_empty = |replica: &&Replica| !self.images().any(|(point, _)| point.replica == **replica);
        let running = self.images().filter(move |(MountPoint { replica, .. }, _)| !placed.contains(replica) && runs(replica));
        running.unique_by(|(point, _)| &point.replica.owner).filter_map(move |(point, volume)| {
            let owner = &point.replica.owner;
            let to = placed.iter().filter(|replica| replica.owner == *owner).find(is_empty)?.target.as_ref()?;
            Some((owner, format!("volume {} holds {point}. Moving it to {to} requires a volume transfer", volume.name())))
        })
    }
}

zirbana::Rewrite! { Infrastructure: VersionId }

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn created(volume: &Volume) -> Option<Timestamp> { volume.created_at.as_deref()?.parse().ok() }

pub(crate) async fn stamp(claim: &Claim, docker: &Docker, machine: Option<&Name>) -> Result<(), DeploymentError> {
    let state = claim.state();
    let unseen = state.volumes.images().filter(|(point, volume)| volume.created().is_none() && volume.machine() == machine && claim.writes(&point.replica.owner));
    let reading = unseen.map(async |(_, volume)| Ok::<_, DockerError>((volume.key, docker.volume(volume.name()).await?.as_ref().and_then(created))));
    let made = join_all(reading).await.into_iter().filter_map_ok(|(key, made)| Some((key, made?))).collect::<Result<Vec<_>, _>>()?;
    let stamping = (!made.is_empty())
        .then(|| claim.update(|next| made.into_iter().for_each(|(key, made)| next.volumes.stored.get_mut(key).into_iter().for_each(|volume| volume.place = Place::Docker { created: Some(made) }))));
    OptionFuture::from(stamping).await.transpose()?;
    Ok(())
}
