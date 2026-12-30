use core::net::IpAddr;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use serde_json::json;
use sha2::digest::typenum::U16;
use sha2::{Digest, Sha256};
use zirbana::filesystem::{ExportLocation, Server};
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_machine::Machine;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_reachability::paths::Encryption;
use zirbana_volumes::mounts::{self, Mount, Source};
use zirbana_volumes::{Authentication, Export, Host, MountRefusal, Network, Transport, Version};

use super::exports::{admit, identity};
use super::{mounted, server, stands};
use crate::DeploymentError;
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::changes::{DesiredAction, DesiredChange};
use crate::containers::volumes::users;
use crate::continuity::replacement::Machines;
use crate::errors::refused;
use crate::host::Run;
use crate::network::connectivity::Connectivity;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::availability::Vacancy;
use crate::state::work::continuity::PausedWriters;
use crate::state::work::filesystems::{
    DiskExport, FilesystemMount, FilesystemServer, HostedFilesystem, MountStage, MountTarget, MountedFilesystem, Security, StoppingWriters, TlsIdentity, Unmount, UnmountedFilesystem,
};
use crate::state::work::{Infrastructure, Receipt, Resource, Settled, Work};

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

pub(crate) fn changes(connectivity: &Connectivity<'_>) -> Vec<DesiredChange> {
    let Connectivity { environment, state, .. } = connectivity;
    let recorded = state.records.iter().filter(|(_, record)| !record.is_vacant()).filter_map(|(address, _)| match address.segments() {
        [Segment::SharedFilesystem(filesystem), Segment::Machine(on)] => {
            let on = environment.machines.iter().find(|machine| machine.id.name() == on && state.retains_work(on))?;
            Some((address, Id::<{ Kind::SharedFilesystem }>::try_from(filesystem.clone()).ok()?, &on.id))
        }
        _ => None,
    });
    let recorded = recorded.collect_vec();
    let mounts = environment.shared_filesystems.iter().filter_map(|filesystem| Some((&filesystem.id, FilesystemServer::from(environment.filesystem_server(&filesystem.id)?))));
    let mounts = mounts.flat_map(|(filesystem, server)| {
        connectivity.mounting(filesystem).into_iter().map(move |on| {
            let address = Address::from(filesystem).child(Segment::Machine(on.name().clone()));
            DesiredChange::new(address, DesiredAction::Supplied(Action::Create), FilesystemMount { on, server: server.clone() }.into())
        })
    });
    let mounts = mounts.collect_vec();
    let released = recorded.iter().filter(|(address, filesystem, _)| {
        let is_open = state.record(&address.child(Segment::Release)).and_then(Record::open).is_some();
        let former = server(state, filesystem).filter(|former| state.retains_work(former.name()));
        is_open || former.is_some_and(|former| matches!(environment.filesystem_server(filesystem), Some(Server::Machine(on)) if on != former))
    });
    let released = released.map(|(address, _, on)| DesiredChange::new(address.child(Segment::Release), DesiredAction::Recorded, Unmount { on: (*on).clone() }.into()));
    let left = recorded.iter().filter(|(address, ..)| mounts.iter().all(|mount| mount.address != **address));
    let left = left.map(|(address, ..)| DesiredChange::new((*address).clone(), DesiredAction::Withdrawn, Work::None));
    released.chain(left).collect_vec().into_iter().chain(mounts).collect()
}

fn filesystem(address: &Address) -> Result<Id<{ Kind::SharedFilesystem }>, DeploymentError> {
    match address.segments() {
        [Segment::SharedFilesystem(filesystem), ..] => Ok(Id::try_from(filesystem.clone())?),
        _ => Err(refused(address, "names no shared filesystem")),
    }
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
            let (export, exported) = state.work(&address).and_then(DiskExport::work).zip(state.outputs::<DiskExport>(&address)).ok_or_else(unknown)?;
            let transport = match export.security {
                Security::Mesh => Transport::Plain { network: Network::Mesh },
                Security::Mutual => Transport::Rpc { authentication: Authentication::Mutual, authority: None },
            };
            vec![direct(Export { host: leading.host, path: exported.directory.display().to_string(), version: Version::V4_2, transport, .. })]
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
    let recorded = state.records.iter().filter(|(address, _)| address.root() == filesystem.root()).find_map(|(_, record)| record.outputs_of::<FilesystemMount>());
    recorded.map_or_else(|| Path::new(ROOT).join(hex::encode(Sha256::digest(format!("{project}\0{filesystem}")).split::<U16>().0)), |mounted| mounted.mount.path.clone())
}

// --- [OBSERVATION]

pub(crate) async fn observe(connectivity: &Connectivity<'_>, address: &Address, client: &Machine) -> Result<ResourceObservation, DeploymentError> {
    let state = connectivity.state;
    let Some((mounted, work)) = state.outputs::<FilesystemMount>(address).zip(state.work(address).and_then(FilesystemMount::work)) else { return Ok(ObservedState::Absent.into()) };
    let seen = mounted.mount.observe(client).await?;
    if seen.filesystem == Err(MountRefusal::Unresponsive) {
        return Ok(ObservedState::Unread(MountRefusal::Unresponsive.to_string()).into());
    }
    let present = |value: serde_json::Value| Reading::from(value);
    let export = if let Source::Nfs(export) = &mounted.mount.source { Some(export) } else { None };
    let ways = ways(connectivity, &filesystem(address)?, work).unwrap_or_default();
    let next = ways.iter().find(|way| way.leads_to(&mounted.mount)).or(ways.first()).map(|way| Way::place(&way.export).0);
    let encryption = |encryption: Option<Authentication>| present(json!(encryption.map_or_else(|| "none".to_owned(), |encryption| encryption.to_string())));
    let expected = || encryption(export.and_then(|export| export.transport.encryption()));
    let standing = seen.filesystem.is_ok().then(|| Field::compared("encryption", [expected(), expected(), encryption(seen.encryption)])).flatten();
    let own = mounted.identity.as_ref().zip(identity(state, &work.on).ok().map(|identity| TlsIdentity::from(&identity)));
    let digest = |authorities: &str| present(json!(hex::encode(Sha256::digest(authorities))));
    let identities = own.into_iter().flat_map(|(recorded, current)| {
        [
            Field::compared("certificate", [present(json!(current.certificate)), present(json!(recorded.certificate)), Reading::Unknown]),
            Field::compared("authorities", [digest(&current.authorities), digest(&recorded.authorities), Reading::Unknown]),
        ]
    });
    let fields = [
        Field::compared("mounted", [present(json!(true)), present(json!(true)), present(json!(seen.filesystem.is_ok()))]),
        Field::compared("persistent", [present(json!(true)), present(json!(true)), present(json!(seen.persists))]),
        Field::compared("address", [Reading::known(next), Reading::known(export.map(|export| Way::place(export).0)), Reading::Unknown]),
        standing,
    ];
    let fields = fields.into_iter().chain(identities).flatten().collect_vec();
    let state = fields.iter().map(|field| field.name.clone()).collect::<BTreeSet<_>>().into();
    Ok(ResourceObservation { state, fields: [(None, fields)].into(), .. })
}

// --- [MOUNTS]

pub(crate) async fn mount(
    run: &Run,
    machines: &Machines<'_>,
    client: &Machine,
    connectivity: &Connectivity<'_>,
    step: &mut Step<'_, Infrastructure, DeploymentError>,
) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let (address, state) = (&step.change.address, connectivity.state);
    let work = FilesystemMount::work(&step.change.work).ok_or_else(|| refused(address, "names no mount"))?;
    let (filesystem, release) = (&filesystem(address)?, &address.child(Segment::Release));
    let recorded = step.outputs_of::<FilesystemMount>().cloned();
    let (mounted, paused) = match step.receipt().and_then(FilesystemMount::receipt).cloned() {
        Some(MountStage::Starting { mounted, paused }) => (*mounted, Some(paused)),
        receipt => {
            while work.server.try_as_machine_ref().is_some()
                && let Vacancy::Waiting { reason } = step.bounded(admit(machines.operator, machines.claim, connectivity, filesystem, &work.on)).await??
            {
                tracing::info!(%address, reason, "waits for the server of its files");
                step.pause(PAUSE, &reason).await?;
            }
            let ways = ways(connectivity, filesystem, work)?;
            let (kept, others): (Vec<_>, Vec<_>) = ways.into_iter().partition(|way| recorded.as_ref().is_some_and(|recorded| way.leads_to(&recorded.mount)));
            let former = recorded.filter(|_| kept.is_empty());
            let released = state.outputs::<Unmount>(release).map(|released| released.paused.clone());
            let paused = match (receipt, released) {
                (Some(MountStage::Remounting(paused)), _) => Some(paused),
                (receipt, None) if former.is_some() => {
                    let earlier = if let Some(MountStage::Stopping(paused)) = receipt { paused } else { PausedWriters::default() };
                    let paused = halt(run, machines, (filesystem, &work.on), MountStage::Stopping, earlier, step).await?;
                    step.submit(MountStage::Remounting(paused.clone())).await?;
                    Some(paused)
                }
                (_, released) => {
                    step.submit(MountStage::Mounting).await?;
                    released
                }
            };
            if let Some(former) = former {
                step.bounded(former.mount.release(client, step.remaining()?)).await??;
            }
            let path = path(state, &machines.operator.project.name, &filesystem.into());
            let mounted = share(client, &path, kept.into_iter().chain(others), (state, &work.on), step).await?;
            if let Some(paused) = &paused {
                step.submit(MountStage::Starting { mounted: Box::new(mounted.clone()), paused: paused.clone() }).await?;
            }
            (mounted, paused)
        }
    };
    if let Some(paused) = paused {
        let forgetting = machines.claim.update(|next| {
            next.records.remove(release);
            Ok::<_, DeploymentError>(())
        });
        forgetting.await?;
        step.bounded(users::start(run, machines, (filesystem, &mounted.mount), &work.on, &paused)).await??;
    }
    Ok(FilesystemMount::complete(mounted, ()))
}

async fn share(
    client: &Machine,
    path: &Path,
    ways: impl Iterator<Item = Way>,
    (state, on): (&Snapshot, &Id<{ Kind::Machine }>),
    step: &Step<'_, Infrastructure, DeploymentError>,
) -> Result<MountedFilesystem, DeploymentError> {
    let mut sharing = pin!(stream::iter(ways).then(async |Way { target, export }| {
        let identity = matches!(export.transport, Transport::Rpc { authentication: Authentication::Mutual, .. }).then(|| identity(state, on)).transpose()?;
        let address = match &export.host {
            Host::Ipv4(address) => Some(IpAddr::V4(*address)),
            Host::Ipv6(address) => Some(IpAddr::V6(*address)),
            Host::Domain(_) => None,
        };
        let (mount, usage) = step.bounded(Mount::share(client, path, export, identity.as_ref(), step.remaining()?)).await??;
        Ok::<_, DeploymentError>(MountedFilesystem { mount, address, target, identity: identity.as_ref().map(TlsIdentity::from), capacity_bytes: usage.capacity_bytes })
    }));
    let mut failures = Vec::new();
    while let Some(shared) = sharing.next().await {
        match shared {
            Ok(mounted) => return Ok(mounted),
            Err(failure) => failures.push(failure),
        }
    }
    DeploymentError::all(failures)?;
    Err(refused(&step.change.address, "finds no export of this filesystem that it could mount"))
}

// --- [RELEASES]

pub(crate) async fn unmount(run: &Run, machines: &Machines<'_>, client: &Machine, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let address = &step.change.address;
    let Unmount { on } = Unmount::work(&step.change.work).ok_or_else(|| refused(address, "names no mount to release"))?;
    let filesystem = &filesystem(address)?;
    let stopping = step.receipt().and_then(Unmount::receipt).map(|StoppingWriters(paused)| paused.clone());
    let earlier = stopping.or_else(|| step.outputs_of::<Unmount>().map(|released| released.paused.clone()));
    let paused = halt(run, machines, (filesystem, on), StoppingWriters, earlier.unwrap_or_default(), step).await?;
    let state = machines.claim.state();
    let mount = mounted(&state, filesystem, on.name()).ok();
    let releasing = mount.map(|mount| step.remaining().map(|within| step.bounded(mount.release(client, within)))).transpose()?;
    OptionFuture::from(releasing).await.transpose()?.transpose()?;
    Ok(Unmount::complete(UnmountedFilesystem { paused }, ()))
}

pub(crate) async fn release(client: &Machine, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let mount = step.outputs_of::<FilesystemMount>().map(|mounted| &mounted.mount);
    let releasing = mount.map(|mount| step.remaining().map(|within| step.bounded(mount.release(client, within)))).transpose()?;
    OptionFuture::from(releasing).await.transpose()?.transpose()?;
    Ok(Outputs::default())
}

async fn halt<Stage: Into<Receipt>>(
    run: &Run,
    machines: &Machines<'_>,
    (filesystem, on): (&Id<{ Kind::SharedFilesystem }>, &Id<{ Kind::Machine }>),
    stage: impl FnOnce(PausedWriters) -> Stage,
    earlier: PausedWriters,
    step: &mut Step<'_, Infrastructure, DeploymentError>,
) -> Result<PausedWriters, DeploymentError> {
    let paused = step.bounded(users::running(machines, filesystem, on.name(), earlier)).await??;
    step.submit(stage(paused.clone())).await?;
    while let Vacancy::Waiting { reason } = step.bounded(users::stop(run, machines, on, &paused)).await?? {
        tracing::info!(address = %step.change.address, reason, "waits until no program uses the mount");
        step.pause(PAUSE, &reason).await?;
    }
    Ok(paused)
}

pub(crate) fn standing<'state>(state: &'state Snapshot, on: &Name) -> impl Iterator<Item = &'state Mount> {
    let here = state.records.iter().filter(move |(address, _)| matches!(address.segments(), [Segment::SharedFilesystem(_), Segment::Machine(machine)] if machine == on));
    here.filter_map(|(_, record)| Some(&record.outputs_of::<FilesystemMount>()?.mount))
}

pub(crate) async fn leave(state: &Snapshot, (on, machine): (&Name, &Machine), within: Duration) -> Result<(), DeploymentError> { Ok(mounts::release(machine, standing(state, on), within).await?) }

// --- [USE]

pub(crate) async fn with_mount<T>(
    operator: &Operator<'_>,
    state: &Snapshot,
    filesystem: &Id<{ Kind::SharedFilesystem }>,
    work: impl AsyncFnOnce(&Machine, &Mount) -> Result<T, DeploymentError>,
) -> Result<T, DeploymentError> {
    let address = Address::from(filesystem);
    let environment = operator.environment.ok_or_else(|| DeploymentError::Unplanned { name: operator.name() })?;
    let (connections, serving) = (operator.connections(environment), server(state, filesystem));
    let standing = environment.machines.iter().filter(|machine| state.retains_work(machine.id.name()) && stands(state, filesystem, machine.id.name()));
    let standing = standing.sorted_by_key(|machine| serving != Some(&machine.id));
    let mut answering = pin!(stream::iter(standing).then(async |declared| {
        let mount = mounted(state, filesystem, declared.id.name())?;
        let machine = Machine::from(connections.client(declared, state).await?);
        let seen = mount.observe(&machine).await?;
        seen.filesystem.map_err(|refusal| refused(&address, format!("cannot be used on {}, as {refusal}", declared.id)))?;
        Ok::<_, DeploymentError>((machine, mount))
    }));
    let mut failures = Vec::new();
    while let Some(answered) = answering.next().await {
        match answered {
            Ok((machine, mount)) => return work(&machine, mount).await,
            Err(failure) => failures.push(failure),
        }
    }
    DeploymentError::all(failures)?;
    Err(refused(&address, "is mounted on no machine. A whole `apply` mounts it where a program uses one of its volumes"))
}
