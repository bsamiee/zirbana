use core::fmt::Display;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use futures::future::{OptionFuture, join_all};
use uuid::Uuid;
use zirbana::declaration::Lookup;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ResourceOptions, Segment};
use zirbana::volume::Volume;
use zirbana_docker::{ProjectClient, volumes};
use zirbana_machine::Machine;
use zirbana_machine::files::Content;
use zirbana_placement::candidates::{Assignment, Located};
use zirbana_provisioning::desired::Desired;
use zirbana_volumes::Data;
use zirbana_volumes::mounts::Mount;

use super::records::{Directory, Receipt};
use crate::errors::refused;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::volumes::{StoredVolume, VolumeEntry, VolumeKey};
use crate::state::work::steps::{StepKind, operation_timeout};
use crate::state::work::{Infrastructure, storage};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const LINKS: &str = "/run/zirbana/volumes";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct SharedVolume<'run> {
    pub(crate) operator: &'run Operator<'run>,
    pub(crate) state: &'run Snapshot,
    pub(crate) id: &'run Id<{ Kind::Volume }>,
    pub(crate) recorded: VolumeEntry<'run>,
    pub(crate) filesystem: &'run Id<{ Kind::SharedFilesystem }>,
    pub(crate) directory: Uuid,
}

impl<'run> SharedVolume<'run> {
    pub(crate) fn find(operator: &'run Operator<'run>, state: &'run Snapshot, volume: &Address) -> Result<Self, DeploymentError> {
        state.volumes.at(volume).and_then(|recorded| Self::of(operator, state, recorded)).ok_or_else(|| refused(volume, "is on no shared filesystem"))
    }

    pub(super) fn of(operator: &'run Operator<'run>, state: &'run Snapshot, recorded: VolumeEntry<'run>) -> Option<Self> {
        let (filesystem, (_, directory)) = recorded.shared_filesystem().zip(recorded.directory())?;
        Some(Self { operator, state, id: recorded.id()?, recorded, filesystem, directory })
    }

    pub(crate) fn refuse(&self, reason: impl Display) -> DeploymentError { refused(&self.id.into(), reason) }

    pub(crate) async fn open<C: zirbana_volumes::Kind>(&self, machine: &Machine, mount: &Mount) -> Result<zirbana_volumes::Volume<C>, DeploymentError> {
        Directory { owner: self.id.into(), mount: mount.clone(), id: self.directory }.open(machine).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CHANGES]

pub(crate) fn changes(volume: &Volume<Assignment>) -> Vec<Desired<Infrastructure>> {
    let Some(filesystem) = volume.shared_filesystem() else { return Vec::new() };
    let address = Address::from(&volume.id);
    let declared = Volume { size: None, owner: None, mode: None, options: ResourceOptions::default(), on: (), ..volume.clone() };
    let placed = volume.on.machines().map(|on| {
        let work = storage::Volume { on: on.places(), declared: declared.clone() };
        let needed = [address.clone(), StepKind::Runtime(on.name()).into(), StepKind::Mount(filesystem.name(), on.name()).into()];
        Desired::recorded(StepKind::VolumeMount(volume.id.name(), on.name()).into(), work.into()).needing(needed)
    });
    placed.collect()
}

impl Snapshot {
    pub(crate) fn withdrawn_mounts(&self, machines: &[zirbana::machine::Machine], stated: &[Desired<Infrastructure>]) -> Vec<Desired<Infrastructure>> {
        let is_present = |address: &Address| matches!(StepKind::of(address), Some(StepKind::VolumeMount(_, on)) if self.target(on).retains_work() && machines.find(on).is_some());
        let left = self.occupied().filter(|recorded| is_present(recorded) && stated.iter().all(|change| change.address != **recorded));
        left.map(|left| Desired::withdrawn(left.clone())).collect()
    }
}

// --- [MACHINES]

impl Directory {
    pub(crate) async fn while_here<T>(&self, machine: &Machine, work: impl Future<Output = Result<T, DeploymentError>>) -> Result<Option<T>, DeploymentError> {
        const STARTS_WITHIN: Duration = Duration::from_secs(60);
        let working = async {
            machine.root().place([(link(self.id), Content::Link(self.path())), (boot(self.id), Content::Absent)]).await?;
            work.await
        };
        self.mount.while_assigned(machine, self.id, STARTS_WITHIN, working).await?.transpose()
    }

    pub(super) async fn claim(&self, machine: &Machine) -> Result<(), DeploymentError> {
        if let Some(mut volume) = self.mount.volume::<Data>(machine, self.id).await? {
            volume.claim().await?;
        }
        let linked = self.while_here(machine, async { Ok(()) }).await?;
        linked.ok_or_else(|| DeploymentError::reported(FailureClass::Refused, "another machine has this volume, so no program starts with it here"))
    }

    async fn assign(&self, machine: &Machine) -> Result<(), DeploymentError> { Ok(self.open::<Data>(machine).await?.assign().await?) }

    async fn unassign(&self, machine: &Machine) -> Result<(), DeploymentError> {
        match self.mount.volume::<Data>(machine, self.id).await? {
            Some(mut assigned) => Ok(assigned.unassign().await?),
            None => Ok(()),
        }
    }

    async fn connect(&self, machine: &Machine) -> Result<(), DeploymentError> {
        let (link, files) = (link(self.id), self.path());
        let at_boot = Content::file(format!("L+ {} - - - - {}\n", link.display(), files.display()), 0o644);
        machine.root().place([(boot(self.id), at_boot), (link, Content::Link(files))]).await?;
        Ok(())
    }
}

impl Claimed<'_> {
    pub(crate) async fn mount_volume(&self, docker: &ProjectClient, address: &Address) -> Result<(), DeploymentError> {
        let (state, machine) = (self.state(), &docker.host().machine);
        let (SharedVolume { id, recorded, filesystem, directory, .. }, on) = self.placed(&state, address)?;
        let directory = &Directory { owner: id.into(), mount: state.shared_mount(filesystem, on.name())?.clone(), id: directory };
        if recorded.takes_several() {
            directory.connect(machine).await.map_err(|error| error.at(address.clone()))?;
        } else {
            if let Some(former) = recorded.on.iter().filter_map(ComputeTarget::try_as_machine_ref).find(|former| **former != on) {
                self.take_volume(recorded, &on, machine, directory, former).await?;
            }
            directory.assign(machine).await?;
            self.lift_volume_fence(id, &on).await?;
            directory.claim(machine).await.map_err(|error| error.at(address.clone()))?;
        }
        docker.ensure_volume(docker.project.volume(recorded.volume.clone(), &recorded.volume, Some(volumes::directory(&link(directory.id))?))).await?;
        self.change_mounts(recorded.key, |volume| volume.join(on.clone().into())).await
    }

    pub(crate) async fn unmount_volume(&self, docker: &ProjectClient, address: &Address) -> Result<(), DeploymentError> {
        let state = self.state();
        let (SharedVolume { id, recorded, .. }, on) = self.placed(&state, address)?;
        leave(&state, on.name(), &docker.host().machine, Some(docker), [recorded]).await?;
        self.change_mounts(recorded.key, |volume| volume.leave(on.name())).await?;
        self.lift_volume_fence(id, &on).await
    }

    fn placed<'state>(&'state self, state: &'state Snapshot, address: &Address) -> Result<(SharedVolume<'state>, Id<{ Kind::Machine }>), DeploymentError> {
        let [volume @ Segment::Volume(_), Segment::Machine(on)] = address.segments() else { return Err(refused(address, "names no volume of a machine")) };
        Ok((SharedVolume::find(self, state, &volume.clone().into())?, on.clone().into()))
    }

    async fn change_mounts(&self, key: &VolumeKey, change: impl FnOnce(&mut StoredVolume)) -> Result<(), DeploymentError> {
        let changing = self.claim.try_update(|next| {
            change(next.volumes.stored.get_mut(key).ok_or_else(|| refused(&key.into(), "left the state while its mounts changed"))?);
            Ok(())
        });
        changing.await
    }

    async fn lift_volume_fence(&self, id: &Id<{ Kind::Volume }>, on: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let volume = Address::from(id);
        if !self.claim.current().await?.condition(on.name()).fences.contains_key(&volume) {
            return Ok(());
        }
        self.briefly([Address::from(on).operation()], async |claimed| claimed.lift_fences(on.name(), &BTreeSet::from([volume])).await).await
    }

    async fn take_volume(&self, recorded: VolumeEntry<'_>, on: &Id<{ Kind::Machine }>, machine: &Machine, directory: &Directory, former: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let (state, volume) = (self.state(), recorded.owner());
        let mounting = state.copies().filter(|(.., member)| recorded.id().is_some_and(|id| member.volumes.contains_key(id))).map(|(workload, ..)| workload.operation());
        let parts = [Address::from(former).operation(), volume.operation()].into_iter().chain(mounting);
        let moving = async |holding: &Claimed<'_>| {
            if state.target(former.name()).retains_work() {
                directory.unassign(machine).await?;
            }
            let within = operation_timeout(&Address::from(former));
            holding.fence(holding.claim, former.name(), &BTreeSet::from([volume.clone()]), within).await?.map(drop).map_err(|unproven| refused(&volume, unproven))?;
            directory.assign(machine).await
        };
        self.beside(parts, moving).await?;
        self.change_mounts(recorded.key, |volume| volume.join(on.clone().into())).await
    }
}

pub(crate) fn assigned(state: &Snapshot, on: &Id<{ Kind::Machine }>) -> BTreeMap<PathBuf, Directory> {
    let directories = exclusive(state, on.name()).filter_map(|volume| state.directory(volume, on.name())?.ok());
    directories.map(|directory| (link(directory.id), directory)).collect()
}

pub(super) fn exclusive<'state>(state: &'state Snapshot, on: &Name) -> impl Iterator<Item = VolumeEntry<'state>> {
    state.volumes.iter().filter(move |volume| volume.shared_filesystem().is_some() && volume.machine() == Some(on))
}

// --- [REMOVAL]

impl Operator<'_> {
    pub(crate) async fn delete_shared_volume(&self, state: &Snapshot, volume: VolumeEntry<'_>, admit: impl AsyncFn() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let Some((filesystem, (_, directory))) = volume.shared_filesystem().zip(volume.directory()) else { return Ok(()) };
        let deleting = async |machine: &Machine, mount: &Mount| {
            let admitted = async |stored: Option<Receipt>| {
                let is_own = stored.is_none_or(|stored| stored.volume == volume.name());
                is_own.ok_or_else(|| refused(&volume.owner(), format!("the directory of {} belongs to another volume", volume.name())))?;
                admit().await
            };
            mount.remove(machine, directory, admitted).await
        };
        self.with_mount(state, filesystem, deleting).await.map_err(|error| error.at(volume.owner()))
    }
}

pub(crate) async fn leave<'state>(
    state: &'state Snapshot,
    on: &Name,
    machine: &Machine,
    docker: Option<&ProjectClient>,
    volumes: impl IntoIterator<Item = VolumeEntry<'state>>,
) -> Result<(), DeploymentError> {
    let volumes = volumes.into_iter().filter(|volume| volume.shared_filesystem().is_some()).collect::<Vec<_>>();
    let removing = async |docker: &ProjectClient| join_all(volumes.iter().map(|volume| docker.remove_volume(volume.name()))).await;
    let removed = OptionFuture::from(docker.map(removing)).await.unwrap_or_default();
    DeploymentError::all(removed.into_iter().filter_map(Result::err).map(DeploymentError::from))?;
    let returning = volumes.iter().filter(|volume| volume.machine() == Some(on)).filter_map(|volume| state.directory(*volume, on)).map(async |directory| directory?.unassign(machine).await);
    DeploymentError::settled::<_, ()>(returning).await?;
    disconnect(machine, volumes.iter().filter_map(|volume| Some(volume.directory()?.1))).await
}

// --- [LINKS]

pub(crate) fn link(directory: Uuid) -> PathBuf { Path::new(LINKS).join(directory.to_string()) }

pub(crate) async fn disconnect(machine: &Machine, directories: impl IntoIterator<Item = Uuid>) -> Result<(), DeploymentError> {
    machine.root().place(directories.into_iter().flat_map(|directory| [link(directory), boot(directory)]).map(|path| (path, Content::Absent))).await?;
    Ok(())
}

fn boot(directory: Uuid) -> PathBuf { PathBuf::from(format!("/etc/tmpfiles.d/zirbana-volume-{directory}.conf")) }
