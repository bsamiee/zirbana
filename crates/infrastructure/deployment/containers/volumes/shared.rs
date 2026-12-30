use core::iter::once;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use futures::future::{OptionFuture, join_all};
use serde::{Deserialize, Serialize};
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, FormerAddress, Id, Kind, Segment};
use zirbana::volume::{Access, Volume};
use zirbana_accounts::Owner;
use zirbana_docker::{Docker, Project, volumes};
use zirbana_machine::Machine;
use zirbana_machine::files::Content;
use zirbana_state::{Scope, StateFailure};
use zirbana_volumes::catalog::{self, Catalog, Entry};
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::{Contents, Data, Folders, Permissions, VolumeError};

use super::records::{Receipt, VolumeIdentity};
use super::{DIRECTORY, permissions, prefix, record, require_in_place};
use crate::changes::{DesiredAction, DesiredChange, machine_address, operation_timeout};
use crate::errors::refused;
use crate::host::Run;
use crate::machines::fencing::{FenceError, fence, lift};
use crate::machines::filesystems;
use crate::operator::Operator;
use crate::state::volumes::{Mounts, NamedStorage, NamedVolume, VolumeEntry};
use crate::state::work::{Work, storage};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const LINKS: &str = "/run/zirbana/volumes";

const STARTS_WITHIN: Duration = Duration::from_secs(60);

const PAUSE: Duration = Duration::from_secs(2);

// --- [TYPES] ---------------------------------------------------------------------------

struct Placed<'state> {
    id: &'state Id<{ Kind::Volume }>,
    recorded: &'state NamedVolume,
    filesystem: &'state Id<{ Kind::SharedFilesystem }>,
    directory: Uuid,
    mounts: &'state Mounts,
    on: Id<{ Kind::Machine }>,
}

impl<'state> Placed<'state> {
    fn at(state: &'state Snapshot, address: &Address) -> Result<Self, DeploymentError> {
        let missing = || refused(address, "names no volume on a shared filesystem");
        let [volume @ Segment::Volume(_), Segment::Machine(on)] = address.segments() else { return Err(missing()) };
        let (id, recorded) = state.volumes.named_at(&Address::from(volume.clone())).ok_or_else(missing)?;
        let NamedStorage::Shared { filesystem, directory, mounts } = &recorded.storage else { return Err(missing()) };
        Ok(Self { id, recorded, filesystem, directory: *directory, mounts, on: Id::try_from(on.clone())? })
    }

    const fn is_exclusive(&self) -> bool { matches!(self.mounts, Mounts::Single { .. }) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Assigned {
    mount: Mount,
    directory: Uuid,
}

impl Assigned {
    pub(crate) async fn while_here<T>(&self, machine: &Machine, work: impl Future<Output = Result<T, DeploymentError>>) -> Result<Option<T>, DeploymentError> {
        let Self { mount, directory } = self;
        let working = async {
            machine.root().place([(link(*directory), Content::Link(mount.directory(*directory))), (boot(*directory), Content::Absent)]).await?;
            work.await
        };
        mount.while_assigned(machine, *directory, STARTS_WITHIN, working).await?.transpose()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CHANGES]

pub(crate) fn changes(volume: &Volume<BTreeSet<ComputeTarget>>) -> Vec<DesiredChange> {
    let Some(filesystem) = volume.shared_filesystem() else { return Vec::new() };
    let address = Address::from(&volume.id);
    let placed = volume.on.iter().filter_map(ComputeTarget::try_as_machine_ref).map(|on| {
        let here = Segment::Machine(on.name().clone());
        let work = storage::Volume { on: Some(on.clone().into()), storage: volume.storage.clone(), access: volume.access, size: None, owner: None, mode: None };
        let needed = [address.clone(), machine_address(on.name(), Some(Segment::Runtime)), Address::from(filesystem).child(here.clone())];
        DesiredChange::new(address.child(here), DesiredAction::Recorded, work.into()).needing(needed)
    });
    placed.collect()
}

pub(crate) fn left(environment: &Environment, state: &Snapshot, stated: &[DesiredChange]) -> Vec<DesiredChange> {
    let is_present = |on: &Name| state.retains_work(on) && environment.machines.iter().any(|machine| machine.id.name() == on);
    let recorded = state.records.iter().filter(|(_, record)| !record.is_vacant()).map(|(recorded, _)| recorded);
    let left = recorded.filter(|recorded| matches!(recorded.segments(), [Segment::Volume(_), Segment::Machine(on)] if is_present(on)) && stated.iter().all(|change| change.address != **recorded));
    left.map(|left| DesiredChange::new(left.clone(), DesiredAction::Withdrawn, Work::None)).collect()
}

// --- [DIRECTORIES]

pub(crate) async fn open(claim: &Claim, project: &Project, volume: &Volume<BTreeSet<ComputeTarget>>, (on, machine): (&Id<{ Kind::Machine }>, &Machine), request: Uuid) -> Result<(), DeploymentError> {
    let state = claim.state();
    let owner = Address::from(&volume.id);
    let refuse = |reason: String| refused(&owner, reason);
    let filesystem = volume.shared_filesystem().ok_or_else(|| refuse("has no shared filesystem".to_owned()))?;
    require_in_place(&state.volumes, volume, None)?;
    let mount = filesystems::mounted(&state, filesystem, on.name())?;
    let recorded = state.volumes.named.get(&volume.id);
    let held = recorded.and_then(|recorded| if let NamedStorage::Shared { directory, mounts, .. } = &recorded.storage { Some((*directory, mounts)) } else { None });
    let (declared, due) = (permissions::declared(volume)?, permissions::due(&state, volume)?);
    let names = once(volume.id.clone()).chain(volume.options.aliases.iter().filter_map(|alias| Id::try_from(&**alias).ok())).collect::<BTreeSet<_>>();
    let contents = if matches!(volume.access, Access::Versions(_)) { Contents::Versions } else { Contents::Data };
    let own = prefix(project);
    let opening = async |catalog: Catalog<Receipt<()>>| {
        let known = catalog.owners().find(|(_, receipt)| receipt.volume.starts_with(&own) && names.contains(&receipt.identity.owner));
        let found = known.map(|(name, receipt)| (Owner::named(DIRECTORY, name).and_then(|owner| owner.request()), receipt.clone()));
        let id = held.map(|(directory, _)| directory).or(found.as_ref().and_then(|(id, _)| *id)).unwrap_or(request);
        let directory = Owner::name(DIRECTORY, id);
        let is_own = catalog.owner(&directory).is_none_or(|stored| stored.volume.starts_with(&own));
        is_own.ok_or_else(|| refuse(format!("directory {directory} on {filesystem} belongs to another environment")))?;
        let former = found.map(|(_, receipt)| receipt);
        let archive = recorded.map(|recorded| recorded.archive.clone()).or(former.as_ref().map(|receipt| receipt.identity.archive.clone()));
        let archive = archive.unwrap_or_else(|| Some(state.archive_owners.get(&owner).cloned().unwrap_or_else(|| FormerAddress::from(&volume.id))));
        let name = recorded.map(|recorded| recorded.volume.clone()).or(former.map(|receipt| receipt.volume));
        let name = name.unwrap_or_else(|| format!("{own}{}.{}", volume.id.name(), id.simple()));
        let identity = VolumeIdentity { owner: volume.id.clone(), archive: archive.clone() };
        let receipt = Receipt { volume: name.clone(), identity, origin: () };
        let opened = match catalog.entry(directory.as_str()).await? {
            Entry::Vacant(entry) if recorded.is_none() => entry.create(id, contents, &declared, receipt).await?,
            entry => entry.owned()?.assign(receipt).await?,
        };
        let targets = recorded.map_or_default(|recorded| recorded.storage.targets());
        let mounts = match (opened, volume.access) {
            (catalog::Volume::Data(_), Access::SingleMachine) if targets.len() > 1 =>
                return Err(refuse("is mounted on several machines. Place its programs on one of them before it takes `single-machine`".to_owned())),
            (catalog::Volume::Data(data), Access::SingleMachine) => Mounts::Single { folder: permitted(&data, due.as_ref()).await?, target: targets.into_iter().next() },
            (catalog::Volume::Data(data), Access::Shared) => Mounts::Several { folder: permitted(&data, due.as_ref()).await?, targets },
            (catalog::Volume::Versions(_), Access::Versions(_)) => match held {
                Some((_, mounts @ Mounts::Versions { .. })) => mounts.clone(),
                Some(_) | None => Mounts::Versions { targets, published: None },
            },
            (catalog::Volume::Data(_), Access::Versions(_)) => return Err(refuse("holds files that programs write. Give its versions a volume of their own".to_owned())),
            (catalog::Volume::Versions(_), Access::SingleMachine | Access::Shared) =>
                return Err(refuse("holds published versions, which no program writes to. Give those files a volume of their own".to_owned())),
        };
        Ok::<_, DeploymentError>(NamedVolume { volume: name, archive, storage: NamedStorage::Shared { filesystem: filesystem.clone(), directory: id, mounts } })
    };
    let opened = mount.catalog(machine, opening).await?;
    record(claim, &volume.id, opened).await
}

async fn permitted(data: &Data, due: Option<&Permissions>) -> Result<Uuid, VolumeError> {
    OptionFuture::from(due.map(|permissions| data.permit(permissions))).await.transpose()?;
    Ok(data.folder())
}

// --- [MACHINES]

pub(crate) async fn prepare(run: &Run, operator: &Operator<'_>, claim: &Claim, docker: &Docker, machine: &Machine, address: &Address) -> Result<(), DeploymentError> {
    let (state, project) = (claim.state(), &operator.project);
    let placed = Placed::at(&state, address)?;
    let mount = filesystems::mounted(&state, placed.filesystem, placed.on.name())?;
    if let Mounts::Single { target: Some(ComputeTarget::Machine(former)), .. } = placed.mounts
        && *former != placed.on
    {
        loop {
            match move_from(run, operator, claim, &placed, (machine, mount), former).await {
                Err(DeploymentError::Store(held @ StateFailure::Held { .. })) => tracing::info!(%address, reason = %held, "waits to take the volume from its former machine"),
                moved => break moved?,
            }
            sleep(PAUSE).await;
        }
    }
    if placed.is_exclusive() {
        hand(machine, mount, placed.directory, true).await?;
        lift_fence(operator, claim, &placed, address).await?;
    }
    connect(machine, mount, placed.directory, placed.is_exclusive()).await.map_err(|error| error.at(address.clone()))?;
    let name = &placed.recorded.volume;
    let observed = docker.ensure_volume(&project.namespace, project.volume(name.clone(), name, Some(volumes::directory(&link(placed.directory))?))).await?;
    claim
        .update(|next| {
            let volume = next.volumes.named.get_mut(placed.id).ok_or_else(|| refused(address, "left the state while it was mounted"))?;
            volume.storage.clone().mounted_on(placed.on.clone(), &observed).into_iter().for_each(|storage| volume.storage = storage);
            Ok(())
        })
        .await
}

pub(crate) async fn withdraw(operator: &Operator<'_>, claim: &Claim, docker: &Docker, machine: &Machine, address: &Address) -> Result<(), DeploymentError> {
    let state = claim.state();
    let placed = Placed::at(&state, address)?;
    docker.remove_volume(&placed.recorded.volume).await?;
    if matches!(placed.mounts, Mounts::Single { target: Some(target), .. } if *target == ComputeTarget::from(placed.on.clone())) {
        give(machine, filesystems::mounted(&state, placed.filesystem, placed.on.name())?, placed.directory, false).await?;
    }
    disconnect(machine, [placed.directory]).await?;
    let (id, on) = (placed.id, placed.on.name());
    let leaving = claim.update(|next| {
        if let Some(NamedVolume { storage: NamedStorage::Shared { mounts, .. }, .. }) = next.volumes.named.get_mut(id) {
            mounts.leave(on);
        }
        Ok::<_, DeploymentError>(())
    });
    leaving.await?;
    lift_fence(operator, claim, &placed, address).await
}

async fn lift_fence(operator: &Operator<'_>, claim: &Claim, placed: &Placed<'_>, address: &Address) -> Result<(), DeploymentError> {
    let (volume, on) = (Address::from(placed.id), placed.on.name());
    if claim.current().await?.condition(on).is_none_or(|condition| !condition.fences.contains_key(&volume)) {
        return Ok(());
    }
    let lifting = async |claim: &Claim| lift(claim, on, &BTreeSet::from([volume])).await;
    operator.briefly(claim, &Address::from(&placed.on).operation(), format_args!("settle {address}"), lifting).await
}

async fn move_from(run: &Run, operator: &Operator<'_>, claim: &Claim, placed: &Placed<'_>, (machine, mount): (&Machine, &Mount), former: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
    let (state, volume) = (claim.state(), Address::from(placed.id));
    let mounting = state.replicas.iter().filter(|(_, replicas)| replicas.members.values().any(|member| member.volumes.contains_key(placed.id))).map(|(workload, _)| workload.operation());
    let scope = Scope::write([Address::from(former).operation(), volume.operation()].into_iter().chain(mounting));
    let moving = async |holding: &Claim| {
        OptionFuture::from(state.retains_work(former.name()).then(|| hand(machine, mount, placed.directory, false))).await.transpose()?;
        let within = operation_timeout(&Address::from(former));
        fence(operator, holding, holding, former.name(), &BTreeSet::from([volume.clone()]), within).await.map(drop).map_err(|error| match error {
            FenceError::Failed(failure) => failure,
            unproven @ FenceError::Unproven { .. } => refused(&volume, unproven.to_string()),
        })?;
        hand(machine, mount, placed.directory, true).await
    };
    operator.claimed(run, scope, format_args!("move {volume} to {}", placed.on), moving).await?;
    claim
        .update(|next| {
            if let Some(NamedVolume { storage: NamedStorage::Shared { mounts: Mounts::Single { target, .. }, .. }, .. }) = next.volumes.named.get_mut(placed.id) {
                *target = Some(placed.on.clone().into());
            }
            Ok(())
        })
        .await
}

pub(crate) fn assigned(state: &Snapshot, on: &Id<{ Kind::Machine }>) -> BTreeMap<PathBuf, Assigned> {
    let here = ComputeTarget::from(on.clone());
    let assigned = state.volumes.named.values().filter_map(|volume| match &volume.storage {
        NamedStorage::Shared { filesystem, directory, mounts: Mounts::Single { target: Some(target), .. } } if *target == here => {
            let mount = filesystems::mounted(state, filesystem, on.name()).ok()?.clone();
            Some((link(*directory), Assigned { mount, directory: *directory }))
        }
        _ => None,
    });
    assigned.collect()
}

// --- [REMOVAL]

pub(crate) async fn delete(operator: &Operator<'_>, state: &Snapshot, volume: VolumeEntry<'_>, admit: impl AsyncFn() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    let Some((filesystem, (_, directory))) = volume.shared_filesystem().zip(volume.directory()) else { return Ok(()) };
    let deleting = async |machine: &Machine, mount: &Mount| {
        let removing = async |catalog: Catalog<Receipt<()>>| {
            let name = Owner::name(DIRECTORY, directory);
            let is_own = catalog.owner(&name).is_none_or(|stored| stored.volume == volume.name());
            is_own.ok_or_else(|| refused(&volume.owner(), format!("the directory of {} belongs to another volume", volume.name())))?;
            let removal = catalog.entry(name).await?.removal().await?;
            admit().await?;
            Ok::<_, DeploymentError>(removal.run().await?)
        };
        mount.catalog(machine, removing).await
    };
    filesystems::mounts::with_mount(operator, state, filesystem, deleting).await.map_err(|error| error.at(volume.owner()))
}

pub(crate) async fn leave(state: &Snapshot, docker: Option<&Docker>, (on, machine): (&Name, &Machine)) -> Result<(), DeploymentError> {
    let volumes = state.volumes.on(on).filter(|volume| volume.shared_filesystem().is_some()).collect::<Vec<_>>();
    let removing = async |docker: &Docker| join_all(volumes.iter().map(|volume| docker.remove_volume(volume.name()))).await;
    let removed = OptionFuture::from(docker.map(removing)).await.unwrap_or_default();
    DeploymentError::all(removed.into_iter().filter_map(Result::err).map(DeploymentError::from))?;
    let returned = volumes.iter().filter(|volume| volume.machine() == Some(on)).filter_map(|volume| Some((volume.shared_filesystem()?, volume.directory()?.1)));
    let returning = returned.map(async |(filesystem, directory)| give(machine, filesystems::mounted(state, filesystem, on)?, directory, false).await);
    DeploymentError::all(join_all(returning).await.into_iter().filter_map(Result::err))?;
    disconnect(machine, volumes.iter().filter_map(|volume| Some(volume.directory()?.1))).await
}

// --- [LINKS]

pub(crate) fn link(directory: Uuid) -> PathBuf { Path::new(LINKS).join(directory.to_string()) }

fn boot(directory: Uuid) -> PathBuf { PathBuf::from(format!("/etc/tmpfiles.d/zirbana-volume-{directory}.conf")) }

pub(crate) async fn connect(machine: &Machine, mount: &Mount, directory: Uuid, is_exclusive: bool) -> Result<(), DeploymentError> {
    if is_exclusive {
        give(machine, mount, directory, true).await?;
        let linked = Assigned { mount: mount.clone(), directory }.while_here(machine, async { Ok(()) }).await?;
        return linked.ok_or_else(|| DeploymentError::reported(FailureClass::Refused, "another machine has this volume, so no program starts with it here"));
    }
    let (link, files) = (link(directory), mount.directory(directory));
    let at_boot = Content::file(format!("L+ {} - - - - {}\n", link.display(), files.display()), 0o644);
    machine.root().place([(boot(directory), at_boot), (link, Content::Link(files))]).await?;
    Ok(())
}

pub(crate) async fn disconnect(machine: &Machine, directories: impl IntoIterator<Item = Uuid>) -> Result<(), DeploymentError> {
    machine.root().place(directories.into_iter().flat_map(|directory| [link(directory), boot(directory)]).map(|path| (path, Content::Absent))).await?;
    Ok(())
}

async fn give(machine: &Machine, mount: &Mount, directory: Uuid, is_here: bool) -> Result<(), DeploymentError> {
    let assigned = mount.volumes::<Receipt<()>>(machine).await?.remove(&directory).and_then(|listing| listing.folders.ok());
    let is_due = match assigned {
        Some(Folders::Data(folders)) => folders.machine.is_none() == is_here,
        Some(Folders::Versions(_)) | None => false,
    };
    OptionFuture::from(is_due.then(|| hand(machine, mount, directory, is_here))).await.unwrap_or(Ok(()))
}

async fn hand(machine: &Machine, mount: &Mount, directory: Uuid, is_here: bool) -> Result<(), DeploymentError> {
    let giving = async |catalog: Catalog<Receipt<()>>| {
        let catalog::Volume::Data(data) = catalog.entry(Owner::name(DIRECTORY, directory)).await?.owned()?.volume() else { return Ok(()) };
        if is_here { data.assign().await } else { data.unassign().await }
    };
    Ok(mount.catalog::<_, _, VolumeError>(machine, giving).await?)
}
