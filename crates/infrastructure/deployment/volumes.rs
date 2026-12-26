use core::iter::once;
use std::collections::BTreeMap;
use std::path::Path;

use bollard::models::{Mount, MountType, MountVolumeOptions};
use serde::Serialize;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::volume::{MountPath, Volume};
use zirbana_docker::{Docker, Project, projects::Observation};
use zirbana_machine::Machine;
use zirbana_machine::mounts::Directory;

use crate::changes::{DesiredAction, DesiredChange, resource_settings};
use crate::record::{Backing, MountPoint, Replica, Retained, Volumes, created};
use crate::state::Claim;
use crate::{DeploymentError, RecordError, storage};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn stem(project: &Project, id: &Id<{ Kind::Volume }>) -> String { project.container_name(format_args!("{}.{}", Kind::Volume, id.name())) }

pub(crate) fn name(project: &Project, volumes: &Volumes, id: &Id<{ Kind::Volume }>) -> String {
    let available = || {
        let base = stem(project, id);
        volumes.owner(&base).map_or_else(
            || base.clone(),
            |_| {
                let suffixes = volumes.0.values().filter_map(|held| held.volume.strip_prefix(&base)?.strip_prefix('.')?.parse::<usize>().ok());
                let taken = suffixes.collect::<std::collections::BTreeSet<_>>();
                let next = (1..).zip(taken).take_while(|(candidate, held)| candidate == held).count() + 1;
                format!("{base}.{next}")
            },
        )
    };
    volumes.of(&id.into()).next().map_or_else(available, |(_, held)| held.volume.clone())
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

fn discover<M>(project: &Project, observed: &Observation, known: &Volumes, volume: &Volume<M>) -> Result<Option<(Address, String)>, RecordError> {
    let former = volume.options.aliases.iter().filter_map(|address| Id::<{ Kind::Volume }>::try_from(address).ok());
    let candidates = once(volume.id.clone()).chain(former).map(|id| (Address::from(&id), stem(project, &id))).collect::<BTreeMap<_, _>>();
    let mut found = observed.volumes.iter().filter(|held| project.owns(Some(&held.labels)) && known.owner(&held.name).is_none()).filter_map(|held| {
        let (address, _) = candidates
            .iter()
            .find(|(_, base)| held.name == **base || held.name.strip_prefix(base.as_str()).and_then(|suffix| suffix.strip_prefix('.')).is_some_and(|suffix| suffix.parse::<usize>().is_ok()))?;
        Some((address.clone(), held.name.clone()))
    });
    let original = found.next();
    RecordError::retained(found.next().map(|_| format!("more than one surviving volume matches {} and its aliases", volume.id)))?;
    Ok(original)
}

pub(crate) async fn ensure<M>(claim: &Claim, project: &Project, docker: &Docker, observed: &Observation, volume: &Volume<M>, machine: Option<(&Name, &Machine, Uuid)>) -> Result<(), DeploymentError> {
    let state = claim.state();
    let owner = Address::from(&volume.id);
    let prior = state.volumes.of(&owner).next();
    let discovered = prior.is_none().then(|| discover(project, observed, &state.volumes, volume)).transpose()?.flatten();
    let (original, native) = discovered.unwrap_or_else(|| (owner.clone(), name(project, &state.volumes, &volume.id)));
    let host = machine.map(|(name, ..)| name.clone());
    let moved = prior.is_some_and(|(point, held)| held.backing.as_ref().map(|held| &held.disk) != volume.disk.as_ref() || held.backing.is_none() && point.replica.machine != host);
    RecordError::retained(moved.then(|| format!("moving {owner} to other storage requires a volume transfer")))?;
    let observed_volume = docker.volume(&native).await?;
    let (backing, path) = match (&volume.disk, machine) {
        (Some(disk), Some((_, machine, request))) => {
            let device = observed_volume.as_ref().and_then(|mount| mount.options.get("device"));
            let directory = match prior.and_then(|(_, held)| held.backing.as_ref()) {
                Some(held) => held.directory.clone(),
                None => match device.and_then(|path| Path::new(path).file_name()?.to_str()) {
                    Some(directory) => directory.parse()?,
                    None => Name::try_new(format!("v-{}", request.simple()))?,
                },
            };
            let action = if prior.is_some() || observed_volume.is_some() { Directory::Read } else { Directory::Ensure };
            let (path, _) = storage::volume_directory(&state, machine, disk, &directory, action).await?;
            (Some(Backing { disk: disk.clone(), directory }), Some(path))
        }
        (Some(_), None) => return Err(DeploymentError::Unplanned { name: volume.id.name().clone() }),
        (None, _) => {
            RecordError::retained(prior.and_then(|(point, held)| held.refusal(point, observed_volume.as_ref())))?;
            (None, None)
        }
    };
    let standing = docker.named_volume(project, native.clone(), &native, path.as_deref()).await?;
    let point = MountPoint { replica: Replica { owner, machine: host, number: None }, path: "/".into() };
    let created = created(&standing);
    claim
        .update(|next| {
            let other = next.volumes.owner(&standing.name).filter(|address| **address != point.replica.owner);
            RecordError::retained(other.map(|address| format!("{} is already the volume of {address}", standing.name)))?;
            if original != point.replica.owner {
                next.archive_owners.entry(point.replica.owner.clone()).or_insert(original);
            }
            next.volumes.0.retain(|earlier, _| earlier.replica.owner != point.replica.owner);
            next.volumes.0.insert(point, Retained { volume: standing.name, created, backing });
            Ok(())
        })
        .await
}
