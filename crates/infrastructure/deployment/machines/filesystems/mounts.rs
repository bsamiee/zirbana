use core::time::Duration;
use std::path::PathBuf;

use futures::future::OptionFuture;
use itertools::Itertools;
use sha2::digest::typenum::U16;
use sha2::{Digest, Sha256};
use zirbana::filesystem::Server;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_machine::Machine;
use zirbana_provisioning::desired::{Desired, ObservedState};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Cause, Next, Undo, Until, Withdrawal};
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::{Authentication, MountRefusal};

use super::exports::identity;
use crate::DeploymentError;
use crate::changes::comparison::Field;
use crate::changes::observation::ResourceObservation;
use crate::containers::volumes::users;
use crate::errors::refused;
use crate::host::first_success;
use crate::host::paths::{EngineHome, Location};
use crate::network::connectivity::Connectivity;
use crate::network::connectivity::filesystems::MountPath;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::work::Infrastructure;
use crate::state::work::continuity::PausedWriters;
use crate::state::work::filesystems::{FilesystemMount, MountStage, MountedFilesystem, TlsIdentity, Unmount, UnmountStage};
use crate::state::work::steps::StepKind;

// --- [VALUES] --------------------------------------------------------------------------

const PAUSE: Duration = Duration::from_secs(2);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATIONS]

pub(crate) fn changes(connectivity: &Connectivity<'_>) -> Vec<Desired<Infrastructure>> {
    let (environment, state) = (connectivity.environment, connectivity.state);
    let mounts = environment.shared_filesystems.iter().filter_map(|filesystem| Some((&filesystem.id, environment.filesystem_server(&filesystem.id)?)));
    let mounts = mounts.flat_map(|(filesystem, server)| connectivity.mounting(filesystem).into_iter().map(move |on| (filesystem.name(), FilesystemMount { on, server: server.clone() })));
    let mounts = mounts.map(|(filesystem, mount)| {
        let address = Address::from(StepKind::Mount(filesystem, mount.on.name()));
        Desired::supplied(address, Action::Create, mount.into())
    });
    let mounts = mounts.collect_vec();
    let leaving = state.occupied().filter_map(|address| {
        let StepKind::Mount(_, on) = StepKind::of(address)? else { return None };
        let (filesystem, on) = (Id::try_from(&address.owner()).ok()?, environment.machines.iter().find(|machine| machine.id.name() == on && state.target(on).retains_work())?.id.clone());
        let release = address.child(Segment::Release);
        let former = state.file_server(&filesystem).filter(|former| state.target(former.name()).retains_work());
        let is_moving = former.is_some_and(|former| matches!(environment.filesystem_server(&filesystem), Some(Server::Machine(server)) if server != *former));
        let is_released = is_moving || state.open(&release).is_some();
        let released = is_released.then(|| Desired::recorded(release, Unmount { on }.into()));
        let withdrawn = mounts.iter().all(|mount| mount.address != *address).then(|| Desired::withdrawn(address.clone()));
        Some(released.into_iter().chain(withdrawn))
    });
    let leaving = leaving.flatten().collect_vec();
    leaving.into_iter().chain(mounts).collect()
}

fn path(state: &Snapshot, project: &str, filesystem: &Address) -> PathBuf {
    let recorded = state.mounts().find(|(address, ..)| filesystem.contains(address)).map(|(.., mount)| mount.path.clone());
    recorded.unwrap_or_else(|| EngineHome::System.path(Location::Filesystems).join(hex::encode(Sha256::digest(format!("{project}\0{filesystem}")).split::<U16>().0)))
}

// --- [OBSERVATION]

pub(super) async fn observe(connectivity: &Connectivity<'_>, address: &Address, client: &Machine) -> Result<ResourceObservation, DeploymentError> {
    let state = connectivity.state;
    let Some((mounted, work)) = state.outputs::<FilesystemMount>(address).zip(state.work_of::<FilesystemMount>(address)) else { return Ok(ObservedState::Absent.into()) };
    let seen = mounted.mount.observe(client).await?;
    if seen.filesystem == Err(MountRefusal::Unresponsive) {
        return Ok(ObservedState::Unread(MountRefusal::Unresponsive.to_string()).into());
    }
    let next = connectivity.mount_path(&Id::try_from(&address.owner())?, &work.on).ok().and_then(|leading| Some(leading.export?.source().to_string()));
    let own = mounted.identity.as_ref().and_then(|_| identity(state, &work.on).ok()).map(|identity| TlsIdentity::from(&identity));
    let fields = [
        Field::of("mounted", true, true, seen.filesystem.is_ok()),
        Field::of("persistent", true, true, seen.persists),
        Field::of("address", next, mounted.mount.source.try_as_nfs_ref().map(|export| export.source().to_string()), ()),
    ];
    Ok(ResourceObservation::compared(fields.into_iter().flatten().chain(TlsIdentity::compared(own.as_ref(), mounted.identity.as_ref()))))
}

// --- [MOUNTS]

pub(crate) async fn mount(
    claimed: &Claimed<'_>,
    client: &Machine,
    connectivity: &Connectivity<'_>,
    step: &mut Step<'_, Infrastructure, DeploymentError>,
) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let (address, state) = (&step.change.address, connectivity.state);
    let work = step.work::<FilesystemMount>()?;
    let (filesystem, release) = (&Id::try_from(&address.owner())?, &address.child(Segment::Release));
    let released = state.outputs::<Unmount>(release).cloned();
    let performing = async |step: &mut Step<'_, Infrastructure, DeploymentError>, stage| match stage {
        MountStage::Mounting(paused) => {
            let admitting = work.server.try_as_machine_ref().map(|_| claimed.admit_client(connectivity, filesystem, &work.on));
            let admitted = step.bounded(OptionFuture::from(admitting)).await?.transpose().map(drop);
            if let Some(reason) = DeploymentError::waited(admitted)? {
                return Ok(Next::Wait { stage: MountStage::Mounting(paused), until: Until::After(PAUSE), reason: reason.to_string() });
            }
            let MountPath { export, target, .. } = connectivity.mount_path(filesystem, &work.on)?;
            let export = export.ok_or_else(|| refused(&filesystem.into(), "has no recorded export yet. A whole `apply` makes it"))?;
            let is_mutual = export.transport.encryption() == Some(Authentication::Mutual);
            let identity = is_mutual.then(|| identity(state, &work.on)).transpose()?;
            let former = step.record.outputs_of::<FilesystemMount>().map(|former| &former.mount).filter(|former| !former.shows(&export));
            let paused = paused.or_else(|| released.clone());
            if former.is_some() && paused.is_none() {
                return Ok(Next::Stage(MountStage::Stopping(PausedWriters::default())));
            }
            detach(client, former, step).await?;
            let path = path(state, &claimed.project.name, &filesystem.into());
            let (mount, _) = step.bounded(Mount::share(client, &path, export, identity.as_ref(), step.remaining()?)).await??;
            let mounted = MountedFilesystem { mount, target, identity: identity.as_ref().map(TlsIdentity::from) };
            Ok(match paused {
                Some(paused) => Next::Stage(MountStage::Starting { mounted: Box::new(mounted), paused }),
                None => Next::Complete(mounted),
            })
        }
        MountStage::Stopping(paused) => halt(claimed, filesystem, &work.on, paused, MountStage::Stopping, |paused| Next::Stage(MountStage::Mounting(Some(paused))), step).await,
        MountStage::Starting { mounted, paused } => {
            claimed.claim.forget(release).await?;
            step.bounded(users::start(claimed, client, filesystem, &mounted.mount, &work.on, &paused)).await??;
            Ok(Next::Complete(*mounted))
        }
    };
    let undo = |_, cause: Cause<'_, DeploymentError>| match cause {
        Cause::Withdrawn(Withdrawal::Superseded) => Undo::Nothing,
        Cause::Withdrawn(Withdrawal::Requested(_)) | Cause::Failed(_) => Undo::Irreversible,
    };
    let paused = match superseded(step).cloned() {
        Some(MountStage::Starting { mounted, paused }) => {
            detach(client, Some(&mounted.mount), step).await?;
            Some(paused)
        }
        Some(MountStage::Stopping(paused)) => Some(paused),
        Some(MountStage::Mounting(paused)) => paused,
        None => None,
    };
    step.patience = Some(step.remaining()?);
    step.proceed(MountStage::Mounting(paused), performing, undo).await.map(Outputs::of::<FilesystemMount>)
}

// --- [RELEASES]

pub(crate) async fn unmount(claimed: &Claimed<'_>, client: &Machine, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let address = &step.change.address;
    let Unmount { on } = step.work::<Unmount>()?;
    let filesystem = &Id::try_from(&address.owner())?;
    let first = UnmountStage::Stopping(step.record.outputs_of::<Unmount>().cloned().unwrap_or_default());
    let performing =
        async |step: &mut Step<'_, Infrastructure, DeploymentError>, UnmountStage::Stopping(paused)| halt(claimed, filesystem, on, paused, UnmountStage::Stopping, Next::Complete, step).await;
    step.patience = Some(step.remaining()?);
    let paused = step.proceed(first, performing, |_, _| Undo::Irreversible).await?;
    detach(client, claimed.state().shared_mount(filesystem, on.name()).ok(), step).await?;
    Ok(Outputs::of::<Unmount>(paused))
}

pub(crate) async fn release(client: &Machine, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let recorded = || step.record.outputs_of::<FilesystemMount>().map(|mounted| &mounted.mount);
    let mount = if let Some(MountStage::Starting { mounted, .. }) = superseded(step) { Some(&mounted.mount) } else { recorded() };
    detach(client, mount, step).await.map(|()| Outputs::default())
}

fn superseded<'step>(step: &'step Step<'_, Infrastructure, DeploymentError>) -> Option<&'step MountStage> {
    step.record.last().filter(|request| request.rejection().is_some())?.receipt_of::<FilesystemMount>()
}

async fn detach(client: &Machine, mount: Option<&Mount>, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
    let Some(mount) = mount else { return Ok(()) };
    Ok(step.bounded(mount.release(client, step.remaining()?)).await??)
}

async fn halt<Stage, Outcome>(
    claimed: &Claimed<'_>,
    filesystem: &Id<{ Kind::SharedFilesystem }>,
    on: &Id<{ Kind::Machine }>,
    paused: PausedWriters,
    stopping: impl FnOnce(PausedWriters) -> Stage,
    halted: impl FnOnce(PausedWriters) -> Next<Stage, Outcome>,
    step: &Step<'_, Infrastructure, DeploymentError>,
) -> Result<Next<Stage, Outcome>, DeploymentError> {
    let running = step.bounded(users::running(claimed, filesystem, on, paused.clone())).await??;
    if running != paused {
        return Ok(Next::Stage(stopping(running)));
    }
    Ok(match DeploymentError::waited(step.bounded(users::stop(claimed, on, &paused)).await?)? {
        Some(reason) => Next::Wait { stage: stopping(paused), until: Until::After(PAUSE), reason: reason.to_string() },
        None => halted(paused),
    })
}

// --- [USE]

impl Operator<'_> {
    pub(crate) async fn with_mount<T>(
        &self,
        state: &Snapshot,
        filesystem: &Id<{ Kind::SharedFilesystem }>,
        work: impl AsyncFnOnce(&Machine, &Mount) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let address = Address::from(filesystem);
        let serving = state.file_server(filesystem);
        let standing = self.environment.machines.iter().filter(|machine| state.target(machine.id.name()).retains_work() && state.is_mounted(filesystem, machine.id.name()));
        let standing = standing.sorted_by_key(|machine| serving != Some(&machine.id));
        let answering = first_success(standing, async |declared| {
            let mount = state.shared_mount(filesystem, declared.id.name())?;
            let machine = Machine::from(self.client(declared, state).await?);
            let seen = mount.observe(&machine).await?;
            seen.filesystem.map_err(|refusal| refused(&address, format!("cannot be used on {}, as {refusal}", declared.id)))?;
            Ok((machine, mount))
        });
        let (machine, mount) = answering.await?.ok_or_else(|| refused(&address, "is mounted on no machine. A whole `apply` mounts it where a program uses one of its volumes"))?;
        work(&machine, mount).await
    }
}
