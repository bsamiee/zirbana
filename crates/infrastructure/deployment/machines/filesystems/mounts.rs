use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use sha2::digest::typenum::U16;
use sha2::{Digest, Sha256};
use zirbana::filesystem::{ExportLocation, Server};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_machine::Machine;
use zirbana_provisioning::desired::{Desired, ObservedState};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_reachability::paths::Encryption;
use zirbana_volumes::mounts::{Mount, Source};
use zirbana_volumes::{Authentication, Export, Host, MountRefusal, Network, Transport, Version};

use super::exports::identity;
use crate::DeploymentError;
use crate::changes::comparison::Field;
use crate::changes::observation::ResourceObservation;
use crate::containers::volumes::users;
use crate::errors::refused;
use crate::host::first_success;
use crate::network::connectivity::Connectivity;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::availability::Vacancy;
use crate::state::work::continuity::PausedWriters;
use crate::state::work::filesystems::{FilesystemMount, FilesystemServer, HostedFilesystem, MountStage, MountTarget, MountedFilesystem, Security, TlsIdentity, Unmount, UnmountStage};
use crate::state::work::steps::StepKind;
use crate::state::work::{Infrastructure, Receipt};

// --- [VALUES] --------------------------------------------------------------------------

const ROOT: &str = "/var/lib/zirbana/filesystems";

const PAUSE: Duration = Duration::from_secs(2);

// --- [TYPES] ---------------------------------------------------------------------------

struct Way {
    target: Option<Address>,
    export: Export,
}

impl Way {
    fn place(export: &Export) -> (String, Vec<String>) { (export.source().to_string(), export.options(NonZero::<u16>::MIN).collect()) }

    fn leads_to(&self, mount: &Mount) -> bool { matches!(&mount.source, Source::Nfs(export) if Self::place(export) == Self::place(&self.export)) }
}

impl From<Server<'_>> for FilesystemServer {
    fn from(server: Server<'_>) -> Self {
        match server {
            Server::Machine(on) => Self::Machine(on.clone()),
            Server::Supplier(_) => Self::Supplier,
            Server::External(location) => Self::External(location.clone()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATIONS]

pub(crate) fn changes(connectivity: &Connectivity<'_>) -> Vec<Desired<Infrastructure>> {
    let (environment, state) = (connectivity.environment, connectivity.state);
    let mounts = environment.shared_filesystems.iter().filter_map(|filesystem| Some((&filesystem.id, FilesystemServer::from(environment.filesystem_server(&filesystem.id)?))));
    let mounts = mounts.flat_map(|(filesystem, server)| connectivity.mounting(filesystem).into_iter().map(move |on| (filesystem.name(), FilesystemMount { on, server: server.clone() })));
    let mounts = mounts.map(|(filesystem, mount)| {
        let address = Address::from(StepKind::Mount(filesystem, mount.on.name()));
        Desired::supplied(address, Action::Create, mount.into())
    });
    let mounts = mounts.collect_vec();
    let leaving = state.records.iter().filter(|(_, record)| !record.is_vacant()).filter_map(|(address, _)| {
        let StepKind::Mount(_, on) = StepKind::of(address)? else { return None };
        let (filesystem, on) = (filesystem(address).ok()?, environment.machines.iter().find(|machine| machine.id.name() == on && state.retains_work(on))?.id.clone());
        let release = address.child(Segment::Release);
        let former = state.file_server(&filesystem).filter(|former| state.retains_work(former.name()));
        let is_moving = former.is_some_and(|former| matches!(environment.filesystem_server(&filesystem), Some(Server::Machine(server)) if server != former));
        let is_released = is_moving || state.record(&release).and_then(Record::open).is_some();
        let released = is_released.then(|| Desired::recorded(release, Unmount { on }.into()));
        let withdrawn = mounts.iter().all(|mount| mount.address != *address).then(|| Desired::withdrawn(address.clone()));
        Some(released.into_iter().chain(withdrawn))
    });
    let leaving = leaving.flatten().collect_vec();
    leaving.into_iter().chain(mounts).collect()
}

// --- [SERVERS]

fn ways(connectivity: &Connectivity<'_>, filesystem: &Id<{ Kind::SharedFilesystem }>, FilesystemMount { on, server }: &FilesystemMount) -> Result<Vec<Way>, DeploymentError> {
    let (state, address) = (connectivity.state, Address::from(filesystem));
    let leading = connectivity.mount_path(filesystem, on)?;
    let network = if leading.path.encryption() == Encryption::Mesh { Network::Mesh } else { Network::Open };
    let unknown = || refused(&address, "has no recorded export yet. A whole `apply` makes it");
    let direct = |export: Export| Way { target: None, export };
    Ok(match (server, leading.target) {
        (FilesystemServer::External(ExportLocation { path, .. }), _) => {
            let at = |version| Export { host: leading.host.clone(), path: path.to_string(), version, transport: Transport::Plain { network }, .. };
            [Version::V4_2, Version::V4_1].map(at).map(direct).into()
        }
        (FilesystemServer::Machine(_), _) => {
            let exported = state.export(&address).ok_or_else(unknown)?;
            let transport = match exported.work.security {
                Security::Mesh => Transport::Plain { network: Network::Mesh },
                Security::Mutual => Transport::Rpc { authentication: Authentication::Mutual, authority: None },
            };
            vec![direct(Export { host: leading.host, path: exported.disk.directory.display().to_string(), version: Version::V4_2, transport, .. })]
        }
        (FilesystemServer::Supplier, Some(target)) => {
            let export = state.outputs::<MountTarget>(&target).map(|target| target.details.export.clone()).ok_or_else(unknown)?;
            vec![Way { target: Some(target), export }]
        }
        (FilesystemServer::Supplier, None) => {
            let hosted = state.outputs::<HostedFilesystem>(&address).ok_or_else(unknown)?;
            hosted.details.exports.iter().filter(|export| export.host == leading.host).cloned().map(direct).collect()
        }
    })
}

fn path(state: &Snapshot, project: &str, filesystem: &Address) -> PathBuf {
    let recorded = state.mounts().find(|(address, ..)| filesystem.contains(address)).map(|(.., mount)| mount.path.clone());
    recorded.unwrap_or_else(|| Path::new(ROOT).join(hex::encode(Sha256::digest(format!("{project}\0{filesystem}")).split::<U16>().0)))
}

// --- [OBSERVATION]

pub(super) async fn observe(connectivity: &Connectivity<'_>, address: &Address, client: &Machine) -> Result<ResourceObservation, DeploymentError> {
    let state = connectivity.state;
    let Some((mounted, work)) = state.outputs::<FilesystemMount>(address).zip(state.work_of::<FilesystemMount>(address)) else { return Ok(ObservedState::Absent.into()) };
    let seen = mounted.mount.observe(client).await?;
    if seen.filesystem == Err(MountRefusal::Unresponsive) {
        return Ok(ObservedState::Unread(MountRefusal::Unresponsive.to_string()).into());
    }
    let export = mounted.mount.source.try_as_nfs_ref();
    let ways = ways(connectivity, &filesystem(address)?, work).unwrap_or_default();
    let next = ways.iter().find(|way| way.leads_to(&mounted.mount)).or(ways.first()).map(|way| way.export.source().to_string());
    let encryption = |encryption: Option<Authentication>| encryption.map_or_else(|| "none".to_owned(), |encryption| encryption.to_string());
    let expected = encryption(export.and_then(|export| export.transport.encryption()));
    let own = mounted.identity.as_ref().and_then(|_| identity(state, &work.on).ok()).map(|identity| TlsIdentity::from(&identity));
    let fields = [
        Field::of("mounted", true, true, seen.filesystem.is_ok()),
        Field::of("persistent", true, true, seen.persists),
        Field::of("address", next, export.map(|export| export.source().to_string()), ()),
        Field::of("encryption", &expected, &expected, seen.filesystem.is_ok().then(|| encryption(seen.encryption))),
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
    let work = step.change.work_of::<FilesystemMount>().ok_or_else(|| refused(address, "names no mount"))?;
    let (filesystem, release) = (&filesystem(address)?, &address.child(Segment::Release));
    let recorded = step.outputs_of::<FilesystemMount>().cloned();
    let (mounted, paused) = match step.request.receipt_of::<FilesystemMount>().cloned() {
        Some(MountStage::Starting { mounted, paused }) => (*mounted, Some(paused)),
        receipt => {
            while work.server.try_as_machine_ref().is_some()
                && let Vacancy::Waiting { reason } = step.bounded(claimed.admit_client(connectivity, filesystem, &work.on)).await??
            {
                tracing::info!(%address, reason, "waits for the server of its files");
                step.pause(PAUSE, &reason).await?;
            }
            let ways = ways(connectivity, filesystem, work)?;
            let (kept, others): (Vec<_>, Vec<_>) = ways.into_iter().partition(|way| recorded.as_ref().is_some_and(|recorded| way.leads_to(&recorded.mount)));
            let former = recorded.filter(|_| kept.is_empty());
            let released = state.outputs::<Unmount>(release).cloned();
            let paused = match (receipt, released) {
                (Some(MountStage::Remounting(paused)), _) => Some(paused),
                (receipt, None) if former.is_some() || matches!(receipt, Some(MountStage::Stopping(_))) => {
                    let earlier = if let Some(MountStage::Stopping(paused)) = receipt { paused } else { PausedWriters::default() };
                    let paused = halt(claimed, filesystem, &work.on, MountStage::Stopping, earlier, step).await?;
                    step.submit(MountStage::Remounting(paused.clone())).await?;
                    Some(paused)
                }
                (_, released) => {
                    step.submit(MountStage::Mounting).await?;
                    released
                }
            };
            detach(client, former.as_ref().map(|former| &former.mount), step).await?;
            let path = path(state, &claimed.project.name, &filesystem.into());
            let mounted = share(client, &path, kept.into_iter().chain(others), state, &work.on, step).await?;
            if let Some(paused) = &paused {
                step.submit(MountStage::Starting { mounted: Box::new(mounted.clone()), paused: paused.clone() }).await?;
            }
            (mounted, paused)
        }
    };
    if let Some(paused) = paused {
        claimed.claim.forget(release).await?;
        step.bounded(users::start(claimed, client, filesystem, &mounted.mount, &work.on, &paused)).await??;
    }
    Ok(Outputs::of::<FilesystemMount>(mounted))
}

async fn share(
    client: &Machine,
    path: &Path,
    ways: impl Iterator<Item = Way>,
    state: &Snapshot,
    on: &Id<{ Kind::Machine }>,
    step: &Step<'_, Infrastructure, DeploymentError>,
) -> Result<MountedFilesystem, DeploymentError> {
    let shared = first_success(ways, async |Way { target, export }| {
        let identity = matches!(export.transport, Transport::Rpc { authentication: Authentication::Mutual, .. }).then(|| identity(state, on)).transpose()?;
        let address = match &export.host {
            Host::Ipv4(address) => Some(IpAddr::V4(*address)),
            Host::Ipv6(address) => Some(IpAddr::V6(*address)),
            Host::Domain(_) => None,
        };
        let (mount, usage) = step.bounded(Mount::share(client, path, export, identity.as_ref(), step.remaining()?)).await??;
        Ok(MountedFilesystem { mount, address, target, identity: identity.as_ref().map(TlsIdentity::from), capacity_bytes: usage.capacity_bytes })
    });
    shared.await?.ok_or_else(|| refused(&step.change.address, "finds no export of this filesystem that it could mount"))
}

// --- [RELEASES]

pub(crate) async fn unmount(claimed: &Claimed<'_>, client: &Machine, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let address = &step.change.address;
    let Unmount { on } = step.change.work_of::<Unmount>().ok_or_else(|| refused(address, "names no mount to release"))?;
    let filesystem = &filesystem(address)?;
    let earlier = step.request.receipt_of::<Unmount>().map(|UnmountStage::Stopping(paused)| paused).or_else(|| step.outputs_of::<Unmount>()).cloned().unwrap_or_default();
    let paused = halt(claimed, filesystem, on, UnmountStage::Stopping, earlier, step).await?;
    detach(client, claimed.state().shared_mount(filesystem, on.name()).ok(), step).await?;
    Ok(Outputs::of::<Unmount>(paused))
}

pub(crate) async fn release(client: &Machine, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    detach(client, step.outputs_of::<FilesystemMount>().map(|mounted| &mounted.mount), step).await.map(|()| Outputs::default())
}

async fn detach(client: &Machine, mount: Option<&Mount>, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
    let Some(mount) = mount else { return Ok(()) };
    Ok(step.bounded(mount.release(client, step.remaining()?)).await??)
}

async fn halt<Stage: Into<Receipt>>(
    claimed: &Claimed<'_>,
    filesystem: &Id<{ Kind::SharedFilesystem }>,
    on: &Id<{ Kind::Machine }>,
    stage: impl FnOnce(PausedWriters) -> Stage,
    earlier: PausedWriters,
    step: &mut Step<'_, Infrastructure, DeploymentError>,
) -> Result<PausedWriters, DeploymentError> {
    let paused = step.bounded(users::running(claimed, filesystem, on, earlier)).await??;
    step.submit(stage(paused.clone())).await?;
    while let Vacancy::Waiting { reason } = step.bounded(users::stop(claimed, on, &paused)).await?? {
        tracing::info!(address = %step.change.address, reason, "waits until no program uses the mount");
        step.pause(PAUSE, &reason).await?;
    }
    Ok(paused)
}

fn filesystem(address: &Address) -> Result<Id<{ Kind::SharedFilesystem }>, DeploymentError> {
    match address.segments() {
        [Segment::SharedFilesystem(filesystem), ..] => Ok(Id::try_from(filesystem.clone())?),
        _ => Err(refused(address, "names no shared filesystem")),
    }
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
        let standing = self.environment.machines.iter().filter(|machine| state.retains_work(machine.id.name()) && state.is_mounted(filesystem, machine.id.name()));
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
