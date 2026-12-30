use core::iter;
use core::net::IpAddr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::PathBuf;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeSet, NonEmptyIterator};
use serde_json::json;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::filesystem::{Server, SharedFilesystem};
use zirbana::machine::Machine;
use zirbana::machine::assets::Disk;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_certificates::Trust;
use zirbana_machine::commands::shell;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_ssh::Client;
use zirbana_state::StateFailure;
use zirbana_volumes::handshake::{self, Identity};
use zirbana_volumes::server::{self, Access, Exclusion, Exports, State};
use zirbana_volumes::{Host, Network, mounts};

use crate::DeploymentError;
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::changes::{DesiredAction, DesiredChange, machine_address, operation_timeout};
use crate::errors::refused;
use crate::machines::configuration;
use crate::machines::hosts::Facts;
use crate::machines::storage::filesystems;
use crate::network::connectivity::Connectivity;
use crate::operator::Operator;
use crate::state::availability::{Evidence, Vacancy};
use crate::state::volumes::NamedStorage;
use crate::state::work::filesystems::{DiskExport, ExportedDisk, FilesystemMount, FilesystemServer, Security, TlsIdentity, Unexport};
use crate::state::work::{self, Infrastructure, Resource, Settled, Work};
use crate::state::{Claim, Snapshot};

// --- [VALUES] --------------------------------------------------------------------------

const SHARED: &str = "shared";

// --- [TYPES] ---------------------------------------------------------------------------

struct Served {
    owner: Uuid,
    directory: PathBuf,
    exports: Exports,
    addresses: BTreeMap<Id<{ Kind::Machine }>, BTreeSet<IpAddr>>,
    identity: Option<TlsIdentity>,
}

impl Served {
    fn new(connectivity: &Connectivity<'_>, filesystem: &SharedFilesystem, disk: &Disk) -> Result<Self, DeploymentError> {
        let (state, address) = (connectivity.state, Address::from(&filesystem.id));
        let (_, mount) = filesystems::mounted(state, &(&disk.id).into(), disk.on.name())?;
        let owner = mount.source.try_as_device_ref().map(|filesystem| filesystem.uuid).ok_or_else(|| refused(&address, format!("needs {}, whose filesystem is on no disk", disk.id)))?;
        let (security, identity) = match connectivity.security(&disk.on) {
            Security::Mesh => (server::Security::Plain(Network::Mesh), None),
            Security::Mutual => {
                let identity = identity(state, &disk.on)?;
                let presented = TlsIdentity::from(&identity);
                (server::Security::Mutual(identity), Some(presented))
            }
        };
        let clients = connectivity.mounting(&filesystem.id).into_iter().filter_map(|client| {
            let reported = Some(connectivity.client_addresses(&filesystem.id, &client)).filter(|addresses| !addresses.is_empty());
            let addresses = reported.or_else(|| recorded(state, &address)?.1.addresses.get(&client).cloned())?;
            let host = connectivity.mount_path(&filesystem.id, &client).map_or_else(|_| Host::Domain(disk.on.name().to_string()), |path| path.host);
            Some((client, server::Client { host, access: Access { write: true, root: true } }, addresses))
        });
        let clients = clients.collect_vec();
        let admitted = clients.iter().flat_map(|(_, client, addresses)| addresses.iter().map(move |address| (*address, client.clone()))).collect();
        let addresses = clients.into_iter().map(|(machine, _, addresses)| (machine, addresses)).collect();
        let directory = mount.path.join(SHARED);
        let exports = Exports { directories: [(directory.clone(), admitted)].into(), security };
        Ok(Self { owner, directory, exports, addresses, identity })
    }
}

impl From<&Identity> for TlsIdentity {
    fn from(identity: &Identity) -> Self { Self { certificate: identity.certificate.fingerprint(), authorities: identity.authorities.clone() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [IDENTITIES]

pub(crate) fn identity(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Result<Identity, DeploymentError> {
    let address = Address::from(machine);
    let certified = state.certificate(&address).cloned().zip(state.trust.as_ref().map(Trust::bundle));
    let (certificate, authorities) = certified.ok_or_else(|| refused(&address.child(Segment::Certificate), "is not issued yet, and files between machines without a mesh go over TLS alone"))?;
    Ok(Identity { certificate, authorities })
}

// --- [DECLARATIONS]

pub(crate) fn changes(connectivity: &Connectivity<'_>) -> Vec<DesiredChange> {
    let state = connectivity.state;
    let served = connectivity.served_disks().flat_map(|(filesystem, disk)| {
        let (address, clients) = (Address::from(&filesystem.id), connectivity.mounting(&filesystem.id));
        let release = address.child(Segment::Release);
        let on = |disk: &Id<{ Kind::Disk }>| Address::from(disk).child(Segment::Filesystem);
        let runtime = |machine: &Id<{ Kind::Machine }>| machine_address(machine.name(), Some(Segment::Runtime));
        let security = connectivity.security(&disk.on);
        let certificate = (security == Security::Mutual).then(|| machine_address(disk.on.name(), Some(Segment::Certificate)));
        let beside = connectivity.served_disks().filter(|(_, other)| other.on == disk.on && other.id != disk.id).map(|(_, other)| on(&other.id));
        let former = recorded(state, &address).map(|(export, _)| export).filter(|export| export.on != disk.on);
        let former = former.map(|export| DesiredChange::new(release.clone(), DesiredAction::Recorded, Unexport { disk: export.disk.clone(), from: export.on.clone() }.into()));
        let reached = clients.iter().map(runtime).collect_vec();
        let export = DiskExport { disk: disk.id.clone(), on: disk.on.clone(), clients, security };
        let export = DesiredChange::new(address, DesiredAction::Supplied(Action::Create), export.into());
        let export = export.needing([on(&disk.id), runtime(&disk.on)]).needing(certificate).needing(former.as_ref().map(|_| release)).following(beside).following(reached);
        iter::once(export).chain(former).collect_vec()
    });
    let served = served.collect_vec();
    let is_declared = |address: &Address| connectivity.environment.shared_filesystems.iter().any(|filesystem| Address::from(&filesystem.id) == *address);
    let left = state.records.keys().filter(|address| recorded(state, address).is_some() && !is_declared(address));
    let left = left.map(|address| DesiredChange::new(address.clone(), DesiredAction::Withdrawn, Work::None)).collect_vec();
    served.into_iter().chain(left).collect()
}

pub(crate) fn replaced_sources(environment: &Environment, state: &Snapshot) -> impl Iterator<Item = (Address, String)> {
    environment.shared_filesystems.iter().filter_map(move |filesystem| {
        let (address, declared) = (Address::from(&filesystem.id), environment.filesystem_server(&filesystem.id)?);
        let is_same = |former: &FilesystemServer| {
            matches!((former, declared), (FilesystemServer::Machine(_), Server::Machine(_)) | (FilesystemServer::Supplier, Server::Supplier(_)) | (FilesystemServer::External(_), Server::External(_)))
        };
        let own = match state.work(&address) {
            Some(Work::Export(export)) => Some(FilesystemServer::Machine(export.on.clone())),
            Some(Work::HostedFilesystem(_)) => Some(FilesystemServer::Supplier),
            _ => None,
        };
        let mounts = state.records.iter().filter(|(mount, _)| address.contains(mount)).filter_map(|(mount, _)| Some(FilesystemMount::work(state.work(mount)?)?.server.clone()));
        let is_replaced = own.into_iter().chain(mounts).any(|former| !is_same(&former));
        let reason = "has its files at another `source`, and a change would leave them behind. Declare another filesystem with new volumes beside it, copy the files there, and mount those";
        is_replaced.then(|| (address, reason.to_owned()))
    })
}

fn recorded<'state>(state: &'state Snapshot, address: &Address) -> Option<(&'state DiskExport, &'state ExportedDisk)> {
    DiskExport::work(state.work(address)?).zip(state.outputs::<DiskExport>(address))
}

// --- [OBSERVATION]

pub(crate) async fn observe(connectivity: &Connectivity<'_>, filesystem: &Id<{ Kind::SharedFilesystem }>, machine: &zirbana_machine::Machine) -> Result<ResourceObservation, DeploymentError> {
    let (state, address) = (connectivity.state, Address::from(filesystem));
    let undeclared = || refused(&address, "is served by no disk of this environment");
    let (declared, disk) = connectivity.served_disks().find(|(declared, _)| declared.id == *filesystem).ok_or_else(undeclared)?;
    let served = Served::new(connectivity, declared, disk);
    let Some((export, exported)) = recorded(state, &address).filter(|(export, _)| export.on == disk.on) else { return unserved(connectivity, disk, machine).await };
    let served = served?;
    let observed = server::observe(machine, exported.owner).await?;
    let present = |value: bool| Reading::from(json!(value));
    let is_running = observed.as_ref().is_some_and(|observed| observed.state != State::Stopped);
    let is_whole = observed.as_ref().is_none_or(|observed| observed.state != State::Changed);
    let admitted = |exports: &Exports| {
        exports
            .directories
            .iter()
            .map(|(directory, clients)| (directory.clone(), clients.iter().map(|(client, admitted)| (*client, admitted.access)).collect()))
            .collect::<BTreeMap<_, BTreeMap<_, _>>>()
    };
    let clients = observed.as_ref().map(|observed| observed.directories.values().flat_map(BTreeMap::keys).copied().collect::<BTreeSet<_>>());
    let is_admitting = observed.as_ref().is_none_or(|observed| observed.directories == admitted(&served.exports));
    let known = |addresses: &BTreeMap<Id<{ Kind::Machine }>, BTreeSet<IpAddr>>| Reading::known(Some(addresses.values().flatten().collect::<BTreeSet<_>>()));
    let exclusions = observed.iter().flat_map(|observed| &observed.exclusions).filter(|exclusion| excluded(state, filesystem, exported.owner, exclusion).is_none()).count();
    let presented = |identity: Option<&TlsIdentity>, read: fn(&TlsIdentity) -> &String| Reading::known(identity.map(read));
    let [certificate, authorities]: [fn(&TlsIdentity) -> &String; 2] = [|identity| &identity.certificate, |identity| &identity.authorities];
    let fields = [
        Field::compared("running", [present(true), present(true), present(is_running)]),
        Field::compared("files", [present(true), present(true), present(is_whole)]),
        Field::compared("clients", [known(&served.addresses), known(&exported.addresses), Reading::known(clients)]).filter(|_| !is_admitting || exported.addresses != served.addresses),
        Field::compared("exclusions", [present(false), present(false), present(exclusions > 0)]),
        Field::compared("certificate", [presented(served.identity.as_ref(), certificate), presented(exported.identity.as_ref(), certificate), Reading::Unknown]),
        Field::compared("authorities", [presented(served.identity.as_ref(), authorities), presented(exported.identity.as_ref(), authorities), Reading::Unknown]),
    ];
    let fields = fields.into_iter().flatten().collect_vec();
    let moved = (export.disk != disk.id)
        .then(|| format!("is served from {}, and another disk would leave its files behind. Keep that one, and declare a filesystem of another name on {} with new volumes", export.disk, disk.id));
    let is_open = export.security == Security::Mesh && !connectivity.is_meshed(&disk.on) && export.clients.iter().any(|client| *client != disk.on);
    let refusal = moved.or_else(|| is_open.then(|| format!("goes to its machines unencrypted, which only a mesh allows. Keep the mesh, or take every volume off {address} first")));
    let state = refusal.map_or_else(|| fields.iter().map(|field| field.name.clone()).collect::<BTreeSet<_>>().into(), ObservedState::Unread);
    Ok(ResourceObservation { state, fields: [(None, fields)].into(), .. })
}

async fn unserved(connectivity: &Connectivity<'_>, disk: &Disk, machine: &zirbana_machine::Machine) -> Result<ResourceObservation, DeploymentError> {
    let empty = Exports { directories: BTreeMap::new(), security: server::Security::Plain(Network::Mesh) };
    let found = server::obstacles(machine, Uuid::nil(), &empty).await?;
    let encryption = match connectivity.security(&disk.on) {
        Security::Mesh => Vec::new(),
        Security::Mutual => handshake::obstacles(machine).await?,
    };
    let obstacles = found.into_iter().chain(encryption).unique().collect_vec();
    let refusal = (!obstacles.is_empty()).then(|| format!("{} cannot serve files: {}", disk.on, obstacles.iter().format(", ")));
    Ok(refusal.map_or(ObservedState::Absent, ObservedState::Unread).into())
}

// --- [STEPS]

pub(crate) async fn export(
    claim: &Claim,
    connectivity: &Connectivity<'_>,
    (machine, client, facts): (&Machine, &Client, &Facts),
    step: &Step<'_, Infrastructure, DeploymentError>,
) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let address = step.change.address.clone();
    let host = zirbana_machine::Machine::from(client.clone());
    let served = connectivity.served_disks().filter(|(_, disk)| disk.on == machine.id).collect_vec();
    let (declared, disk) = *served.iter().find(|(filesystem, _)| Address::from(&filesystem.id) == address).ok_or_else(|| refused(&address, "is served by no disk of this machine"))?;
    let own = Served::new(connectivity, declared, disk)?;
    step.bounded(configuration::open_firewall(claim, connectivity, machine, (client, facts))).await??;

    let beside = served.iter().filter(|(filesystem, _)| filesystem.id != declared.id).filter_map(|(filesystem, disk)| Served::new(connectivity, filesystem, disk).ok()).collect_vec();
    let serving = stream::iter(iter::once(&own).chain(&beside)).then(async |served| server::observe(&host, served.owner).await).try_any(async |observed| observed.is_some());
    let is_serving = step.bounded(serving).await??;
    let exported = iter::once(&own).chain(beside.iter().filter(|_| !is_serving)).collect_vec();
    step.admit().await?;
    for served in &exported {
        step.bounded(prepare(&host, &address, served)).await??;
    }
    let within = step.remaining()?;
    step.bounded(server::reconcile(&host, exported.iter().map(|served| (served.owner, Some(&served.exports))), within)).await??;
    step.bounded(lift(claim, &host, &declared.id, own.owner)).await??;
    let release = address.child(Segment::Release);
    if connectivity.state.record(&release).is_some_and(|record| record.open().is_none()) {
        let forgetting = claim.update(|next| {
            next.records.remove(&release);
            Ok::<_, DeploymentError>(())
        });
        forgetting.await?;
    }
    let Served { owner, directory, addresses, identity, .. } = own;
    Ok(DiskExport::complete(ExportedDisk { owner, directory, addresses, identity }, ()))
}

async fn prepare(host: &zirbana_machine::Machine, address: &Address, served: &Served) -> Result<(), DeploymentError> {
    const PREPARE: &str = r#"mkdir -p -- "$1" && { test -d "$1/.volumes" || exec find "$1" -mindepth 1 -maxdepth 1 -print -quit; }"#;
    let found = host.root().exec(shell(PREPARE).args([&served.directory])).await?;
    found.is_empty().ok_or_else(|| refused(address, format!("serves `{}`, which already holds files that no volume names. Move them away first", served.directory.display())))
}

async fn lift(claim: &Claim, host: &zirbana_machine::Machine, filesystem: &Id<{ Kind::SharedFilesystem }>, owner: Uuid) -> Result<Vec<(Id<{ Kind::Machine }>, NEBTreeSet<IpAddr>)>, DeploymentError> {
    let exclusions = server::observe(host, owner).await?.map_or_default(|observed| observed.exclusions);
    let state = claim.current().await?;
    let (staying, needless): (Vec<_>, Vec<_>) = exclusions
        .iter()
        .partition_map(|exclusion| excluded(&state, filesystem, owner, exclusion).map_or(Either::Right(exclusion), |machine| Either::Left((machine.clone(), exclusion.clients().clone()))));
    stream::iter(needless).map(Ok).try_for_each(async |exclusion| Ok::<_, DeploymentError>(exclusion.lift(host).await?)).await?;
    Ok(staying)
}

pub(crate) async fn unexport(
    environment: &Environment,
    state: &Snapshot,
    host: Option<&zirbana_machine::Machine>,
    step: &Step<'_, Infrastructure, DeploymentError>,
) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let address = &step.change.address;
    let moves = |export: &DiskExport, from: &Id<{ Kind::Machine }>| export.on == *from && environment.disk(&export.disk).is_none_or(|disk| disk.on != *from);
    let is_leaving = |recorded: &Address, export: &DiskExport| Unexport::work(&step.change.work).map_or_else(|| recorded == address, |unexport| moves(export, &unexport.from));
    let exports = state.records.keys().filter_map(|address| Some((address, recorded(state, address)?)));
    let owners = exports.filter(|&(address, (export, _))| is_leaving(address, export)).map(|(_, (_, exported))| (exported.owner, None)).collect_vec();
    if let Some(host) = host.filter(|_| !owners.is_empty()) {
        step.admit().await?;
        let within = step.remaining()?;
        step.bounded(server::reconcile(host, owners, within)).await??;
    }
    Ok(Outputs::default())
}

pub(crate) async fn withdraw_departed(state: &Snapshot, machine: &Name, host: &zirbana_machine::Machine, within: Duration) -> Result<(), DeploymentError> {
    withdraw(state, host, within, |export| export.on.name() != machine).await
}

pub(crate) async fn withdraw_served(state: &Snapshot, machine: &Name, host: &zirbana_machine::Machine, within: Duration) -> Result<(), DeploymentError> {
    withdraw(state, host, within, |export| export.on.name() == machine).await
}

async fn withdraw(state: &Snapshot, host: &zirbana_machine::Machine, within: Duration, is_leaving: impl Fn(&DiskExport) -> bool) -> Result<(), DeploymentError> {
    let owners = state.records.keys().filter_map(|address| recorded(state, address)).filter(|(export, _)| is_leaving(export)).map(|(_, exported)| exported.owner);
    let left = stream::iter(owners).then(async |owner| Ok::<_, DeploymentError>(server::observe(host, owner).await?.map(|_| (owner, None))));
    let left = left.try_filter_map(async |owner| Ok(owner)).try_collect::<Vec<_>>().await?;
    if left.is_empty() { Ok(()) } else { Ok(server::reconcile(host, left, within).await?) }
}

pub(crate) fn serves(state: &Snapshot, machine: &Name) -> bool { state.records.keys().filter_map(|address| recorded(state, address)).any(|(export, _)| export.on.name() == machine) }

fn clients<'state>(state: &'state Snapshot, server: &Name) -> impl Iterator<Item = (&'state Address, &'state Name)> {
    let served = state.records.keys().filter(|address| recorded(state, address).is_some_and(|(export, _)| export.on.name() == server)).collect_vec();
    state.records.iter().filter(|(_, record)| record.outputs_of::<FilesystemMount>().is_some()).filter_map(move |(address, _)| match address.segments() {
        [_, Segment::Machine(on)] => served.iter().find(|filesystem| filesystem.contains(address)).map(|filesystem| (*filesystem, on)),
        _ => None,
    })
}

pub(crate) fn earlier(state: &Snapshot, server: &Address) -> BTreeSet<Address> {
    let clients = server.root().try_as_machine_ref().into_iter().flat_map(|server| clients(state, server));
    clients.filter(|(_, on)| !serves(state, on)).map(|(_, on)| machine_address(on, None)).collect()
}

pub(crate) fn mounted_elsewhere(state: &Snapshot, machine: &Name, is_leaving: impl Fn(&Name) -> bool) -> Option<String> {
    let staying = clients(state, machine).filter(|(_, on)| *on != machine && !state.is_lost(on) && !is_leaving(on)).into_group_map();
    let (filesystem, clients) = staying.into_iter().min()?;
    Some(format!("it serves {filesystem}, which {} still mounts. Move its disk to another machine first", clients.iter().format(", ")))
}

pub(crate) async fn release_mounts(operator: &Operator<'_>, state: &Snapshot, machine: &Machine) {
    let is_here = |address: &Address| matches!(address.segments(), [Segment::SharedFilesystem(_), Segment::Machine(on)] if on == machine.id.name());
    let mounted = state.records.iter().filter(|(address, _)| is_here(address)).filter_map(|(_, record)| Some(&record.outputs_of::<FilesystemMount>()?.mount)).collect_vec();
    let owners = state.records.keys().filter_map(|address| recorded(state, address)).filter(|(export, _)| export.on == machine.id).map(|(_, exported)| (exported.owner, None)).collect_vec();
    let within = operation_timeout(&Address::from(&machine.id));
    let environment = operator.environment.filter(|_| !(mounted.is_empty() && owners.is_empty()));
    let releasing = environment.map(async |environment| {
        let host = zirbana_machine::Machine::from(operator.connections(environment).open(machine, state.into()).await?);
        mounts::release(&host, mounted, within).await.map_err(|failures| failures.into_nonempty_iter().next().0)?;
        OptionFuture::from((!owners.is_empty()).then(|| server::reconcile(&host, owners, within))).await.transpose()?;
        Ok::<_, DeploymentError>(())
    });
    let released = OptionFuture::from(releasing).await.unwrap_or(Ok(()));
    released.unwrap_or_else(|failure| tracing::warn!(machine = %machine.id, error = %Report::new(failure), "its mounts and exports end with its shutdown"));
}

// --- [ADMISSION]

pub(crate) async fn admit(
    operator: &Operator<'_>,
    claim: &Claim,
    connectivity: &Connectivity<'_>,
    filesystem: &Id<{ Kind::SharedFilesystem }>,
    client: &Id<{ Kind::Machine }>,
) -> Result<Vacancy, DeploymentError> {
    let (state, address) = (claim.current().await?, Address::from(filesystem));
    let connectivity = Connectivity { own: connectivity.own.clone(), state: &state, hosts: connectivity.hosts.clone(), ..*connectivity };
    let (export, exported) = recorded(&state, &address).ok_or_else(|| refused(&address, "is not exported yet. A whole `apply` does it"))?;
    let asked = connectivity.client_addresses(filesystem, client);
    let fences = || state.condition(client.name()).into_iter().flat_map(|condition| &condition.fences);
    if fences().any(|(_, fenced)| matches!(&fenced.evidence, Evidence::Excluded { filesystem: of } if of == filesystem)) {
        return Ok(Vacancy::Waiting { reason: format!("what {client} ran on {filesystem} has to end there first") });
    }
    let was_fenced = fences().filter_map(|(writer, _)| state.volumes.named_at(writer)).any(|(_, volume)| matches!(&volume.storage, NamedStorage::Shared { filesystem: of, .. } if of == filesystem));
    let is_shutting_out = state.hosts.keys().any(|machine| machine != client && is_shut_out(&state, filesystem, machine.name()));
    if !asked.is_empty() && !was_fenced && !is_shutting_out && exported.addresses.get(client).is_some_and(|admitted| asked.is_subset(admitted)) {
        return Ok(Vacancy::Ready);
    }
    let unplanned = || DeploymentError::Unplanned { name: export.on.name().clone() };
    let server = connectivity.environment.machines.iter().find(|machine| machine.id == export.on).ok_or_else(unplanned)?;
    let connection = operator.connections(connectivity.environment).open(server, (&*state).into()).await?;
    let runtime = machine_address(server.id.name(), Some(Segment::Runtime));
    let admitting = async {
        operator.briefly(claim, &runtime, format_args!("open {} for {client}", server.id), async |claim| configuration::publish(claim, &connectivity, (server, &connection)).await).await?;
        operator.briefly(claim, &address, format_args!("let {client} mount {filesystem}"), async |claim| extend(claim, &connectivity, (filesystem, client), &connection.clone().into()).await).await
    };
    match admitting.await {
        Err(DeploymentError::Store(StateFailure::Held { holder, .. })) => Ok(Vacancy::Waiting { reason: format!("{holder} works on {filesystem}") }),
        Err(failure) => Err(failure),
        Ok(()) => Ok(Vacancy::Ready),
    }
}

async fn extend(
    claim: &Claim,
    connectivity: &Connectivity<'_>,
    (filesystem, client): (&Id<{ Kind::SharedFilesystem }>, &Id<{ Kind::Machine }>),
    host: &zirbana_machine::Machine,
) -> Result<(), DeploymentError> {
    let address = Address::from(filesystem);
    let (declared, disk) = connectivity.served_disks().find(|(declared, _)| declared.id == *filesystem).ok_or_else(|| refused(&address, "is served by no disk of this environment"))?;
    let Served { owner, exports, addresses, .. } = Served::new(connectivity, declared, disk)?;
    let admitted = addresses.get(client).ok_or_else(|| refused(&address, format!("has no private path from {client}")))?;
    claim.admit().await?;
    server::reconcile(host, [(owner, Some(&exports))], operation_timeout(&address)).await?;
    let staying = lift(claim, host, filesystem, owner).await?;
    let closed = staying.iter().filter(|(machine, _)| machine != client).find_map(|(machine, closed)| Some((machine, admitted.iter().find(|address| closed.contains(*address))?)));
    closed.map_or(Ok(()), |(machine, closed)| {
        let environment = connectivity.environment.id.name();
        let reason = format!(
            "stays closed to {closed}, which {machine} had before {client}, until {machine} is off. `zirbana machine fence {environment} {machine}` switches it off. State `--off` if it is off already"
        );
        Err(refused(&address, reason))
    })?;
    let recording = claim.record(&address, |record| {
        if let Some(work::Outputs::Export(exported)) = record.outputs_mut().map(|outputs| &mut outputs.values) {
            exported.addresses = addresses;
        }
    });
    Ok(recording.await?)
}

// --- [RECOVERY]

pub(crate) fn staying(environment: &Environment, state: &Snapshot, unfinished: &BTreeSet<Address>) -> Option<(Environment, BTreeSet<Address>)> {
    let is_refused = |disk: &Id<{ Kind::Disk }>| {
        let detachment = Address::from(disk).child(Segment::Attachment).child(Segment::Release);
        unfinished.contains(&detachment) && state.record(&detachment).is_none_or(|record| record.open().is_none())
    };
    let exports = state.records.keys().filter_map(|address| Some((address.clone(), recorded(state, address)?.0))).filter(|(_, export)| is_refused(&export.disk)).collect::<BTreeMap<_, _>>();
    let disks = environment.disks.iter().map(|disk| {
        let server = exports.values().find(|export| export.disk == disk.id).map_or(&disk.on, |export| &export.on);
        Disk { on: server.clone(), ..disk.clone() }
    });
    (!exports.is_empty()).then(|| (Environment { disks: disks.collect(), ..environment.clone() }, exports.keys().cloned().collect()))
}

// --- [EXCLUSIONS]

pub(crate) async fn exclude(operator: &Operator<'_>, state: &Snapshot, machine: &Name, filesystem: &Id<{ Kind::SharedFilesystem }>, within: Duration) -> Result<Evidence, DeploymentError> {
    let address = Address::from(filesystem);
    let (export, exported) = recorded(state, &address).ok_or_else(|| refused(&address, "is served by no machine of this environment, so nobody can shut a single one out"))?;
    let clients =
        exported.addresses.get(machine).cloned().and_then(NEBTreeSet::try_from_set).ok_or_else(|| refused(&address, format!("has no recorded address of {machine} that it could shut out")))?;
    let request = state.hosts.get(machine).map(|key| request(exported.owner, key)).ok_or_else(|| refused(&address, format!("knows no host key of {machine}")))?;
    let environment = operator.environment.ok_or_else(|| DeploymentError::Unplanned { name: machine.clone() })?;
    let server = environment.machines.iter().find(|declared| declared.id == export.on).ok_or_else(|| DeploymentError::Unplanned { name: export.on.name().clone() })?;
    let host = zirbana_machine::Machine::from(operator.connections(environment).open(server, state.into()).await?);
    server::exclude(&host, request, &exported.directory, &clients, within).await.map(drop)?;
    Ok(Evidence::Excluded { filesystem: filesystem.clone() })
}

fn is_shut_out(state: &Snapshot, filesystem: &Id<{ Kind::SharedFilesystem }>, machine: &Name) -> bool {
    let fences = state.condition(machine).into_iter().flat_map(|condition| condition.fences.values());
    let is_excluded = fences.map(|fenced| &fenced.evidence).any(|evidence| matches!(evidence, Evidence::Excluded { filesystem: of } if of == filesystem));
    (is_excluded || state.is_lost(machine)) && !state.is_off(machine)
}

fn excluded<'state>(state: &'state Snapshot, filesystem: &Id<{ Kind::SharedFilesystem }>, owner: Uuid, exclusion: &Exclusion) -> Option<&'state Id<{ Kind::Machine }>> {
    let machine = state.hosts.iter().find(|(_, key)| request(owner, key) == exclusion.request()).map(|(machine, _)| machine);
    machine.filter(|machine| is_shut_out(state, filesystem, machine.name()))
}

fn request(owner: Uuid, host_key: &str) -> Uuid { Uuid::new_v5(&owner, host_key.as_bytes()) }
