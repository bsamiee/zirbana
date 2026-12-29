use core::iter::once;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bollard::models::{Mount, MountType, MountVolumeOptions};
use itertools::Itertools;
use serde::Serialize;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::volume::{MountPath, Volume};
use zirbana_accounts::Owner;
use zirbana_docker::{Docker, Label, Project, projects::Observation, same_volume};
use zirbana_machine::Machine;

use crate::changes::{DesiredAction, DesiredChange, resource_settings};
use crate::continuity::data::archived_owner;
use crate::record::{Backing, MountPoint, MountedDisk, Replica, Retained, Volumes, created};
use crate::state::{Claim, Snapshot};
use crate::storage::{filesystems::volume_mount, refused};
use crate::{DeploymentError, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod directories;
pub(crate) mod local;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) enum Host<'host> {
    Local(&'host Path),
    Remote { name: &'host Name, machine: &'host Machine, request: Uuid },
}

enum Storage<'host> {
    Local(&'host local::Catalog),
    Disk { reserved: &'host BTreeSet<&'host str>, root: &'host Path, request: Uuid },
}

enum Allocation {
    Number(usize),
    Directory(Uuid),
}

impl Allocation {
    fn parse<'name>(prefix: &str, native: &'name str) -> Option<(&'name str, Self)> {
        let relative = native.strip_prefix(prefix)?;
        let Some((name, suffix)) = relative.split_once('.') else { return Some((relative, Self::Number(0))) };
        let allocation = suffix.parse::<Uuid>().map(Self::Directory).or_else(|_| suffix.parse::<NonZero<usize>>().map(|index| Self::Number(index.get()))).ok()?;
        Some((name, allocation))
    }
}

struct Selection<'observed> {
    original: Address,
    native: String,
    observed: Option<&'observed bollard::models::Volume>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MOUNTS]

fn prefix(project: &Project) -> String { project.container_name(format_args!("{}.", Kind::Volume)) }

pub(crate) fn name(project: &Project, volumes: &Volumes, id: &Id<{ Kind::Volume }>) -> String {
    volumes.of(&id.into()).next().map_or_else(|| available(&prefix(project), id.name(), volumes, &[]), |(_, held)| held.volume.clone())
}

fn available(prefix: &str, name: &Name, volumes: &Volumes, observed: &[bollard::models::Volume]) -> String {
    let names = volumes.0.values().map(|held| &held.volume).chain(observed.iter().map(|held| &held.name));
    let taken = names
        .filter_map(|native| match Allocation::parse(prefix, native)? {
            (former, Allocation::Number(index)) if former == name.as_ref() => Some(index),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    match (0..).zip(taken).take_while(|(candidate, held)| candidate == held).count() {
        0 => format!("{prefix}{name}"),
        next => format!("{prefix}{name}.{next}"),
    }
}

pub(crate) fn mounts(project: &Project, volumes: &Volumes, paths: &BTreeMap<MountPath, Id<{ Kind::Volume }>>) -> Vec<Mount> {
    paths.iter().map(|(target, volume)| mounted(name(project, volumes, volume), target.to_string())).collect()
}

pub(crate) fn mounted(source: String, target: String) -> Mount {
    let options = MountVolumeOptions { no_copy: Some(true), ..MountVolumeOptions::default() };
    Mount { typ: Some(MountType::VOLUME), source: Some(source), target: Some(target), volume_options: Some(options), ..Mount::default() }
}

pub(crate) fn change<M: Serialize>(volume: &Volume<M>, runtime: Address) -> Result<DesiredChange, serde_json::Error> {
    let filesystem = volume.disk.as_ref().map(|disk| Address::from(disk).child(Segment::Filesystem));
    Ok(DesiredChange::new((&volume.id).into(), DesiredAction::Recorded, resource_settings(volume, &["id", "aliases", "protect"])?).needing(once(runtime).chain(filesystem)))
}

// --- [DISCOVERY]

fn directory_matches(project: &Project, native: &str, directory: &Path) -> bool {
    let Some(Owner::Request(held)) = directory.file_name().and_then(|name| Owner::named(directories::DIRECTORY, name.to_str()?)) else { return false };
    match Allocation::parse(&prefix(project), native) {
        Some((_, Allocation::Directory(request))) => held == request,
        Some((_, Allocation::Number(_))) => true,
        None => false,
    }
}

pub(crate) fn matches(project: &Project, native: &str, held: &bollard::models::Volume, path: Option<&Path>) -> bool {
    let label = |key| project.namespace.value(Some(&held.labels), key);
    held.name == native
        && label(Label::Name) == Some(native)
        && label(Label::Folder) == project.folder.as_deref()
        && project.owns_volume(held, path)
        && match path {
            Some(directory) => directory_matches(project, native, directory),
            None => matches!(Allocation::parse(&prefix(project), native), Some((_, Allocation::Number(_)))),
        }
}

fn unchanged(observed: Option<&bollard::models::Volume>, standing: Option<&bollard::models::Volume>) -> Result<(), RecordError> {
    let changed = match (observed, standing) {
        (None, None) => None,
        (Some(before), Some(now)) if same_volume(before, now) => None,
        (Some(held), _) | (None, Some(held)) => Some(format!("volume {} changed during recovery", held.name)),
    };
    RecordError::retained(changed)
}

fn discover<'observed, M>(project: &Project, observed: &'observed Observation, state: &Snapshot, volume: &Volume<M>, storage: &Storage<'_>) -> Result<Selection<'observed>, DeploymentError> {
    let owner = Address::from(&volume.id);
    observed.volumes_complete.ok_or_else(|| refused(&owner, "Docker could not list all volumes for recovery"))?;
    let prefix = prefix(project);
    let names = once(&owner).chain(&volume.options.aliases);
    let mut candidates = observed.volumes.iter().filter_map(|held| {
        let (native, _) = Allocation::parse(&prefix, &held.name)?;
        let name = match storage {
            Storage::Disk { reserved, .. } => (!reserved.contains(held.name.as_str())).then_some(native)?,
            Storage::Local(catalog) => catalog.owner(&held.name).map_or(native, AsRef::as_ref),
        };
        let address = names.clone().find(|address| matches!(address.segments(), [Segment::Volume(former)] if former.as_ref() == name))?;
        state.volumes.owner(&held.name).is_none().then(|| (address, held, held.options.get("device").map(Path::new)))
    });
    let compatible = candidates.clone().filter(|(_, _, path)| match storage {
        Storage::Local(_) => path.is_none(),
        Storage::Disk { root, .. } => path.and_then(Path::parent) == Some(*root),
    });
    match compatible.at_most_one().map_err(|_| refused(&owner, "more than one surviving volume matches its name and aliases"))? {
        Some((address, held, path)) => {
            matches(project, &held.name, held, path).ok_or_else(|| refused(&owner, format!("the owner or storage of surviving volume {} differs", held.name)))?;
            let original = state.archive_owners.get(&owner).or_else(|| (!state.archive_owners.values().any(|claimed| claimed == address)).then_some(address)).unwrap_or(&owner).clone();
            Ok(Selection { original, native: held.name.clone(), observed: Some(held) })
        }
        None if let Some((_, held, _)) = candidates.next() => Err(refused(&owner, format!("surviving volume {} uses different storage", held.name))),
        None => {
            let name = volume.id.name();
            let native = match storage {
                Storage::Disk { request, .. } => format!("{prefix}{name}.{}", request.simple()),
                Storage::Local(_) => available(&prefix, name, &state.volumes, &observed.volumes),
            };
            Ok(Selection { original: archived_owner(state, &owner), native, observed: None })
        }
    }
}

// --- [RECONCILIATION]

async fn retain(
    project: &Project,
    docker: &Docker,
    native: String,
    standing: Option<bollard::models::Volume>,
    directory: Option<(Backing, PathBuf)>,
    owner: &Address,
) -> Result<Retained, DeploymentError> {
    let (backing, path) = directory.unzip();
    let standing = match standing {
        Some(held) => held,
        None => docker.named_volume(project, native.clone(), &native, path.as_deref()).await?,
    };
    matches(project, &native, &standing, path.as_deref()).ok_or_else(|| refused(owner, format!("volume {native} has different ownership or mount settings")))?;
    Ok(Retained { volume: native, created: created(&standing), backing, .. })
}

pub(crate) async fn ensure<M>(claim: &Claim, project: &Project, docker: &Docker, observed: &Observation, volume: &Volume<M>, host: Host<'_>) -> Result<(), DeploymentError> {
    let state = claim.state();
    let retained = match (&volume.disk, host) {
        (Some(id), Host::Remote { name, machine, request }) => {
            let (disk, mount) = volume_mount(&state, id, name)?;
            MountedDisk { machine, disk: &disk, mount: &mount }.open_volume(&state, project, docker, observed, volume, request).await?
        }
        (Some(_), Host::Local(_)) => return Err(DeploymentError::Unplanned { name: volume.id.name().clone() }),
        (None, host) => local::open(host, &state, project, docker, observed, volume).await?,
    };
    let machine = match host {
        Host::Remote { name, .. } => Some(name.clone()),
        Host::Local(_) => None,
    };
    let point = MountPoint { replica: Replica { owner: Address::from(&volume.id), machine, number: None }, path: "/".into() };
    claim
        .update(|next| {
            let owner = &point.replica.owner;
            next.volumes.require_exclusive(owner, &retained.volume, retained.backing.as_ref())?;
            match retained.archive().filter(|&source| source != &volume.id) {
                None => next.archive_owners.remove(owner),
                Some(source) => {
                    let name = Address::from(source);
                    let other = next.archive_owners.iter().find(|&(current, original)| current != owner && *original == name);
                    RecordError::retained(other.map(|(current, _)| format!("{current} already holds the archives of {name}")))?;
                    next.archive_owners.insert(owner.clone(), name)
                }
            };
            next.volumes.0.retain(|earlier, _| earlier.replica.owner != *owner);
            next.volumes.0.insert(point, retained);
            Ok(())
        })
        .await
}
