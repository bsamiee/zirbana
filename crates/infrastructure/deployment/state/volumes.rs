use core::{borrow::Borrow, fmt, iter, mem};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{Mount, MountType, MountVolumeOptions, Volume};
use futures::future::{OptionFuture, join_all};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, FormerAddress, Id, Kind, Segment};
use zirbana::volume::Storage;
use zirbana_docker::{Docker, DockerError, Project, projects::Observation};
use zirbana_state::StateFailure;
use zirbana_volumes::VersionId;

use super::Claim;
use super::release::Replica;
use super::work::{Infrastructure, stored};
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ANONYMOUS_VOLUMES]

#[stored(PartialOrd, Ord, schemars::JsonSchema)]
pub struct MountPoint {
    pub replica: Replica,
    pub path: String,
}

impl fmt::Display for MountPoint {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "`{}` of {}", self.path, self.replica) }
}

#[stored(schemars::JsonSchema)]
pub struct AnonymousVolume {
    pub volume: String,
    #[schemars(with = "Option<String>")]
    pub created: Option<Timestamp>,
}

impl AnonymousVolume {
    fn at(&self, path: String) -> Mount { Mount { typ: Some(MountType::VOLUME), source: Some(self.volume.clone()), target: Some(path), ..Mount::default() } }
}

// --- [NAMED_VOLUMES]

#[stored(schemars::JsonSchema)]
pub struct NamedVolume {
    pub volume: String,
    pub archive: Option<FormerAddress> = None,
    pub place: Place,
    pub on: BTreeSet<ComputeTarget> = BTreeSet::new(),
}

#[stored(schemars::JsonSchema)]
#[schemars(rename = "VolumePlace")]
pub enum Place {
    Docker {
        #[schemars(with = "String")]
        created: Timestamp,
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

impl NamedVolume {
    pub fn source(&self) -> VolumeSource {
        let has_versions = matches!(self.layout(), Some(Layout::Versions { .. }));
        let folder = self.folder().or_else(|| has_versions.then(Uuid::nil));
        VolumeSource { volume: self.volume.clone(), subpath: folder.map(|folder| zirbana_volumes::subpath(folder).display().to_string()), read_only: has_versions }
    }

    // --- [STORAGE]

    pub(crate) const fn storage(&self) -> Option<&Storage> { if let Place::Directory { storage, .. } = &self.place { Some(storage) } else { None } }

    pub(crate) fn shared(&self) -> Option<(&Id<{ Kind::SharedFilesystem }>, Uuid)> {
        let Place::Directory { storage, id, .. } = &self.place else { return None };
        Some((storage.try_as_filesystem_ref()?, *id))
    }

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
        if self.shared().is_some() {
            self.on.retain(|on| on.try_as_machine_ref().is_none_or(|on| on.name() != machine));
        }
    }

    pub(crate) fn mounted_on(mut self, machine: Id<{ Kind::Machine }>, volume: &Volume) -> Option<Self> {
        self.volume.clone_from(&volume.name);
        self.join(machine.into());
        match self.place {
            Place::Docker { .. } => Some(Self { place: Place::Docker { created: created(volume)? }, ..self }),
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
    pub to: Id<{ Kind::SharedFilesystem }>,
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub beside: NamedVolume,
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
        let Self { to, since, stage, .. } = self;
        match stage {
            MoveStage::Copying | MoveStage::Following => write!(out, "moves to {to} since {since}. `zirbana volume move` with `--apply` finishes that, and with `--withdraw --apply` takes it back"),
            MoveStage::Moved { at } =>
                write!(out, "moved to {to} at {at}, and its versions are still on its former filesystem as well. `zirbana volume move` with `--forget --apply` deletes them there"),
        }
    }
}

// --- [ENTRIES]

#[derive(Debug, Clone, Copy, derive_more::From)]
pub(crate) enum VolumeEntry<'state> {
    Anonymous(&'state MountPoint, &'state AnonymousVolume),
    Named(&'state Id<{ Kind::Volume }>, &'state NamedVolume),
}

impl<'state> VolumeEntry<'state> {
    pub(crate) fn owner(self) -> Address {
        match self {
            Self::Anonymous(point, _) => point.replica.owner.clone(),
            Self::Named(id, _) => id.into(),
        }
    }

    pub(crate) const fn name(self) -> &'state str {
        match self {
            Self::Anonymous(_, AnonymousVolume { volume, .. }) | Self::Named(_, NamedVolume { volume, .. }) => volume.as_str(),
        }
    }

    pub(crate) const fn named(self) -> Option<(&'state Id<{ Kind::Volume }>, &'state NamedVolume)> {
        match self {
            Self::Anonymous(..) => None,
            Self::Named(id, volume) => Some((id, volume)),
        }
    }

    pub(crate) fn is_selected(self, address: &Address) -> bool {
        match self {
            Self::Anonymous(point, _) => point.replica.selected(address),
            Self::Named(id, _) => matches!(address.segments(), [Segment::Volume(name)] if name == id.name()),
        }
    }

    // --- [STORAGE]

    pub(crate) const fn is_local(self) -> bool { matches!(self, Self::Anonymous(..) | Self::Named(_, NamedVolume { place: Place::Docker { .. }, .. })) }

    pub(crate) fn disk(self) -> Option<&'state Id<{ Kind::Disk }>> { self.named()?.1.storage()?.try_as_disk_ref() }

    pub(crate) fn shared(self) -> Option<(&'state Id<{ Kind::SharedFilesystem }>, Uuid)> { self.named()?.1.shared() }

    pub(crate) fn shared_filesystem(self) -> Option<&'state Id<{ Kind::SharedFilesystem }>> { self.shared().map(|(filesystem, _)| filesystem) }

    pub(crate) fn directory(self) -> Option<(Address, Uuid)> {
        let Place::Directory { storage, id, .. } = &self.named()?.1.place else { return None };
        let filesystem = match storage {
            Storage::Disk(disk) => disk.into(),
            Storage::Filesystem(filesystem) => filesystem.into(),
        };
        Some((filesystem, *id))
    }

    pub(crate) fn filesystem(self) -> Option<Address> { self.directory().map(|(filesystem, _)| filesystem) }

    pub(crate) const fn created(self) -> Option<Timestamp> {
        match self {
            Self::Anonymous(_, volume) => volume.created,
            Self::Named(_, NamedVolume { place: Place::Docker { created }, .. }) => Some(*created),
            Self::Named(..) => None,
        }
    }

    // --- [MOUNTS]

    pub(crate) fn machines(self) -> impl Iterator<Item = &'state Name> {
        let on = match self {
            Self::Anonymous(point, _) => Either::Left(point.replica.target.iter()),
            Self::Named(_, volume) => Either::Right(volume.on.iter()),
        };
        on.filter_map(ComputeTarget::try_as_machine_ref).map(Id::name)
    }

    pub(crate) fn machine(self) -> Option<&'state Name> { self.machines().next().filter(|_| self.named().is_none_or(|(_, volume)| !volume.takes_several())) }

    pub(crate) fn host(self) -> Option<&'state Name> { self.machine().filter(|_| self.shared().is_none()) }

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
        match self {
            Self::Anonymous(point, _) => write!(out, "{point}"),
            Self::Named(id, volume) => {
                write!(out, "{id}")?;
                iter::zip(&volume.on, iter::once(" on ").chain(iter::repeat(", "))).try_for_each(|(target, lead)| write!(out, "{lead}{target}"))
            }
        }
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
    #[schemars(with = "Vec<(MountPoint, AnonymousVolume)>")]
    #[serde_as(as = "Vec<(_, _)>")]
    pub anonymous: BTreeMap<MountPoint, AnonymousVolume> = BTreeMap::new(),
    pub named: BTreeMap<Id<{ Kind::Volume }>, NamedVolume> = BTreeMap::new(),
    pub moves: BTreeMap<Id<{ Kind::Volume }>, Move> = BTreeMap::new(),
}

impl<'state> FromIterator<VolumeEntry<'state>> for Volumes {
    fn from_iter<T: IntoIterator<Item = VolumeEntry<'state>>>(entries: T) -> Self {
        let (anonymous, named) = entries.into_iter().partition_map(|entry| match entry {
            VolumeEntry::Anonymous(point, volume) => Either::Left((point.clone(), volume.clone())),
            VolumeEntry::Named(id, volume) => Either::Right((id.clone(), volume.clone())),
        });
        Self { anonymous, named, ..Self::default() }
    }
}

impl Volumes {
    pub const fn is_empty(&self) -> bool { self.anonymous.is_empty() && self.named.is_empty() && self.moves.is_empty() }

    pub(crate) fn iter(&self) -> impl Iterator<Item = VolumeEntry<'_>> { iter::chain(self.anonymous.iter().map(VolumeEntry::from), self.named.iter().map(VolumeEntry::from)) }

    pub(crate) fn places(&self) -> impl Iterator<Item = VolumeEntry<'_>> { self.iter().chain(self.moves.iter().map(|(id, moving)| VolumeEntry::Named(id, &moving.beside))) }

    // --- [LOOKUPS]

    pub(crate) fn find(&self, name: &str) -> Option<VolumeEntry<'_>> { self.places().find(|volume| volume.name() == name) }

    pub(crate) fn filesystems(&self) -> impl Iterator<Item = (Address, Address)> { self.places().filter_map(|volume| Some((volume.owner(), volume.filesystem()?))) }

    pub(crate) fn switch(&mut self, id: &Id<{ Kind::Volume }>, published: Option<Published>, stage: MoveStage) {
        if let Some((volume, moving)) = self.named.get_mut(id).zip(self.moves.get_mut(id)) {
            mem::swap(volume, &mut moving.beside);
            volume.publish(published);
            moving.stage = stage;
        }
    }

    pub(crate) fn unpublished<'mounts>(&self, mounts: impl IntoIterator<Item = &'mounts Id<{ Kind::Volume }>>) -> Option<&'mounts Id<{ Kind::Volume }>> {
        mounts.into_iter().find(|volume| self.named.get(*volume).is_some_and(NamedVolume::awaits_version))
    }

    pub(crate) fn named_at(&self, address: &Address) -> Option<(&Id<{ Kind::Volume }>, &NamedVolume)> {
        match address.segments() {
            [Segment::Volume(name)] => self.named.get_key_value(name),
            _ => None,
        }
    }

    pub(crate) fn mounted_by(&self, owner: impl Borrow<Address>) -> impl Iterator<Item = (&MountPoint, &AnonymousVolume)> {
        self.anonymous.iter().filter(move |(point, _)| point.replica.owner == *owner.borrow())
    }

    pub(crate) fn selected<'state>(&'state self, address: &Address) -> impl Iterator<Item = VolumeEntry<'state>> { self.iter().filter(move |volume| volume.is_selected(address)) }

    pub(crate) fn on<'state>(&'state self, machine: &Name) -> impl Iterator<Item = VolumeEntry<'state>> { self.places().filter(move |volume| volume.machines().any(|on| on == machine)) }

    pub(crate) fn stored_on<'state>(&'state self, machine: &Name) -> impl Iterator<Item = VolumeEntry<'state>> { self.iter().filter(move |volume| volume.host() == Some(machine)) }

    pub(crate) fn local_to<'state>(&'state self, machine: &Name) -> impl Iterator<Item = VolumeEntry<'state>> { self.iter().filter(move |volume| volume.local_machine() == Some(machine)) }

    pub(crate) fn owners_on(&self, machine: &Name) -> BTreeSet<Address> { self.local_to(machine).map(VolumeEntry::owner).collect() }

    // --- [OWNERSHIP]

    pub(crate) fn require_exclusive(&self) -> Result<(), StateFailure> {
        let volumes = self.iter().map(|volume| (Either::Left(volume.name()), volume.owner()));
        let directories = self.iter().filter_map(|volume| Some((Either::Right(volume.directory()?), volume.owner())));
        let owners = volumes.chain(directories).into_grouping_map().collect::<BTreeSet<_>>();
        let shared = owners.into_iter().filter(|(_, owners)| owners.len() > 1).min();
        shared.map_or(Ok(()), |(place, owners)| {
            let place = place.either(|name| format!("volume {name}"), |(filesystem, directory)| format!("directory {directory} on {filesystem}"));
            Err(StateFailure::conflict(&owners.iter().format(" and "), format_args!("would keep their data in one {place}")))
        })
    }

    pub(crate) fn adopt<'other>(&mut self, volumes: impl IntoIterator<Item = VolumeEntry<'other>>) {
        let Self { anonymous, named, .. } = volumes.into_iter().collect();
        self.anonymous = iter::chain(anonymous, mem::take(&mut self.anonymous)).collect();
        self.named = iter::chain(named, mem::take(&mut self.named)).collect();
    }

    // --- [DEPARTURES]

    pub(crate) fn lose(&mut self, machine: &Name) {
        let is_lost = |volume: VolumeEntry<'_>| volume.local_machine() == Some(machine);
        self.anonymous.retain(|point, volume| !is_lost(VolumeEntry::Anonymous(point, volume)));
        self.named.retain(|id, volume| !is_lost(VolumeEntry::Named(id, volume)));
        self.leave(machine);
    }

    pub(crate) fn leave(&mut self, machine: &Name) {
        let moving = self.moves.values_mut().map(|moving| &mut moving.beside);
        self.named.values_mut().chain(moving).for_each(|volume| volume.leave(machine));
    }

    // --- [ANONYMOUS]

    pub(crate) fn mount(&mut self, project: &Project, replica: &Replica, paths: impl IntoIterator<Item = String>) -> Vec<Mount> {
        let mounted = paths.into_iter().map(|path| {
            let point = MountPoint { replica: replica.clone(), path: path.clone() };
            self.anonymous.entry(point).or_insert_with(|| AnonymousVolume { volume: project.container_name(Uuid::new_v4().simple()), created: None }).at(path)
        });
        mounted.collect()
    }

    pub(crate) fn mounted(&self, replica: &Replica, path: &str) -> Option<Mount> {
        let (_, volume) = self.anonymous.iter().find(|(point, _)| point.replica == *replica && point.path == path)?;
        Some(volume.at(path.to_owned()))
    }

    pub(crate) fn stranded<'state>(&'state self, placed: &'state BTreeSet<Replica>, runs: impl Fn(&Replica) -> bool) -> impl Iterator<Item = (&'state Address, String)> {
        let is_empty = |replica: &&Replica| !self.anonymous.keys().any(|point| point.replica == **replica);
        let running = self.anonymous.iter().filter(move |(MountPoint { replica, .. }, _)| !placed.contains(replica) && runs(replica));
        running.unique_by(|(point, _)| &point.replica.owner).filter_map(move |(point, volume)| {
            let owner = &point.replica.owner;
            let to = placed.iter().filter(|replica| replica.owner == *owner).find(is_empty)?.target.as_ref()?;
            Some((owner, format!("volume {} holds {point}. Moving it to {to} requires a volume transfer", volume.volume)))
        })
    }
}

zirbana::Rewrite! { Infrastructure: VersionId }

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn created(volume: &Volume) -> Option<Timestamp> { volume.created_at.as_deref()?.parse().ok() }

pub(crate) async fn stamp(claim: &Claim, docker: &Docker, machine: Option<&Name>) -> Result<(), DeploymentError> {
    let state = claim.state();
    let unseen = state.volumes.anonymous.iter().filter(|(MountPoint { replica, .. }, volume)| volume.created.is_none() && replica.machine() == machine && claim.writes(&replica.owner));
    let reading = unseen.map(async |(point, volume)| Ok::<_, DockerError>((point, docker.volume(&volume.volume).await?.as_ref().and_then(created))));
    let made = join_all(reading).await.into_iter().filter_map_ok(|(point, made)| Some((point, made?))).collect::<Result<Vec<_>, _>>()?;
    let stamping = (!made.is_empty()).then(|| {
        claim.update(|next| {
            made.into_iter().for_each(|(point, made)| next.volumes.anonymous.get_mut(point).into_iter().for_each(|volume| volume.created = Some(made)));
            Ok(())
        })
    });
    OptionFuture::from(stamping).await.unwrap_or(Ok(()))
}
