use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use itertools::{Itertools, chain};
use serde::de::IgnoredAny;
use serde_json::json;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana::volume::Storage;
use zirbana_machine::{Machine, MachineError};
use zirbana_volumes::catalog::Listing;
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::{Folders, Permissions, VolumeRefusal, subpath};

use super::Evidence;
use crate::DeploymentError;
use crate::changes::comparison::{Difference, Field, Reading};
use crate::containers::volumes::permissions;
use crate::errors::refused;
use crate::host::each;
use crate::plan::Draft;
use crate::state::Snapshot;
use crate::state::volumes::created;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Draft<'_> {
    pub(super) async fn compare_volumes(&self, state: &Snapshot) -> Vec<Evidence> {
        let held = state.volumes.iter().filter(|volume| self.covers(&volume.owner().into())).collect::<Vec<_>>();
        let places = held.iter().filter_map(|volume| {
            let storage = volume.named()?.1.storage()?;
            let is_reached = |on: &&Name| volume.shared_filesystem().is_none_or(|filesystem| state.is_mounted(filesystem, on));
            let (on, reached) = volume.machines().filter(is_reached).find_map(|on| self.machines.get_key_value(on))?;
            let mounted = match storage {
                Storage::Disk(disk) => state.disk_mount(&disk.into(), on).map(|(_, mount)| mount),
                Storage::Filesystem(filesystem) => state.shared_mount(filesystem, on).cloned(),
            };
            Some((volume.filesystem()?, (reached, mounted)))
        });
        let looked = each(places.unique_by(|(address, _)| address.clone()), self.run.parallel, async |(address, (reached, mounted))| {
            let mount = mounted?;
            let volumes = mount.volumes::<IgnoredAny>(&Machine::from(reached.connection.clone())).await.map_err(|error| DeploymentError::from(error).at(address.clone()))?;
            Ok::<_, DeploymentError>((address, (mount, volumes)))
        });
        let (catalogs, failed): (BTreeMap<_, _>, Vec<_>) = looked.await.into_iter().partition_result();
        let declared = self.placement.iter().flat_map(|placement| &placement.resources.volumes);
        let declared = declared.filter_map(|volume| Some((&volume.id, permissions::declared(volume).ok()?))).collect::<BTreeMap<_, _>>();
        let mounted = held.into_iter().flat_map(|volume| volume.machines().map(move |machine| (volume, machine)));
        let volumes = each(mounted, self.run.parallel, async |(volume, machine)| {
            let (owner, name) = (volume.owner(), volume.name());
            let unread = || refused(&owner, format!("could not read volume {name} on {machine}"));
            let reached = self.machines.get(machine).ok_or_else(unread)?;
            let seen = reached.containers().ok_or_else(unread)?;
            let actual = seen.volumes.iter().find(|volume| volume.name == name);
            let observed = match actual {
                Some(found) => json!(found.name).into(),
                None if seen.volumes_complete => Reading::Absent,
                None => return Err(unread()),
            };
            let presence = Field::compared("volume", [Reading::Unknown, json!(name).into(), observed]);
            let created = Field::of("createdAt", (), volume.created(), actual.and_then(created));
            let ((place, directory), recorded) = (volume.directory().unzip(), volume.named().and_then(|(_, volume)| volume.folder()));
            let looked = place.as_ref().and_then(|place| catalogs.get(place)).zip(directory);
            let current = looked.map(|((mount, volumes), directory)| current(&owner, mount, (directory, recorded), volumes.get(&directory))).transpose()?.flatten();
            let folder = looked.and_then(|_| Field::compared("folder", [Reading::Unknown, recorded.map(|folder| json!(folder)).into(), current.map(|folder| json!(folder)).into()]));
            let root = match looked {
                Some(((mount, _), directory)) => current.map(|current| mount.directory(directory).join(subpath(current))),
                None => actual.filter(|_| place.is_none()).map(|volume| PathBuf::from(&volume.mountpoint)),
            };
            let asked = volume.named().and_then(|(id, _)| declared.get(id)).filter(|asked| **asked != Permissions { .. }).zip(root);
            let compared = asked.map(|(asked, root)| compared(Machine::from(reached.connection.clone()), root, asked));
            let root = OptionFuture::from(compared).await.transpose().map_err(|error| DeploymentError::from(error).at(owner.clone()))?;
            Ok(Difference::of(owner, Some(volume.to_string()), chain!(presence, created, folder, root.into_iter().flatten().flatten())))
        });
        failed.into_iter().map(Err).chain(volumes.await).collect()
    }
}

// --- [FOLDERS]

fn current(owner: &Address, mount: &Mount, (directory, recorded): (Uuid, Option<Uuid>), listing: Option<&Listing<IgnoredAny>>) -> Result<Option<Uuid>, DeploymentError> {
    match listing.map(|listing| &listing.folders) {
        Some(Ok(Folders::Data(folders))) => Ok(Some(folders.current)),
        None | Some(Err(VolumeRefusal::Missing)) => Ok(None),
        Some(Ok(Folders::Versions(folders))) => Ok(folders.versions.values().map(|version| version.folder).find(|folder| Some(*folder) == recorded)),
        Some(Err(VolumeRefusal::Unreadable)) => {
            let lock = mount.directory(directory).join("lock");
            Err(refused(owner, format!("`{}` names no record. All its files are there. Section 03.1 of the README of `zirbana-volumes` says which record to choose", lock.display())))
        }
        Some(Err(refusal)) => Err(refused(owner, refusal.to_string())),
    }
}

// --- [PERMISSIONS]

async fn compared(machine: Machine, root: PathBuf, Permissions { owner, mode }: &Permissions) -> Result<[Option<Field>; 2], MachineError> {
    let printed = machine.root().text([Path::new("stat"), Path::new("--printf=%u:%g %a"), root.as_path()]).await?;
    let (found, permitted) = printed.split_once(' ').unzip();
    let owner = Field::of("owner", owner.as_ref().map(ToString::to_string), (), found);
    let mode = Field::of("mode", mode.map(|mode| format!("{mode:o}")), (), permitted);
    Ok([owner, mode])
}
