use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use itertools::{Itertools, chain};
use serde::de::IgnoredAny;
use serde_json::json;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_machine::{Machine, MachineError};
use zirbana_placement::placement::Placement;
use zirbana_volumes::catalog::Listing;
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::{Folders, Permissions, VolumeRefusal, subpath};

use crate::DeploymentError;
use crate::changes::comparison::{Difference, Field, Reading};
use crate::containers::volumes::permissions;
use crate::errors::refused;
use crate::machines::filesystems;
use crate::machines::hosts::Reached;
use crate::plan::Planner;
use crate::plan::inventory::each;
use crate::state::Snapshot;
use crate::state::volumes::{NamedStorage, VolumeEntry, created};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn read(
    planner: &Planner<'_>,
    placement: Option<&Placement>,
    machines: &BTreeMap<Name, Reached>,
    state: &Snapshot,
    concerns: impl Fn(&Address) -> bool,
) -> Vec<Result<Option<Difference>, DeploymentError>> {
    let held = state.volumes.iter().filter(|volume| concerns(&volume.owner())).collect::<Vec<_>>();
    let places = held.iter().filter_map(|volume| match storage(*volume)? {
        NamedStorage::Disk { disk, machine, .. } => {
            let address = Address::from(disk);
            let mounted = crate::machines::storage::filesystems::mounted(state, &address, machine.name()).map(|(_, mount)| mount);
            Some((address, (machines.get(machine.name())?, mounted)))
        }
        NamedStorage::Shared { filesystem, .. } => {
            let (on, reached) = volume.machines().filter(|on| filesystems::stands(state, filesystem, on)).find_map(|on| machines.get_key_value(on))?;
            Some((Address::from(filesystem), (reached, filesystems::mounted(state, filesystem, on).cloned())))
        }
        NamedStorage::Machine { .. } | NamedStorage::Cluster { .. } => None,
    });
    let looked = each(places.unique_by(|(address, _)| address.clone()), planner.bound, async |(address, (reached, mounted))| {
        let mount = mounted?;
        let volumes = mount.volumes::<IgnoredAny>(&Machine::from(reached.connection.clone())).await.map_err(|error| DeploymentError::from(error).at(address.clone()))?;
        Ok::<_, DeploymentError>((address, (mount, volumes)))
    });
    let (catalogs, failed): (BTreeMap<_, _>, Vec<_>) = looked.await.into_iter().partition_result();
    let declared = placement.into_iter().flat_map(|placement| &placement.resources.volumes);
    let declared = declared.filter_map(|volume| Some((&volume.id, permissions::declared(volume).ok()?))).collect::<BTreeMap<_, _>>();
    let mounted = held.into_iter().flat_map(|volume| volume.machines().map(move |machine| (volume, machine)));
    let volumes = each(mounted, planner.bound, async |(volume, machine)| {
        let (owner, name) = (volume.owner(), volume.name());
        let unread = || refused(&owner, format!("could not read volume {name} on {machine}"));
        let reached = machines.get(machine).ok_or_else(unread)?;
        let seen = reached.containers().ok_or_else(unread)?;
        let actual = seen.volumes.iter().find(|volume| volume.name == name);
        let observed = match actual {
            Some(found) => json!(found.name).into(),
            None if seen.volumes_complete => Reading::Absent,
            None => return Err(unread()),
        };
        let presence = Field::compared("volume", [Reading::Unknown, json!(name).into(), observed]);
        let created = Field::compared("createdAt", [Reading::Unknown, Reading::known(volume.created()), Reading::known(actual.and_then(created))]);
        let (place, directory, recorded) = match storage(volume) {
            Some(NamedStorage::Disk { disk, directory, folder, .. }) => (Some(Address::from(disk)), *directory, Some(*folder)),
            Some(NamedStorage::Shared { filesystem, directory, mounts }) => (Some(Address::from(filesystem)), *directory, mounts.folder()),
            Some(NamedStorage::Machine { .. } | NamedStorage::Cluster { .. }) | None => (None, Uuid::nil(), None),
        };
        let looked = place.as_ref().and_then(|place| catalogs.get(place));
        let current = looked.map(|(mount, volumes)| current(&owner, mount, (directory, recorded), volumes.get(&directory))).transpose()?.flatten();
        let folder = looked.and_then(|_| Field::compared("folder", [Reading::Unknown, recorded.map(|folder| json!(folder)).into(), current.map(|folder| json!(folder)).into()]));
        let root = match looked {
            Some((mount, _)) => current.map(|current| mount.directory(directory).join(subpath(current))),
            None => actual.filter(|_| place.is_none()).map(|volume| PathBuf::from(&volume.mountpoint)),
        };
        let asked = volume.named().and_then(|(id, _)| declared.get(id)).filter(|asked| **asked != Permissions { .. }).zip(root);
        let compared = asked.map(|(asked, root)| compared(Machine::from(reached.connection.clone()), root, asked));
        let root = OptionFuture::from(compared).await.transpose().map_err(|error| DeploymentError::from(error).at(owner.clone()))?;
        Ok(Difference::of(owner, Some(volume.to_string()), chain!(presence, created, folder, root.into_iter().flatten().flatten())))
    });
    failed.into_iter().map(Err).chain(volumes.await).collect()
}

// --- [FOLDERS]

fn storage(volume: VolumeEntry<'_>) -> Option<&NamedStorage> { volume.named().map(|(_, recorded)| &recorded.storage) }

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
    let printed = machine.root().exec([Path::new("stat"), Path::new("--printf=%u:%g %a"), root.as_path()]).await?;
    let printed = String::from_utf8_lossy(&printed);
    let (found, permitted) = printed.split_once(' ').unzip();
    let owner = Field::compared("owner", [Reading::known(owner.as_ref().map(ToString::to_string)), Reading::Unknown, Reading::known(found)]);
    let mode = Field::compared("mode", [Reading::known(mode.map(|mode| format!("{mode:o}"))), Reading::Unknown, Reading::known(permitted)]);
    Ok([owner, mode])
}
