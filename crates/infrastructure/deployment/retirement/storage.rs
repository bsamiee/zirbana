use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bollard::models::Volume;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_docker::{Docker, Host, Project, same_volume};
use zirbana_machine::Machine;

use super::report::{Effect, Reason, Target};
use super::{RemovalError, discovery::Inputs, observation::Runtime, resources::needed_by};
use crate::DeploymentError;
use crate::machines::removal::Inventory;
use crate::record::{MountPoint, Replica, Retained};
use crate::state::Snapshot;
use crate::storage::{AssetWork, attached_machine};
use crate::volumes::directories::{self, Directory};
use crate::volumes::local;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) struct Hosts<'seen> {
    pub(super) machines: &'seen BTreeMap<Name, Runtime>,
    pub(super) absent: &'seen BTreeSet<Name>,
    pub(super) leaving: &'seen [(Target, Effect)],
}

struct DiskPaths {
    directory: PathBuf,
    catalog: PathBuf,
}

enum Location {
    Implicit,
    Local(Machine),
    Disk(Machine, Box<Directory>),
}

impl Location {
    async fn removal_paths(&self) -> Result<Option<DiskPaths>, DeploymentError> {
        match self {
            Self::Disk(machine, directory) => Ok(Some(DiskPaths { directory: directory.preview_removal(machine).await?, catalog: directory.catalog_entry() })),
            Self::Local(_) | Self::Implicit => Ok(None),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Stored<'held> {
    pub(super) point: &'held MountPoint,
    pub(super) held: &'held Retained,
}

impl Stored<'_> {
    // --- [OWNERSHIP]

    async fn locate(self, inputs: &Inputs<'_>, state: &Snapshot, docker: &Docker, standing: Option<&Volume>) -> Result<Location, DeploymentError> {
        let owner = &self.point.replica.owner;
        let project = &inputs.operator.project;
        let remote = || match docker.host() {
            Host::Ssh(connection) => Ok(Machine::from(connection.clone())),
            _ => Err(RemovalError::refused(format!("reading the owner of {owner} needs an SSH connection"))),
        };
        let Some(backing) = &self.held.backing else {
            state.volumes.require_exclusive(owner, &self.held.volume, None)?;
            return match owner.kind() {
                Kind::Volume => {
                    state.volumes.named(owner)?.is_some_and(|(_, held)| held == self.held).ok_or_else(|| RemovalError::refused(format!("the retained storage of {owner} changed")))?;
                    let machine = remote()?;
                    match standing {
                        Some(_) => local::review(&machine, project, owner, self.held).await?,
                        None => drop(local::retiring(&machine, project, owner, self.held).await?),
                    }
                    Ok(Location::Local(machine))
                }
                _ => Ok(Location::Implicit),
            };
        };
        let disk = &(&backing.disk).into();
        let on = attached_machine(disk, state)?;
        on.as_ref()
            .is_some_and(|machine| Some(machine.name()) == self.point.replica.machine.as_ref())
            .ok_or_else(|| RemovalError::refused(format!("{disk} is no longer attached to the machine that holds {}", self.point)))?;
        let machine = remote()?;
        let asset = AssetWork::open(disk, &inputs.recorded, inputs.operator.supplier_accounts().await?, state.into()).await?;
        let mount = asset.guest_disk().await?.mounted(&machine, state, &backing.disk).await?;
        Ok(Location::Disk(machine, Box::new(Directory::mounted(state, project, mount, owner, self.held)?)))
    }

    fn refusal(self, project: &Project, standing: Option<&Volume>, path: Option<&Path>) -> Option<Reason> {
        let volume = standing?;
        let agrees = self.held.matches(self.point, project, volume, path);
        let changed = (!agrees).then(|| format!("{} no longer matches the storage of {}", self.held.volume, self.point));
        changed.or_else(|| self.held.refusal(self.point, standing)).map(Reason::Stated)
    }

    pub(super) async fn service(self, inputs: &Inputs<'_>, state: &Snapshot, docker: &Docker) -> Result<Option<Volume>, DeploymentError> {
        let name = &self.held.volume;
        let standing = docker.volume(name).await?;
        (standing.is_some() || self.point.replica.owner.kind() != Kind::Volume)
            .ok_or_else(|| RemovalError::refused(format!("the named volume {name} is missing. Restore it or delete the volume explicitly")))?;
        let path = match self.locate(inputs, state, docker, standing.as_ref()).await? {
            Location::Disk(machine, directory) => Some(directory.read(&machine).await?),
            _ => None,
        };
        let refusal = self.refusal(&inputs.operator.project, standing.as_ref(), path.as_deref());
        refusal.map_or(Ok(standing), |reason| Err(RemovalError::refused(reason.to_string()).into()))
    }

    // --- [REMOVAL]

    async fn preview(self, inputs: &Inputs<'_>, state: &Snapshot, hosts: Hosts<'_>, on: &Name, runtime: &Runtime) -> Result<Option<Reason>, DeploymentError> {
        let name = &self.held.volume;
        let inventory = runtime.storage.get_or_try_init(|| Inventory::read(&runtime.docker)).await?;
        let standing = inventory.volume(name);
        let location = self.locate(inputs, state, &runtime.docker, standing).await?;
        let disk = location.removal_paths().await?;
        let leaving = |user: &str| hosts.leaving.iter().any(|(target, _)| matches!(target, Target::Container { machine, id, .. } if machine.name() == on && id == user));
        Ok(self.refusal(&inputs.operator.project, standing, disk.as_ref().map(|disk| disk.directory.as_path())).or_else(|| inventory.shared(name, disk.as_ref(), leaving)))
    }

    pub(super) async fn remove(self, inputs: &Inputs<'_>, state: &Snapshot, runtime: &Runtime, admit: impl AsyncFn() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let (project, docker) = (&inputs.operator.project, &runtime.docker);
        let name = &self.held.volume;
        let reviewed = runtime.storage.get().and_then(|inventory| inventory.volume(name));
        let location = self.locate(inputs, state, docker, reviewed).await?;
        let disk = location.removal_paths().await?;
        let refuse = |reason: Reason| Err(RemovalError::refused(reason.to_string()));
        let exclusive = async || {
            let inventory = Inventory::read(runtime.current().await?).await?;
            inventory.shared(name, disk.as_ref(), |_| false).map_or(Ok(()), refuse)?;
            Ok::<_, DeploymentError>(inventory)
        };
        let remove = async || {
            let inventory = exclusive().await?;
            let Some(volume) = inventory.volume(name) else { return Ok(()) };
            self.refusal(project, Some(volume), disk.as_ref().map(|disk| disk.directory.as_path())).map_or(Ok(()), refuse)?;
            reviewed.is_some_and(|held| same_volume(held, volume)).ok_or_else(|| RemovalError::refused(format!("{name} changed after removal was planned")))?;
            admit().await?;
            docker.remove_observed_volume(volume).await.map_err(DeploymentError::from)
        };
        let unregister = async || {
            remove().await?;
            exclusive().await?.volume(name).is_none().ok_or_else(|| RemovalError::refused(format!("{name} was recreated during removal")))?;
            admit().await
        };
        match location {
            Location::Implicit => remove().await,
            Location::Local(machine) => {
                unregister().await?;
                local::forget(&machine, project, &self.point.replica.owner, self.held).await
            }
            Location::Disk(machine, directory) => directory.remove(&machine, unregister).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Inventory {
    fn volume(&self, name: &str) -> Option<&Volume> { self.volumes.iter().find(|volume| volume.name == name) }

    fn shared(&self, name: &str, disk: Option<&DiskPaths>, leaving: impl Fn(&str) -> bool) -> Option<Reason> {
        let mountpoint = self.volume(name).map(|volume| Path::new(&volume.mountpoint)).filter(|path| path.is_absolute());
        let paths = disk.into_iter().flat_map(|disk| [disk.directory.as_path(), disk.catalog.as_path()]).chain(mountpoint);
        let overlaps = |source: &str| paths.clone().any(|path| directories::overlaps(path, source));
        let volumes = self.volumes.iter().filter(|volume| volume.name != name && volume.options.get("device").is_some_and(|device| overlaps(device)));
        let containers = self.containers.iter().filter(|container| {
            container.mounts.iter().flatten().any(|mount| mount.name.as_deref() == Some(name) || mount.source.as_deref().is_some_and(overlaps)) && !container.id.as_deref().is_some_and(&leaving)
        });
        let shared = containers.map(|container| container.id.clone().filter(|id| !id.is_empty())).chain(volumes.map(|volume| Some(volume.name.clone())));
        match shared.collect::<Option<BTreeSet<_>>>() {
            None => Some(Reason::Unnamed(format!("a container using {name} has no ID"))),
            Some(users) => (!users.is_empty()).then_some(Reason::Attached(users)),
        }
    }
}

impl Inputs<'_> {
    pub(super) async fn storage(&self, state: &Snapshot, target: &Address, is_named: bool, volumes: &[(&MountPoint, &Retained)], hosts: Hosts<'_>) -> Result<Result<Effect, Reason>, DeploymentError> {
        let data = volumes.iter().flat_map(|(_, held)| state.services.occupants(&held.volume)).collect::<BTreeSet<_>>();
        match target.segments() {
            _ if !is_named => return Ok(Err(Reason::Data(BTreeSet::from([target.clone()])))),
            [Segment::App(_), Segment::Process(_), Segment::Replica(_)] if !volumes.iter().filter_map(|(point, _)| point.replica.machine.as_ref()).all_equal() =>
                return Ok(Err(Reason::Stated(format!("more than one machine has `{target}`. Insert `/machine:<name>` before the replica number")))),
            [Segment::Volume(_)] if volumes.len() > 1 => return Ok(Err(Reason::Stated(format!("more than one retained volume holds {target}")))),
            _ if let Some(owner) = data.iter().find(|owner| self.declares(owner) && !self.is_abandoned(state, owner)) => return Ok(Err(needed_by(owner))),
            _ => (),
        }
        let preview = stream::iter(volumes.iter().copied()).then(async |(point, held)| {
            let machine = match &held.backing {
                Some(backing) => attached_machine(&(&backing.disk).into(), state)?.map(Name::from),
                None => point.replica.machine.clone().filter(|on| {
                    !hosts.absent.contains(on)
                        && (!self.has_left(on) || state.hosts.contains_key(on) || state.record(&crate::changes::machine_address(on, None)).is_some_and(|record| !record.is_vacant()))
                }),
            };
            let point = MountPoint { replica: Replica { machine, ..point.replica.clone() }, path: point.path.clone() };
            let reason = match (&point.replica.machine, &held.backing) {
                (None, Some(backing)) => Some(Reason::Unnamed(format!("attach {} to a reachable machine before deleting {point}", backing.disk))),
                (None, None) => None,
                (Some(on), _) => match hosts.machines.get(on) {
                    None => Some(Reason::Unnamed(format!("machine:{on} holds {point} and was not reached"))),
                    Some(runtime) => Stored { point: &point, held }.preview(self, state, hosts, on, runtime).await?,
                },
            };
            Ok::<_, DeploymentError>(reason.map_or_else(|| Ok((point, held.clone())), Err))
        });
        let reviewed = preview.try_collect::<Vec<_>>().await?.into_iter().collect::<Result<Vec<_>, _>>();
        Ok(reviewed.map(|selected| Effect::Storage { volumes: selected, data }))
    }
}
