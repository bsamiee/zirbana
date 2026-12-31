use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use futures::future::{OptionFuture, join_all};
use serde::{Deserialize, Serialize};
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::declaration::Lookup;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ResourceOptions, Segment};
use zirbana::volume::Volume;
use zirbana_accounts::Owner;
use zirbana_docker::{ProjectClient, volumes};
use zirbana_machine::Machine;
use zirbana_machine::files::Content;
use zirbana_placement::candidates::{Assignment, Located};
use zirbana_provisioning::desired::Desired;
use zirbana_state::{Scope, StateFailure};
use zirbana_volumes::catalog::{self, Catalog};
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::{Data, VolumeError};

use super::records::Receipt;
use super::{DIRECTORY, open_directory};
use crate::errors::refused;
use crate::machines::fencing::FenceError;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::volumes::{NamedVolume, VolumeEntry};
use crate::state::work::steps::{StepKind, operation_timeout};
use crate::state::work::{Infrastructure, storage};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const LINKS: &str = "/run/zirbana/volumes";

const STARTS_WITHIN: Duration = Duration::from_secs(60);

const PAUSE: Duration = Duration::from_secs(2);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct SharedVolume<'run> {
    pub(crate) operator: &'run Operator<'run>,
    pub(crate) state: &'run Snapshot,
    pub(crate) id: &'run Id<{ Kind::Volume }>,
    pub(crate) recorded: &'run NamedVolume,
    pub(crate) filesystem: &'run Id<{ Kind::SharedFilesystem }>,
    pub(crate) directory: Uuid,
}

impl<'run> SharedVolume<'run> {
    pub(super) fn of(operator: &'run Operator<'run>, state: &'run Snapshot, id: &'run Id<{ Kind::Volume }>, recorded: &'run NamedVolume) -> Option<Self> {
        let (filesystem, directory) = recorded.shared()?;
        Some(Self { operator, state, id, recorded, filesystem, directory })
    }

    pub(crate) fn find(operator: &'run Operator<'run>, state: &'run Snapshot, name: &Name) -> Result<Self, DeploymentError> {
        let shared = state.volumes.named.get_key_value(name).and_then(|(id, recorded)| Self::of(operator, state, id, recorded));
        shared.ok_or_else(|| refused(&Segment::Volume(name.clone()).into(), "is on no shared filesystem"))
    }

    pub(crate) fn refuse(&self, reason: impl Into<String>) -> DeploymentError { refused(&self.id.into(), reason) }

    pub(crate) async fn open(&self, machine: &Machine, mount: &Mount) -> Result<catalog::Volume, DeploymentError> { open_directory(&self.id.into(), machine, mount, self.directory).await }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SharedDirectory {
    pub(super) mount: Mount,
    pub(super) directory: Uuid,
}

impl SharedDirectory {
    fn of(state: &Snapshot, (filesystem, directory): (&Id<{ Kind::SharedFilesystem }>, Uuid), on: &Name) -> Result<Self, DeploymentError> {
        Ok(Self { mount: state.shared_mount(filesystem, on)?.clone(), directory })
    }

    async fn data(&self, machine: &Machine) -> Result<Option<Data>, VolumeError> { Ok(self.mount.volume(machine, self.directory).await?.and_then(catalog::Volume::try_as_data)) }

    async fn assign(&self, volume: &Address, machine: &Machine) -> Result<(), DeploymentError> {
        let opened = open_directory(volume, machine, &self.mount, self.directory).await?;
        Ok(opened.try_as_data().ok_or_else(|| refused(volume, "holds versions, which no machine has alone"))?.assign().await?)
    }

    async fn unassign(&self, machine: &Machine) -> Result<(), DeploymentError> {
        let assigned = self.data(machine).await?;
        Ok(OptionFuture::from(assigned.as_ref().map(Data::unassign)).await.unwrap_or(Ok(()))?)
    }

    pub(crate) async fn while_here<T>(&self, machine: &Machine, work: impl Future<Output = Result<T, DeploymentError>>) -> Result<Option<T>, DeploymentError> {
        let Self { mount, directory } = self;
        let working = async {
            machine.root().place([(link(*directory), Content::Link(mount.directory(*directory))), (boot(*directory), Content::Absent)]).await?;
            work.await
        };
        mount.while_assigned(machine, *directory, STARTS_WITHIN, working).await?.transpose()
    }

    pub(super) async fn connect(&self, machine: &Machine, is_exclusive: bool) -> Result<(), DeploymentError> {
        if is_exclusive {
            let assigned = self.data(machine).await?;
            OptionFuture::from(assigned.as_ref().map(Data::claim)).await.transpose()?;
            let linked = self.while_here(machine, async { Ok(()) }).await?;
            return linked.ok_or_else(|| DeploymentError::reported(FailureClass::Refused, "another machine has this volume, so no program starts with it here"));
        }
        let (link, files) = (link(self.directory), self.mount.directory(self.directory));
        let at_boot = Content::file(format!("L+ {} - - - - {}\n", link.display(), files.display()), 0o644);
        machine.root().place([(boot(self.directory), at_boot), (link, Content::Link(files))]).await?;
        Ok(())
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
        let recorded = self.records.iter().filter(|(_, record)| !record.is_vacant()).map(|(recorded, _)| recorded);
        let is_present = |address: &Address| matches!(StepKind::of(address), Some(StepKind::VolumeMount(_, on)) if self.retains_work(on) && machines.find(on).is_some());
        let left = recorded.filter(|recorded| is_present(recorded) && stated.iter().all(|change| change.address != **recorded));
        left.map(|left| Desired::withdrawn(left.clone())).collect()
    }
}

// --- [MACHINES]

impl Claimed<'_> {
    fn placed<'state>(&'state self, state: &'state Snapshot, address: &Address) -> Result<(SharedVolume<'state>, Id<{ Kind::Machine }>), DeploymentError> {
        let [Segment::Volume(name), Segment::Machine(on)] = address.segments() else { return Err(refused(address, "names no volume of a machine")) };
        Ok((SharedVolume::find(self, state, name)?, Id::try_from(on.clone())?))
    }

    pub(crate) async fn mount_volume(&self, docker: &ProjectClient, address: &Address) -> Result<(), DeploymentError> {
        let (state, machine) = (self.state(), &docker.host().machine);
        let (SharedVolume { id, recorded, filesystem, directory, .. }, on) = self.placed(&state, address)?;
        let directory = &SharedDirectory::of(&state, (filesystem, directory), on.name())?;
        let is_exclusive = !recorded.takes_several();
        let former = recorded.on.iter().filter_map(ComputeTarget::try_as_machine_ref).find(|former| is_exclusive && **former != on);
        if let Some(former) = former {
            loop {
                match self.take_volume(id, &on, machine, directory, former).await {
                    Err(DeploymentError::Store(held @ StateFailure::Held { .. })) => tracing::info!(%address, reason = %held, "waits to take the volume from its former machine"),
                    moved => break moved?,
                }
                sleep(PAUSE).await;
            }
        }
        if is_exclusive {
            directory.assign(&id.into(), machine).await?;
            self.lift_volume_fence(id, &on, address).await?;
        }
        directory.connect(machine, is_exclusive).await.map_err(|error| error.at(address.clone()))?;
        docker.ensure_volume(docker.project.volume(recorded.volume.clone(), &recorded.volume, Some(volumes::directory(&link(directory.directory))?))).await?;
        self.change_mounts(id, |volume| volume.join(on.clone().into())).await
    }

    pub(crate) async fn unmount_volume(&self, docker: &ProjectClient, address: &Address) -> Result<(), DeploymentError> {
        let state = self.state();
        let (SharedVolume { id, recorded, .. }, on) = self.placed(&state, address)?;
        leave(&state, on.name(), &docker.host().machine, Some(docker), [VolumeEntry::Named(id, recorded)]).await?;
        self.change_mounts(id, |volume| volume.leave(on.name())).await?;
        self.lift_volume_fence(id, &on, address).await
    }

    async fn change_mounts(&self, id: &Id<{ Kind::Volume }>, change: impl FnOnce(&mut NamedVolume)) -> Result<(), DeploymentError> {
        let changing = self.claim.update(|next| {
            change(next.volumes.named.get_mut(id).ok_or_else(|| refused(&id.into(), "left the state while its mounts changed"))?);
            Ok(())
        });
        changing.await
    }

    async fn lift_volume_fence(&self, id: &Id<{ Kind::Volume }>, on: &Id<{ Kind::Machine }>, address: &Address) -> Result<(), DeploymentError> {
        let volume = Address::from(id);
        if self.claim.current().await?.condition(on.name()).is_none_or(|condition| !condition.fences.contains_key(&volume)) {
            return Ok(());
        }
        self.briefly([Address::from(on).operation()], format_args!("settle {address}"), async |claimed| claimed.lift_fences(on.name(), &BTreeSet::from([volume])).await).await
    }

    async fn take_volume(&self, id: &Id<{ Kind::Volume }>, on: &Id<{ Kind::Machine }>, machine: &Machine, directory: &SharedDirectory, former: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let (state, volume) = (self.state(), Address::from(id));
        let mounting = state.replicas.iter().filter(|(_, replicas)| replicas.members.values().any(|member| member.volumes.contains_key(id))).map(|(workload, _)| workload.operation());
        let scope = Scope::write([Address::from(former).operation(), volume.operation()].into_iter().chain(mounting));
        let moving = async |holding: &Claimed<'_>| {
            if state.retains_work(former.name()) {
                directory.unassign(machine).await?;
            }
            let within = operation_timeout(&Address::from(former));
            holding.fence(holding.claim, former.name(), &BTreeSet::from([volume.clone()]), within).await.map(drop).map_err(|error| match error {
                FenceError::Failed(failure) => failure,
                unproven @ FenceError::Unproven { .. } => refused(&volume, unproven.to_string()),
            })?;
            directory.assign(&volume, machine).await
        };
        self.claimed(scope, format_args!("move {volume} to {on}"), moving).await?;
        self.change_mounts(id, |volume| volume.join(on.clone().into())).await
    }
}

pub(super) fn exclusive<'state>(state: &'state Snapshot, on: &Name) -> impl Iterator<Item = VolumeEntry<'state>> {
    state.volumes.iter().filter(move |volume| volume.shared().is_some() && volume.machine() == Some(on))
}

pub(crate) fn assigned(state: &Snapshot, on: &Id<{ Kind::Machine }>) -> BTreeMap<PathBuf, SharedDirectory> {
    let directories = exclusive(state, on.name()).filter_map(|volume| SharedDirectory::of(state, volume.shared()?, on.name()).ok());
    directories.map(|directory| (link(directory.directory), directory)).collect()
}

// --- [REMOVAL]

impl Operator<'_> {
    pub(crate) async fn delete_shared_volume(&self, state: &Snapshot, volume: VolumeEntry<'_>, admit: impl AsyncFn() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let Some((filesystem, directory)) = volume.shared() else { return Ok(()) };
        let deleting = async |machine: &Machine, mount: &Mount| {
            let removing = async |catalog: Catalog<Receipt>| {
                let name = Owner::name(DIRECTORY, directory);
                let is_own = catalog.owner(&name).is_none_or(|stored| stored.volume == volume.name());
                is_own.ok_or_else(|| refused(&volume.owner(), format!("the directory of {} belongs to another volume", volume.name())))?;
                let removal = catalog.entry(name).await?.removal().await?;
                admit().await?;
                Ok::<_, DeploymentError>(removal.run().await?)
            };
            mount.catalog(machine, removing).await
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
    let volumes = volumes.into_iter().filter_map(|volume| Some((volume, volume.shared()?))).collect::<Vec<_>>();
    let removing = async |docker: &ProjectClient| join_all(volumes.iter().map(|(volume, _)| docker.remove_volume(volume.name()))).await;
    let removed = OptionFuture::from(docker.map(removing)).await.unwrap_or_default();
    DeploymentError::all(removed.into_iter().filter_map(Result::err).map(DeploymentError::from))?;
    let returning = volumes.iter().filter(|(volume, _)| volume.machine() == Some(on)).map(async |(_, shared)| SharedDirectory::of(state, *shared, on)?.unassign(machine).await);
    DeploymentError::all(join_all(returning).await.into_iter().filter_map(Result::err))?;
    disconnect(machine, volumes.iter().map(|(_, (_, directory))| *directory)).await
}

// --- [LINKS]

pub(crate) fn link(directory: Uuid) -> PathBuf { Path::new(LINKS).join(directory.to_string()) }

fn boot(directory: Uuid) -> PathBuf { PathBuf::from(format!("/etc/tmpfiles.d/zirbana-volume-{directory}.conf")) }

pub(crate) async fn disconnect(machine: &Machine, directories: impl IntoIterator<Item = Uuid>) -> Result<(), DeploymentError> {
    machine.root().place(directories.into_iter().flat_map(|directory| [link(directory), boot(directory)]).map(|path| (path, Content::Absent))).await?;
    Ok(())
}
