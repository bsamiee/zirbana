use core::{borrow::Borrow, fmt, iter, mem};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{Mount, MountType, MountVolumeOptions, Volume};
use futures::future::{OptionFuture, join_all};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, FormerAddress, Id, Kind, Segment};
use zirbana::volume::Storage;
use zirbana_docker::{Docker, DockerError, Project, projects::Observation};
use zirbana_state::StateFailure;
use zirbana_volumes::VersionId;

use super::Claim;
use super::release::Replica;
use super::work::Rewrite;
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ANONYMOUS_VOLUMES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(deny_unknown_fields)]
pub struct MountPoint {
    pub replica: Replica,
    pub path: String,
}

impl fmt::Display for MountPoint {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "`{}` of {}", self.path, self.replica) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(deny_unknown_fields)]
pub struct AnonymousVolume {
    pub volume: String,
    #[schemars(with = "Option<String>")]
    pub created: Option<Timestamp>,
}

impl AnonymousVolume {
    fn at(&self, path: String) -> Mount { Mount { typ: Some(MountType::VOLUME), source: Some(self.volume.clone()), target: Some(path), ..Mount::default() } }
}

// --- [NAMED_VOLUMES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(deny_unknown_fields)]
pub struct NamedVolume {
    pub volume: String,
    pub archive: Option<FormerAddress>,
    pub storage: NamedStorage,
}

impl NamedVolume {
    #[must_use]
    pub fn source(&self) -> VolumeSource {
        let (folder, read_only) = match &self.storage {
            NamedStorage::Disk { folder, .. } | NamedStorage::Shared { mounts: Mounts::Single { folder, .. } | Mounts::Several { folder, .. }, .. } => (Some(*folder), false),
            NamedStorage::Shared { mounts: Mounts::Versions { published, .. }, .. } => (Some(published.map_or(Uuid::nil(), |published| published.folder)), true),
            NamedStorage::Machine { .. } | NamedStorage::Cluster { .. } => (None, false),
        };
        let subpath = folder.map(|folder| zirbana_volumes::subpath(folder).display().to_string());
        VolumeSource { volume: self.volume.clone(), subpath, read_only }
    }

    pub(crate) const fn awaits_version(&self) -> bool { matches!(&self.storage, NamedStorage::Shared { mounts: Mounts::Versions { published: None, .. }, .. }) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeSource {
    pub volume: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subpath: Option<String>,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub read_only: bool,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum NamedStorage {
    Machine {
        machine: Option<Id<{ Kind::Machine }>>,
        #[schemars(with = "String")]
        created: Timestamp,
    },
    Cluster {
        cluster: Id<{ Kind::Cluster }>,
        uid: String,
    },
    Disk {
        disk: Id<{ Kind::Disk }>,
        directory: Uuid,
        folder: Uuid,
        machine: Id<{ Kind::Machine }>,
    },
    Shared {
        filesystem: Id<{ Kind::SharedFilesystem }>,
        directory: Uuid,
        mounts: Mounts,
    },
}

impl NamedStorage {
    pub(crate) fn matches(&self, declared: Option<&Storage>) -> bool {
        match (self, declared) {
            (Self::Machine { .. } | Self::Cluster { .. }, None) => true,
            (Self::Disk { disk, .. }, Some(Storage::Disk(declared))) => disk == declared,
            (Self::Shared { filesystem, .. }, Some(Storage::Filesystem(declared))) => filesystem == declared,
            (Self::Machine { .. } | Self::Cluster { .. } | Self::Disk { .. } | Self::Shared { .. }, _) => false,
        }
    }

    pub(crate) fn targets(&self) -> BTreeSet<ComputeTarget> {
        match self {
            Self::Machine { machine, .. } => machine.iter().cloned().map(ComputeTarget::from).collect(),
            Self::Cluster { cluster, .. } => BTreeSet::from([cluster.clone().into()]),
            Self::Disk { machine, .. } => BTreeSet::from([machine.clone().into()]),
            Self::Shared { mounts, .. } => mounts.targets().cloned().collect(),
        }
    }

    pub(crate) fn leave(&mut self, machine: &Name) {
        match self {
            Self::Shared { mounts, .. } => mounts.leave(machine),
            Self::Machine { .. } | Self::Cluster { .. } | Self::Disk { .. } => (),
        }
    }

    pub(crate) fn mounted_on(self, machine: Id<{ Kind::Machine }>, volume: &Volume) -> Option<Self> {
        match self {
            Self::Machine { .. } => Some(Self::Machine { machine: Some(machine), created: created(volume)? }),
            Self::Cluster { .. } => None,
            Self::Disk { disk, directory, folder, .. } => Some(Self::Disk { disk, directory, folder, machine }),
            Self::Shared { filesystem, directory, mounts } => Some(Self::Shared { filesystem, directory, mounts: mounts.with(machine.into()) }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Mounts {
    Single { folder: Uuid, target: Option<ComputeTarget> },
    Several { folder: Uuid, targets: BTreeSet<ComputeTarget> },
    Versions { targets: BTreeSet<ComputeTarget>, published: Option<Published> },
}

impl Mounts {
    pub(crate) fn folder(&self) -> Option<Uuid> {
        match self {
            Self::Single { folder, .. } | Self::Several { folder, .. } => Some(*folder),
            Self::Versions { published, .. } => published.map(|published| published.folder),
        }
    }

    fn targets(&self) -> impl Iterator<Item = &ComputeTarget> {
        match self {
            Self::Single { target, .. } => Either::Left(target.iter()),
            Self::Several { targets, .. } | Self::Versions { targets, .. } => Either::Right(targets.iter()),
        }
    }

    fn with(self, target: ComputeTarget) -> Self {
        match self {
            Self::Single { folder, .. } => Self::Single { folder, target: Some(target) },
            Self::Several { folder, targets } => Self::Several { folder, targets: targets.into_iter().chain([target]).collect() },
            Self::Versions { targets, published } => Self::Versions { targets: targets.into_iter().chain([target]).collect(), published },
        }
    }

    pub(crate) fn leave(&mut self, machine: &Name) {
        let has_left = |target: &ComputeTarget| target.try_as_machine_ref().is_some_and(|on| on.name() == machine);
        match self {
            Self::Single { target, .. } => drop(target.take_if(|target| has_left(target))),
            Self::Several { targets, .. } | Self::Versions { targets, .. } => targets.retain(|target| !has_left(target)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(deny_unknown_fields)]
pub struct Published {
    pub version: VersionId,
    pub folder: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Move {
    pub id: Uuid,
    pub to: Id<{ Kind::SharedFilesystem }>,
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub former: Option<NamedVolume>,
    #[schemars(with = "Option<String>")]
    pub ended: Option<Timestamp>,
}

impl fmt::Display for Move {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { to, since, ended, .. } = self;
        match ended {
            None => write!(out, "moves to {to} since {since}. `zirbana volume move` with `--apply` finishes that, and with `--withdraw --apply` takes it back"),
            Some(ended) => write!(out, "moved to {to} at {ended}, and its versions are still on its former filesystem as well. `zirbana volume move` with `--forget --apply` deletes them there"),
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

    pub(crate) const fn is_local(self) -> bool {
        match self {
            Self::Anonymous(..) | Self::Named(_, NamedVolume { storage: NamedStorage::Machine { .. }, .. }) => true,
            Self::Named(_, NamedVolume { storage: NamedStorage::Cluster { .. } | NamedStorage::Disk { .. } | NamedStorage::Shared { .. }, .. }) => false,
        }
    }

    pub(crate) const fn disk(self) -> Option<&'state Id<{ Kind::Disk }>> {
        match self {
            Self::Named(_, NamedVolume { storage: NamedStorage::Disk { disk, .. }, .. }) => Some(disk),
            Self::Anonymous(..) | Self::Named(_, NamedVolume { storage: NamedStorage::Machine { .. } | NamedStorage::Cluster { .. } | NamedStorage::Shared { .. }, .. }) => None,
        }
    }

    pub(crate) const fn shared_filesystem(self) -> Option<&'state Id<{ Kind::SharedFilesystem }>> {
        if let Self::Named(_, NamedVolume { storage: NamedStorage::Shared { filesystem, .. }, .. }) = self { Some(filesystem) } else { None }
    }

    pub(crate) fn directory(self) -> Option<(Address, Uuid)> {
        match &self.named()?.1.storage {
            NamedStorage::Disk { disk, directory, .. } => Some((disk.into(), *directory)),
            NamedStorage::Shared { filesystem, directory, .. } => Some((filesystem.into(), *directory)),
            NamedStorage::Machine { .. } | NamedStorage::Cluster { .. } => None,
        }
    }

    pub(crate) fn filesystem(self) -> Option<Address> { self.directory().map(|(filesystem, _)| filesystem) }

    pub(crate) const fn created(self) -> Option<Timestamp> {
        match self {
            Self::Anonymous(_, volume) => volume.created,
            Self::Named(_, NamedVolume { storage: NamedStorage::Machine { created, .. }, .. }) => Some(*created),
            Self::Named(_, NamedVolume { storage: NamedStorage::Cluster { .. } | NamedStorage::Disk { .. } | NamedStorage::Shared { .. }, .. }) => None,
        }
    }

    // --- [MOUNTS]

    pub(crate) fn machines(self) -> impl Iterator<Item = &'state Name> {
        match self {
            Self::Named(_, NamedVolume { storage: NamedStorage::Shared { mounts, .. }, .. }) => Either::Left(mounts.targets().filter_map(ComputeTarget::try_as_machine_ref).map(Id::name)),
            Self::Anonymous(..) | Self::Named(..) => Either::Right(self.host().into_iter()),
        }
    }

    pub(crate) fn machine(self) -> Option<&'state Name> {
        match self {
            Self::Named(_, NamedVolume { storage: NamedStorage::Shared { mounts: Mounts::Single { target, .. }, .. }, .. }) => target.as_ref()?.try_as_machine_ref().map(Id::name),
            Self::Anonymous(..) | Self::Named(..) => self.host(),
        }
    }

    pub(crate) fn host(self) -> Option<&'state Name> {
        match self {
            Self::Anonymous(point, _) => point.replica.machine(),
            Self::Named(_, volume) => match &volume.storage {
                NamedStorage::Machine { machine, .. } => machine.as_ref().map(Id::name),
                NamedStorage::Disk { machine, .. } => Some(machine.name()),
                NamedStorage::Cluster { .. } | NamedStorage::Shared { .. } => None,
            },
        }
    }

    pub(crate) fn local_machine(self) -> Option<&'state Name> { self.host().filter(|_| self.is_local()) }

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
                iter::zip(volume.storage.targets(), iter::once(" on ").chain(iter::repeat(", "))).try_for_each(|(target, lead)| write!(out, "{lead}{target}"))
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
    #[must_use]
    pub fn of(expected: Option<Timestamp>, observed: Option<&Volume>) -> Option<Self> {
        let expected = expected?;
        match observed.map(created) {
            None => Some(Self::Gone),
            Some(made) => (made != Some(expected)).then_some(Self::Remade { made, expected }),
        }
    }
}

// --- [VOLUMES]

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(default, deny_unknown_fields)]
pub struct Volumes {
    #[schemars(with = "Vec<(MountPoint, AnonymousVolume)>")]
    #[serde_as(as = "Vec<(_, _)>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub anonymous: BTreeMap<MountPoint, AnonymousVolume>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub named: BTreeMap<Id<{ Kind::Volume }>, NamedVolume>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub moves: BTreeMap<Id<{ Kind::Volume }>, Move>,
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
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.anonymous.is_empty() && self.named.is_empty() && self.moves.is_empty() }

    pub(crate) fn iter(&self) -> impl Iterator<Item = VolumeEntry<'_>> { iter::chain(self.anonymous.iter().map(VolumeEntry::from), self.named.iter().map(VolumeEntry::from)) }

    pub(crate) fn with_former(&self) -> impl Iterator<Item = VolumeEntry<'_>> { self.iter().chain(self.moves.iter().filter_map(|(id, moving)| Some(VolumeEntry::Named(id, moving.former.as_ref()?)))) }

    // --- [LOOKUPS]

    pub(crate) fn find(&self, name: &str) -> Option<VolumeEntry<'_>> { self.with_former().find(|volume| volume.name() == name) }

    pub(crate) fn filesystems(&self) -> impl Iterator<Item = (Address, Address)> {
        let targets = self.moves.iter().map(|(id, moving)| (id.into(), (&moving.to).into()));
        self.with_former().filter_map(|volume| Some((volume.owner(), volume.filesystem()?))).chain(targets)
    }

    pub(crate) fn publish(&mut self, volume: &Id<{ Kind::Volume }>, version: Published) {
        if let Some(NamedStorage::Shared { mounts: Mounts::Versions { published, .. }, .. }) = self.named.get_mut(volume).map(|recorded| &mut recorded.storage) {
            *published = Some(version);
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

    pub(crate) fn on<'state>(&'state self, machine: &Name) -> impl Iterator<Item = VolumeEntry<'state>> { self.with_former().filter(move |volume| volume.machines().any(|on| on == machine)) }

    pub(crate) fn stored_on<'state>(&'state self, machine: &Name) -> impl Iterator<Item = VolumeEntry<'state>> { self.iter().filter(move |volume| volume.host() == Some(machine)) }

    pub(crate) fn local_to<'state>(&'state self, machine: &Name) -> impl Iterator<Item = VolumeEntry<'state>> { self.iter().filter(move |volume| volume.local_machine() == Some(machine)) }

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
        let former = self.moves.values_mut().filter_map(|moving| moving.former.as_mut());
        self.named.values_mut().chain(former).for_each(|volume| volume.storage.leave(machine));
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
