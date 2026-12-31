use core::iter;
use core::mem::discriminant;
use core::net::IpAddr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::NEBTreeSet;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::filesystem::SharedFilesystem;
use zirbana::machine::Machine;
use zirbana::machine::assets::Disk;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_certificates::Trust;
use zirbana_firewall::{Change, Policy};
use zirbana_machine::commands::shell;
use zirbana_provisioning::desired::{Desired, ObservedState};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_ssh::Client;
use zirbana_state::StateFailure;
use zirbana_volumes::handshake::{self, Identity};
use zirbana_volumes::server::{self, Access, Exclusion, Exports, State};
use zirbana_volumes::{Host, Network, mounts};

use super::Export;
use crate::DeploymentError;
use crate::changes::comparison::Field;
use crate::changes::observation::ResourceObservation;
use crate::errors::refused;
use crate::machines::configuration::Rules;
use crate::machines::hosts::Facts;
use crate::network::connectivity::Connectivity;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::availability::{Evidence, Vacancy};
use crate::state::work::filesystems::{DiskExport, ExportedDisk, FilesystemMount, FilesystemServer, Security, TlsIdentity, Unexport};
use crate::state::work::steps::{StepKind, operation_timeout};
use crate::state::work::{self, Infrastructure, Work};

// --- [VALUES] --------------------------------------------------------------------------

const SHARED: &str = "shared";

// --- [TYPES] ---------------------------------------------------------------------------

struct Served {
    exports: Exports,
    disk: ExportedDisk,
}

impl Served {
    fn new(connectivity: &Connectivity<'_>, filesystem: &SharedFilesystem, disk: &Disk) -> Result<Self, DeploymentError> {
        let (state, address) = (connectivity.state, Address::from(&filesystem.id));
        let (_, mount) = state.disk_mount(&(&disk.id).into(), disk.on.name())?;
        let owner = mount.source.try_as_device_ref().map(|filesystem| filesystem.uuid).ok_or_else(|| refused(&address, format!("needs {}, whose filesystem is on no disk", disk.id)))?;
        let (security, identity) = match connectivity.security(&disk.on) {
            Security::Mesh => (server::Security::Plain(Network::Mesh), None),
            Security::Mutual => {
                let identity = identity(state, &disk.on)?;
                let presented = TlsIdentity::from(&identity);
                (server::Security::Mutual(identity), Some(presented))
            }
        };
        let addresses = connectivity.mounting(&filesystem.id).into_iter().filter_map(|client| {
            let reported = Some(connectivity.client_addresses(&filesystem.id, &client)).filter(|addresses| !addresses.is_empty());
            let addresses = reported.or_else(|| state.export(&address)?.disk.addresses.get(&client).cloned())?;
            Some((client, addresses))
        });
        let addresses = addresses.collect::<BTreeMap<_, _>>();
        let admitted = addresses.iter().flat_map(|(client, addresses)| {
            let host = connectivity.mount_path(&filesystem.id, client).map_or_else(|_| Host::Domain(disk.on.name().to_string()), |path| path.host);
            addresses.iter().map(move |address| (*address, server::Client { host: host.clone(), access: Access { write: true, root: true } }))
        });
        let directory = mount.path.join(SHARED);
        let exports = Exports { directories: [(directory.clone(), admitted.collect())].into(), security };
        Ok(Self { exports, disk: ExportedDisk { owner, directory, addresses, identity } })
    }
}

impl From<&Identity> for TlsIdentity {
    fn from(identity: &Identity) -> Self { Self { certificate: identity.certificate.fingerprint(), authorities: identity.authorities.clone() } }
}

impl TlsIdentity {
    pub(super) fn compared(declared: Option<&Self>, recorded: Option<&Self>) -> impl Iterator<Item = Field> {
        let digest = |identity: &Self| hex::encode(Sha256::digest(&identity.authorities));
        let certificate = Field::of("certificate", declared.map(|identity| &identity.certificate), recorded.map(|identity| &identity.certificate), ());
        certificate.into_iter().chain(Field::of("authorities", declared.map(digest), recorded.map(digest), ()))
    }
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

pub(crate) fn changes(connectivity: &Connectivity<'_>) -> Vec<Desired<Infrastructure>> {
    let (environment, state) = (connectivity.environment, connectivity.state);
    let served = connectivity.served_disks().flat_map(|(filesystem, disk)| {
        let (name, server) = (filesystem.id.name(), disk.on.name());
        let (clients, security) = (connectivity.mounting(&filesystem.id), connectivity.security(&disk.on));
        let certificate = (security == Security::Mutual).then_some(StepKind::MachineCertificate(server));
        let former = state.export(&(&filesystem.id).into()).filter(|export| export.work.on != disk.on);
        let release = former.map(|_| StepKind::SharedFilesystemRelease(name));
        let needed = [StepKind::Filesystem(disk.id.name()), StepKind::Runtime(server)].into_iter().chain(certificate).chain(release).map(Address::from);
        let beside = connectivity.served_disks().filter(|(_, other)| other.on == disk.on && other.id != disk.id).map(|(_, other)| StepKind::Filesystem(other.id.name()));
        let earlier = beside.chain(clients.iter().map(|client| StepKind::Runtime(client.name()))).map(Address::from).collect_vec();
        let export = DiskExport { disk: disk.id.clone(), on: disk.on.clone(), clients, security };
        let export = Desired::supplied(StepKind::SharedFilesystem(name).into(), Action::Create, export.into()).needing(needed).following(earlier);
        let former = former.map(|Export { work, .. }| {
            let unexport = Unexport { disk: work.disk.clone(), on: work.on.clone() };
            Desired::recorded(StepKind::SharedFilesystemRelease(name).into(), unexport.into())
        });
        iter::once(export).chain(former).collect_vec()
    });
    let is_declared = |address: &Address| environment.shared_filesystems.iter().any(|filesystem| Address::from(&filesystem.id) == *address);
    let left = state.exports().filter(|export| !is_declared(export.address)).map(|export| Desired::withdrawn(export.address.clone()));
    served.chain(left).collect()
}

impl Operator<'_> {
    pub(crate) fn replaced_sources(&self, state: &Snapshot) -> impl Iterator<Item = (Address, String)> {
        let environment = self.environment;
        environment.shared_filesystems.iter().filter_map(move |filesystem| {
            let (address, declared) = (Address::from(&filesystem.id), FilesystemServer::from(environment.filesystem_server(&filesystem.id)?));
            let own = match state.work(&address) {
                Some(Work::Export(export)) => Some(FilesystemServer::Machine(export.on.clone())),
                Some(Work::HostedFilesystem(_)) => Some(FilesystemServer::Supplier),
                _ => None,
            };
            let mounts = state.records.iter().filter(|(mount, _)| address.contains(mount)).filter_map(|(mount, _)| Some(state.work_of::<FilesystemMount>(mount)?.server.clone()));
            let is_replaced = own.into_iter().chain(mounts).any(|former| discriminant(&former) != discriminant(&declared));
            let reason = "has its files at another `source`, and a change would leave them behind. Declare another filesystem with new volumes beside it, copy the files there, and mount those";
            is_replaced.then(|| (address, reason.to_owned()))
        })
    }
}

// --- [OBSERVATION]

pub(super) async fn observe(connectivity: &Connectivity<'_>, filesystem: &SharedFilesystem, disk: &Disk, machine: &zirbana_machine::Machine) -> Result<ResourceObservation, DeploymentError> {
    let (state, address) = (connectivity.state, Address::from(&filesystem.id));
    let Some(Export { work: export, disk: exported, .. }) = state.export(&address).filter(|export| export.work.on == disk.on) else { return unserved(connectivity, disk, machine).await };
    let Served { exports, disk: served } = Served::new(connectivity, filesystem, disk)?;
    let observed = server::observe(machine, exported.owner).await?;
    let is_admitting = served.addresses == exported.addresses && observed.as_ref().is_none_or(|observed| observed.admits(&exports));
    let known = |disk: &ExportedDisk| disk.addresses.values().flatten().copied().collect::<BTreeSet<_>>();
    let clients = observed.as_ref().map(|observed| observed.directories.values().flat_map(BTreeMap::keys).copied().collect::<BTreeSet<_>>());
    let is_needless = |exclusion: &Exclusion| excluded(state, &filesystem.id, exported.owner, exclusion).is_none();
    let has_needless = observed.iter().flat_map(|observed| &observed.exclusions).any(is_needless);
    let running = observed.as_ref().map(|observed| observed.state);
    let fields = [
        Field::of("running", true, true, running.is_some_and(|state| state != State::Stopped)),
        Field::of("files", true, true, running != Some(State::Changed)),
        Field::of("clients", known(&served), known(exported), clients).filter(|_| !is_admitting),
        Field::of("exclusions", false, false, has_needless),
    ];
    let moved = (export.disk != disk.id)
        .then(|| format!("is served from {}, and another disk would leave its files behind. Keep that one, and declare a filesystem of another name on {} with new volumes", export.disk, disk.id));
    let is_open = export.security == Security::Mesh && !connectivity.is_meshed(&disk.on) && export.clients.iter().any(|client| *client != disk.on);
    let refusal = moved.or_else(|| is_open.then(|| format!("goes to its machines unencrypted, which only a mesh allows. Keep the mesh, or take every volume off {address} first")));
    let identities = TlsIdentity::compared(served.identity.as_ref(), exported.identity.as_ref());
    Ok(ResourceObservation::compared(fields.into_iter().flatten().chain(identities)).refused(refusal))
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
    Ok(ResourceObservation::from(ObservedState::Absent).refused(refusal))
}

// --- [STEPS]

impl Claimed<'_> {
    pub(crate) async fn export(
        &self,
        connectivity: &Connectivity<'_>,
        machine: &Machine,
        client: &Client,
        facts: &Facts,
        step: &Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        const PREPARE: &str = r#"mkdir -p -- "$1" && { test -d "$1/.volumes" || exec find "$1" -mindepth 1 -maxdepth 1 -print -quit; }"#;
        let address = &step.change.address;
        let host = zirbana_machine::Machine::from(client.clone());
        let (own, others): (Vec<_>, Vec<_>) = connectivity.served_disks().filter(|(_, disk)| disk.on == machine.id).partition(|(filesystem, _)| Address::from(&filesystem.id) == *address);
        let &(filesystem, disk) = own.first().ok_or_else(|| refused(address, "is served by no disk of this machine"))?;
        let own = Served::new(connectivity, filesystem, disk)?;
        step.bounded(self.rule_host(connectivity, machine, (client, facts), Change::Open)).await??;

        let beside = others.into_iter().filter_map(|(filesystem, disk)| Served::new(connectivity, filesystem, disk).ok()).collect_vec();
        let serving = stream::iter(iter::once(&own).chain(&beside)).then(async |served| server::observe(&host, served.disk.owner).await).try_any(async |observed| observed.is_some());
        let is_serving = step.bounded(serving).await??;
        let exported = iter::once(&own).chain(beside.iter().filter(|_| !is_serving)).collect_vec();
        step.admit().await?;
        for ExportedDisk { directory, .. } in exported.iter().map(|served| &served.disk) {
            let foreign = step.bounded(host.root().exec(shell(PREPARE).args([directory]))).await??;
            foreign.is_empty().ok_or_else(|| refused(address, format!("serves `{}`, which already holds files that no volume names. Move them away first", directory.display())))?;
        }
        let within = step.remaining()?;
        step.bounded(server::reconcile(&host, exported.iter().map(|served| (served.disk.owner, Some(&served.exports))), within)).await??;
        step.bounded(self.lift_exclusions(&host, &filesystem.id, own.disk.owner)).await??;
        let release = Address::from(StepKind::SharedFilesystemRelease(filesystem.id.name()));
        if connectivity.state.record(&release).is_some_and(|record| record.open().is_none()) {
            self.claim.forget(&release).await?;
        }
        Ok(Outputs::of::<DiskExport>(own.disk))
    }

    async fn lift_exclusions(
        &self,
        host: &zirbana_machine::Machine,
        filesystem: &Id<{ Kind::SharedFilesystem }>,
        owner: Uuid,
    ) -> Result<Vec<(Id<{ Kind::Machine }>, NEBTreeSet<IpAddr>)>, DeploymentError> {
        let exclusions = server::observe(host, owner).await?.map_or_default(|observed| observed.exclusions);
        let state = self.claim.current().await?;
        let (staying, needless): (Vec<_>, Vec<_>) = exclusions
            .iter()
            .partition_map(|exclusion| excluded(&state, filesystem, owner, exclusion).map_or(Either::Right(exclusion), |machine| Either::Left((machine.clone(), exclusion.clients().clone()))));
        stream::iter(needless).map(Ok).try_for_each(async |exclusion| Ok::<_, DeploymentError>(exclusion.lift(host).await?)).await?;
        Ok(staying)
    }
}

impl Operator<'_> {
    pub(crate) async fn unexport(
        &self,
        state: &Snapshot,
        host: Option<&zirbana_machine::Machine>,
        step: &Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let is_leaving = |export: &Export<'_>| match step.change.work_of::<Unexport>() {
            Some(Unexport { on, .. }) => export.work.on == *on && self.environment.disks.find(&export.work.disk).is_none_or(|disk| disk.on != *on),
            None => *export.address == step.change.address,
        };
        if let Some(host) = host {
            step.admit().await?;
            step.bounded(withdraw(host, state.exports().filter(is_leaving), step.remaining()?)).await??;
        }
        Ok(Outputs::default())
    }

    pub(crate) async fn release_mounts(&self, state: &Snapshot, machine: &Machine) {
        let (mounted, served) = (state.mounts_on(machine.id.name()).collect_vec(), state.exports_on(machine.id.name()).collect_vec());
        if mounted.is_empty() && served.is_empty() {
            return;
        }
        let within = operation_timeout(&Address::from(&machine.id));
        let releasing = async {
            let host = zirbana_machine::Machine::from(self.open(machine, state.into()).await?);
            mounts::release(&host, mounted, within).await?;
            withdraw(&host, served, within).await
        };
        releasing.await.unwrap_or_else(|failure| tracing::warn!(machine = %machine.id, error = %Report::new(failure), "its mounts and exports end with its shutdown"));
    }
}

pub(crate) async fn withdraw<'state>(host: &zirbana_machine::Machine, exports: impl IntoIterator<Item = Export<'state>>, within: Duration) -> Result<(), DeploymentError> {
    Ok(server::reconcile(host, exports.into_iter().map(|export| (export.disk.owner, None)), within).await?)
}

// --- [CLIENTS]

fn clients<'state>(state: &'state Snapshot, server: &Name) -> impl Iterator<Item = (&'state Address, &'state Name)> {
    let served = state.exports_on(server).map(|export| export.address).collect_vec();
    state.mounts().filter_map(move |(mount, on, _)| Some((*served.iter().find(|filesystem| filesystem.contains(mount))?, on)))
}

impl Snapshot {
    pub(crate) fn earlier_clients(&self, server: &Address) -> BTreeSet<Address> {
        let clients = server.root().try_as_machine_ref().into_iter().flat_map(|server| clients(self, server));
        clients.filter(|(_, on)| self.exports_on(on).next().is_none()).map(|(_, on)| StepKind::Machine(on).into()).collect()
    }

    pub(crate) fn mounted_elsewhere(&self, machine: &Name, is_leaving: impl Fn(&Name) -> bool) -> Option<String> {
        let staying = clients(self, machine).filter(|(_, on)| *on != machine && !self.is_lost(on) && !is_leaving(on)).into_group_map();
        let (filesystem, clients) = staying.into_iter().min()?;
        Some(format!("it serves {filesystem}, which {} still mounts. Move its disk to another machine first", clients.iter().format(", ")))
    }
}

// --- [ADMISSION]

impl Claimed<'_> {
    pub(super) async fn admit_client(&self, connectivity: &Connectivity<'_>, filesystem: &Id<{ Kind::SharedFilesystem }>, client: &Id<{ Kind::Machine }>) -> Result<Vacancy, DeploymentError> {
        let (state, address) = (self.claim.current().await?, Address::from(filesystem));
        let connectivity = connectivity.with_state(&state);
        let export = state.export(&address).ok_or_else(|| refused(&address, "is not exported yet. A whole `apply` does it"))?;
        let asked = connectivity.client_addresses(filesystem, client);
        if is_excluded(&state, filesystem, client.name()) {
            return Ok(Vacancy::Waiting { reason: format!("what {client} ran on {filesystem} has to end there first") });
        }
        let fenced = state.condition(client.name()).into_iter().flat_map(|condition| condition.fences.keys()).filter_map(|writer| state.volumes.named_at(writer));
        let was_fenced = fenced.filter_map(|(_, volume)| volume.shared()).any(|(mounted, _)| mounted == filesystem);
        let is_shutting_out = state.hosts.keys().any(|machine| machine != client && is_shut_out(&state, filesystem, machine.name()));
        if !asked.is_empty() && !was_fenced && !is_shutting_out && export.disk.addresses.get(client).is_some_and(|admitted| asked.is_subset(admitted)) {
            return Ok(Vacancy::Ready);
        }
        let server = self.require(&export.work.on)?;
        let connection = self.open(server, (&*state).into()).await?;
        let (runtime, host) = (Address::from(StepKind::Runtime(server.id.name())), connection.into());
        let published = Policy { published: connectivity.published(&server.id), host: None };
        let admitting = async {
            self.briefly([&runtime], format_args!("open {} for {client}", server.id), async |claimed| claimed.rule(Rules::Host, server, &host, Change::Open, &published).await).await?;
            self.briefly([&address], format_args!("let {client} mount {filesystem}"), async |claimed| claimed.extend(&connectivity, filesystem, client, &host).await).await
        };
        match admitting.await {
            Err(DeploymentError::Store(StateFailure::Held { holder, .. })) => Ok(Vacancy::Waiting { reason: format!("{holder} works on {filesystem}") }),
            Err(failure) => Err(failure),
            Ok(()) => Ok(Vacancy::Ready),
        }
    }

    async fn extend(
        &self,
        connectivity: &Connectivity<'_>,
        filesystem: &Id<{ Kind::SharedFilesystem }>,
        client: &Id<{ Kind::Machine }>,
        host: &zirbana_machine::Machine,
    ) -> Result<(), DeploymentError> {
        let address = Address::from(filesystem);
        let (declared, disk) = connectivity.served_disks().find(|(declared, _)| declared.id == *filesystem).ok_or_else(|| refused(&address, "is served by no disk of this environment"))?;
        let Served { exports, disk: ExportedDisk { owner, addresses, .. } } = Served::new(connectivity, declared, disk)?;
        let admitted = addresses.get(client).ok_or_else(|| refused(&address, format!("has no private path from {client}")))?;
        self.claim.admit().await?;
        server::reconcile(host, [(owner, Some(&exports))], operation_timeout(&address)).await?;
        let staying = self.lift_exclusions(host, filesystem, owner).await?;
        let closed = staying.iter().filter(|(machine, _)| machine != client).find_map(|(machine, closed)| Some((machine, admitted.iter().find(|address| closed.contains(*address))?)));
        let closed = closed.map(|(machine, closed)| {
            let fence = format!("`zirbana machine fence {} {machine}`", self.name());
            format!("stays closed to {closed}, which {machine} had before {client}, until {machine} is off. {fence} switches it off. State `--off` if it is off already")
        });
        closed.map_or(Ok(()), |reason| Err(refused(&address, reason)))?;
        let recording = self.claim.record(&address, |record| {
            if let Some(work::Outputs::Export(exported)) = record.outputs_mut().map(|outputs| &mut outputs.values) {
                exported.addresses = addresses;
            }
        });
        Ok(recording.await?)
    }
}

// --- [RECOVERY]

impl Operator<'_> {
    pub(crate) fn remaining_exports(&self, state: &Snapshot, unfinished: &BTreeSet<Address>) -> Option<(Environment, BTreeSet<Address>)> {
        let environment = self.environment;
        let is_refused = |disk: &Id<{ Kind::Disk }>| {
            let detachment = Address::from(disk).child(Segment::Attachment).child(Segment::Release);
            unfinished.contains(&detachment) && state.record(&detachment).is_none_or(|record| record.open().is_none())
        };
        let exports = state.exports().filter(|export| is_refused(&export.work.disk)).collect_vec();
        let disks = environment.disks.iter().map(|disk| {
            let server = exports.iter().find(|export| export.work.disk == disk.id).map_or(&disk.on, |export| &export.work.on);
            Disk { on: server.clone(), ..disk.clone() }
        });
        (!exports.is_empty()).then(|| (Environment { disks: disks.collect(), ..environment.clone() }, exports.iter().map(|export| export.address.clone()).collect()))
    }
}

// --- [EXCLUSIONS]

impl Operator<'_> {
    pub(crate) async fn exclude(&self, state: &Snapshot, machine: &Name, filesystem: &Id<{ Kind::SharedFilesystem }>, within: Duration) -> Result<Evidence, DeploymentError> {
        let address = Address::from(filesystem);
        let Export { work: export, disk, .. } = state.export(&address).ok_or_else(|| refused(&address, "is served by no machine of this environment, so nobody can shut a single one out"))?;
        let clients =
            disk.addresses.get(machine).cloned().and_then(NEBTreeSet::try_from_set).ok_or_else(|| refused(&address, format!("has no recorded address of {machine} that it could shut out")))?;
        let request = state.hosts.get(machine).map(|key| request(disk.owner, key)).ok_or_else(|| refused(&address, format!("knows no host key of {machine}")))?;
        let host = self.open(self.require(&export.on)?, state.into()).await?.into();
        server::exclude(&host, request, &disk.directory, &clients, within).await.map(drop)?;
        Ok(Evidence::Excluded { filesystem: filesystem.clone() })
    }
}

fn is_excluded(state: &Snapshot, filesystem: &Id<{ Kind::SharedFilesystem }>, machine: &Name) -> bool {
    let fences = state.condition(machine).into_iter().flat_map(|condition| condition.fences.values());
    fences.map(|fenced| &fenced.evidence).any(|evidence| matches!(evidence, Evidence::Excluded { filesystem: of } if of == filesystem))
}

fn is_shut_out(state: &Snapshot, filesystem: &Id<{ Kind::SharedFilesystem }>, machine: &Name) -> bool { (is_excluded(state, filesystem, machine) || state.is_lost(machine)) && !state.is_off(machine) }

fn excluded<'state>(state: &'state Snapshot, filesystem: &Id<{ Kind::SharedFilesystem }>, owner: Uuid, exclusion: &Exclusion) -> Option<&'state Id<{ Kind::Machine }>> {
    let machine = state.hosts.iter().find(|(_, key)| request(owner, key) == exclusion.request()).map(|(machine, _)| machine);
    machine.filter(|machine| is_shut_out(state, filesystem, machine.name()))
}

fn request(owner: Uuid, host_key: &str) -> Uuid { Uuid::new_v5(&owner, host_key.as_bytes()) }
