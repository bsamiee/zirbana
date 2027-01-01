use core::{net::IpAddr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bollard::models::DeviceRequest;
use futures::future::{OptionFuture, join_all};
use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::app::process::Lifecycle;
use zirbana::container::Container;
use zirbana::daemon::HostDuty;
use zirbana::environment::Environment;
use zirbana::machine::{Machine, assets::Disk};
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::projects::Observation;
use zirbana_docker::registries::Configuration;
use zirbana_docker::{Docker, ProjectClient};
use zirbana_firewall::Change;
use zirbana_mesh_networks::{Enrollment, Membership, MeshError};
use zirbana_placement::inventory::Evidence;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_provisioning::desired::Desired;
use zirbana_provisioning::errors::{ChangeError, Fault, Pending};
use zirbana_provisioning::execution::{Execution, Step};
use zirbana_provisioning::graph::{self, Action, Graph, Reason};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::Next;
use zirbana_reachability::{networks, paths::Path};
use zirbana_service_manager::supervision::Scope;

use super::{Conclusion, Deploying};
use crate::DeploymentError;
use crate::application::{Platform, Surroundings};
use crate::changes::execution::Executor;
use crate::containers;
use crate::definition::values::{Inputs, Program};
use crate::errors::{both, refused};
use crate::filesystems::{exports, mounts};
use crate::host::first_success;
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::{install, prepare_docker, while_locked};
use crate::machines::daemons::{Programs, ProjectServices, UnitName, trust};
use crate::machines::hosts::{Engine, Facts, Provision, gpu_requests};
use crate::machines::servers;
use crate::network::connectivity::{Probe, hosts::Reported};
use crate::network::meshes::{Peers, enrollment, require_told};
use crate::observation::collection;
use crate::observation::duties::HostDuties;
use crate::plan::graph::{Planning, Readiness};
use crate::services::postgres::queues::relays::RelayHost;
use crate::state::release::Replica;
use crate::state::work::meshes::{JoinedMesh, MembershipRequest, MembershipStage, MeshConfiguration, MeshEnrollment, WireguardNetwork};
use crate::state::work::steps::{StepKind, operation_timeout};
use crate::state::work::{self, Infrastructure, Work};
use crate::state::{Identities, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Host<'run> {
    pub machine: &'run Machine,
    pub instances: Vec<Instance>,
    pub runtime: OnceCell<Runtime>,
    pub containers: Vec<Container>,
    pub planned: Option<&'run Facts>,
    known: Option<&'run Facts>,
    observed: OnceCell<Facts>,
}

impl<'run> Host<'run> {
    pub(super) fn new(machine: &'run Machine, planning: &Planning<'run>) -> Self {
        let (name, resources, machines) = (machine.id.name(), &planning.placement.resources, &planning.inventory.machines);
        let instances = resources.instances.iter().filter(|instance| planning.refusals.of(&instance.address()).is_none()).filter_map(|instance| instance.on(name));
        let containers = resources.containers.iter().filter(|container| container.on == machine.id && planning.readiness(&(&container.id).into()) == Readiness::Ready);
        let is_reconnecting = planning.way(name).filter_map(|step| machines.get(step)?.provision).any(Provision::is_reconnecting);
        let known = planning.inventory.host(name);
        Self {
            machine,
            instances: instances.collect(),
            runtime: OnceCell::new(),
            containers: containers.map(|container| Container { on: (), ..container.clone() }).collect(),
            planned: known.filter(|_| !is_reconnecting),
            known,
            observed: OnceCell::new(),
        }
    }

    pub(super) fn facts(&self) -> Option<&Facts> { self.observed.get().or(self.known) }
    pub(super) fn reported(&self) -> Result<&Facts, DeploymentError> { self.runtime.get().and(self.facts()).ok_or_else(|| self.unprepared()) }
    pub(super) fn ready(&self) -> Result<&Runtime, DeploymentError> { self.runtime.get().ok_or_else(|| self.unprepared()) }

    fn unprepared(&self) -> DeploymentError { servers::unsupported(self.machine, "the host is not prepared") }
}

pub(super) struct Runtime {
    pub docker: ProjectClient,
    pub recovery: ProjectClient,
    pub daemon: zirbana_docker::Daemon,
    pub devices: BTreeMap<String, DeviceRequest>,
    pub observed: Arc<Observation>,
    pub memory: BTreeMap<Address, Size>,
    pub installed: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Deploying<'run> {
    pub(super) fn host(&self, name: &Name) -> Result<&'run Host<'run>, DeploymentError> { self.hosts.get(name).ok_or_else(|| DeploymentError::unplanned(name)) }

    pub(super) async fn supplied(&self, on: &Id<{ Kind::Machine }>, probe: &Probe<'_>, program: &Program<'_>, trust: Option<String>) -> Result<Inputs, DeploymentError> {
        let state = self.claimed.state();
        let connectivity = self.connectivity(&state);
        let surroundings = Surroundings { values: self.claimed.values(), connectivity: &connectivity, grants: &self.grants, addresses: self.addresses() };
        let (supplied, given) = surroundings.connect(&on.clone().into(), probe, program.owner(), program.connections(), trust, |connected| program.resolve(connected)).await?;
        self.record_paths(program.owner(), &on.into(), &given).await?;
        Ok(supplied)
    }

    pub(super) async fn record_paths(&self, caller: &Address, on: &Address, given: &BTreeMap<Address, Path<Address>>) -> Result<(), DeploymentError> {
        if given.is_empty() && !self.claimed.state().paths.contains_key(caller) {
            return Ok(());
        }
        Ok(self.claimed.claim.update(|next| next.paths.entry(caller.clone()).or_default().add(on, given)).await?)
    }

    // --- [FIREWALL]

    pub(super) async fn rule_hosts<'host>(&self, change: Change, hosts: impl IntoIterator<Item = &'host Host<'run>>) -> Result<(), DeploymentError>
    where 'run: 'host {
        let state = self.claimed.state();
        let connectivity = &self.connectivity(&state);
        let ruling = hosts.into_iter().map(async |host| {
            let facts = host.reported()?;
            self.claimed.rule_host(host.machine, &facts.connection.clone().into(), change, &connectivity.host_policy(host.machine, facts)).await
        });
        DeploymentError::settled(ruling).await
    }

    pub(super) async fn settle_grants(&self, issues: bool, conclusion: Conclusion) -> Result<(), DeploymentError> {
        if !self.grants.is_used() {
            return Ok(());
        }
        let ready = || self.hosts.values().filter(|host| host.reported().is_ok());
        let declared = |state: &Snapshot| self.grants.declaration(&self.connectivity(state), self.claimed.claim.scope().clone());
        let settled = loop {
            let observed = self.grants.observe(self.claimed.claim, &declared(&self.claimed.state())).await.map_err(DeploymentError::from);
            let known = self.claimed.state();
            let opened = self.rule_hosts(Change::Open, ready()).await;
            let admitted = Box::pin(self.claimed.admit_borrowers()).await;
            let settled = self.grants.settle(&self.claimed, &declared(&self.claimed.state()), |_| issues).await;
            let settled = DeploymentError::collected::<(), ()>([observed, opened, admitted, settled]);
            if settled.is_err() || self.claimed.state().lent_sources().eq(known.lent_sources()) {
                break settled;
            }
        };
        let closed = if conclusion == Conclusion::Complete { self.rule_hosts(Change::Set, ready()).await } else { Ok(()) };
        DeploymentError::collected([settled, closed])
    }

    // --- [RUNTIME]

    pub(super) async fn prepare(&self, name: &Name, step: &Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (host, claimed, project) = (self.host(name)?, &self.claimed, &self.claimed.project);
        let id = &host.machine.id;
        let within = operation_timeout(&step.change.address);
        let connection = Box::pin(claimed.first_login(host.machine, Identities::of(&claimed.state(), step))).await?;
        claimed.enroll(host.machine, self.state, &connection).await?;
        claimed.release_departed(&claimed.state(), id, &connection.clone().into(), within).await?;
        let workloads = gpu_requests(project, self.placement.runs_on(id));
        let is_dialed = |planned: &&Facts| planned.connection.config().host == connection.config().host;
        if host.planned.filter(is_dialed).filter(|_| workloads.is_empty()).and_then(|planned| planned.current(claimed.claim.lease())).is_none() {
            let connection = prepare_docker(connection, within / 2).await?;
            drop(host.observed.set(Box::pin(claimed.observe_host(connection, Some(&workloads))).await?));
        }
        let facts = host.facts().ok_or_else(|| host.unprepared())?;
        let Engine { docker, daemon, observed } = facts.engine().cloned().ok_or_else(|| servers::unsupported(host.machine, "Docker stopped answering during preparation"))?;
        let engine = daemon.info.id.as_deref().filter(|value| !value.is_empty());
        let planned = step.request.work_of::<work::machines::Runtime>();
        if planned.and_then(|planned| planned.engine.id()).is_some_and(|planned| Some(planned) != engine) {
            return Err(servers::unsupported(host.machine, "the Docker engine changed after planning"));
        }
        let (evidence, _) = claimed.observed(Some(self.state), |known| {
            let host = self.hosts.get(known).filter(|host| known == name || host.runtime.initialized() || self.is_known(known))?;
            Some((host.facts()?, host.runtime.get().map(|runtime| &*runtime.observed)))
        });
        let evidence = Evidence { hosts: self.connectivity(&claimed.state()).hosts.hosts().cloned().collect(), ..evidence };
        let memory = self.placement.admit(Some(id), &evidence)?.remove(id).unwrap_or_default();
        let machine = zirbana_machine::Machine::from(facts.connection.clone());
        if facts.lacks_registries() {
            let registry = claimed.registry()?;
            while_locked(&machine, EngineHome::System, async { Ok(Configuration::System.allow(&machine, &registry.connections).await?) }).await?;
        }
        if step.change.recorded {
            step.admit().await?;
            if planned.is_some_and(|planned| planned.upkeep.is_some()) {
                claimed.place_upkeep(&machine, &host.machine.upkeep, within).await?;
            }
            let state = claimed.state();
            let (address, policy) = (&step.change.address, self.connectivity(&state).host_policy(host.machine, facts));
            if self.changed_rules(name, &policy).contains(address) {
                claimed.install(address, host.machine, &machine, Change::Open, &policy).await?;
            }
            claimed.rule_host(host.machine, &machine, Change::Open, &policy).await?;
        }
        if claimed.environment.is_observed() {
            collection::persistent_journal(&machine).await?;
        }
        let outputs = Outputs::of::<work::machines::Runtime>(engine.map(str::to_owned));
        let recovery = claimed.claim.fenced(Docker::connect(docker.host().clone())?.with_request_timeout(Lifecycle::START_TIMEOUT.into()).project(project, docker.concurrency));
        let docker = claimed.claim.fenced(docker);
        let accelerators = facts.accelerators();
        let devices = accelerators.map(|held| held.inventory.claim(&workloads)).transpose().map_err(|error| DeploymentError::from(error).at(id))?.unwrap_or_default();
        let state = claimed.state();
        let connectivity = self.connectivity(&state);
        let is_member = |instance: &Instance<Hosting>| self.state.is_replicated(instance) && (instance.hosting.runs_on(name) || connectivity.poolers(instance).contains(id));
        let is_supervised = self.duties(host, &state).is_needed()
            || self.placement.resources.instances.iter().any(is_member)
            || self.placement.runs_on(id).any(|(run, _)| run.trigger.is_deferred() && self.includes(&(&run.process.app).into()))
            || host.containers.iter().any(|unit| unit.run.is_task() || unit.lifetime.is_some());
        let daemons = self.placement.resources.daemons.iter().filter(|unit| unit.on == *id && self.readiness(&(&unit.id).into()) == Readiness::Ready);
        let probed = daemons.filter(|unit| unit.keep.ready.is_some()).map(|unit| unit.scope);
        let scopes = probed.chain(is_supervised.then_some(Scope::System)).collect::<BTreeSet<_>>();
        let installing = OptionFuture::from((!scopes.is_empty()).then(async || {
            let release = claimed.host.engine.release(name, &facts.machine.platform.architecture).await?;
            step.admit().await?;
            install(&facts.services(), &release, &scopes).await?;
            Ok::<_, DeploymentError>(release.version)
        }));
        let settling = async {
            let (is_replacing, bridge) = (!observed.replacing().is_empty(), project.network());
            if is_replacing {
                docker.recover(|unit| self.owns(name, unit)).await?;
            }
            let is_joined = observed.networks.iter().any(|held| held.name.as_ref() == Some(&bridge.name)) || self.placement.runs_on(id).next().is_none();
            if !is_joined {
                docker.ensure_network(bridge).await?;
            }
            Ok::<_, DeploymentError>(if is_replacing || !is_joined { Arc::new(docker.observe().await?) } else { observed })
        };
        let (joined, installed) = tokio::join!(Box::pin(settling), Box::pin(installing));
        let (observed, installed) = both(joined, installed.transpose())?;
        let placed = state.placed_replicas(&self.placement);
        let is_left = |replica: &Replica| {
            let is_unplaced = self.placement.refused.is_empty() && !placed.contains(replica);
            is_unplaced && replica.machine() == Some(name) && claimed.claim.writes(&replica.owner) && state.services.server(&replica.owner).is_none()
        };
        claimed.claim.update(|next| next.forget_gone(&observed, is_left)).await?;
        drop(host.runtime.set(Runtime { docker, recovery, daemon, devices, observed, memory, installed }));
        Ok(outputs)
    }

    // --- [MESHES]

    pub(super) async fn change_membership(&self, name: &Name, id: Uuid, step: &mut Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (change, state, claimed) = (step.change, self.claimed.state(), &self.claimed);
        let Some(request) = change.work_of::<MembershipRequest>().filter(|_| change.action.is_change()) else { return Ok(Outputs::default()) };
        let machine = self.hosts.get(name).filter(|_| !state.target(name).is_down()).map(|host| host.machine);
        let removes = change.action == Action::Remove;
        let receipt = step.request.receipt_of::<MembershipRequest>().cloned();
        let (client, mesh, first) = match machine {
            declared if removes => {
                let (mesh, here) = (state.mesh(id), Address::from(StepKind::Machine(name)));
                let is_own = |address: &IpAddr| mesh.member(name).is_some_and(|joined| joined.membership.addresses.contains(address));
                let is_meshed = |address: &IpAddr| mesh.members().any(|(_, joined)| joined.membership.addresses.contains(address));
                self.require_unused(&change.address, |host, address| is_own(address) || declared.is_some() && *host == here && is_meshed(address)).await?;
                let former = state.declared.iter().flat_map(|environment| &environment.machines).find(|machine| machine.id.name() == name && !state.target(name).is_down());
                let client = match (declared, former) {
                    (Some(machine), _) => Some(claimed.client(machine, &state).await?),
                    (None, Some(machine)) => claimed.client(machine, &state).await.ok(),
                    (None, None) => None,
                };
                let joined = step.record.outputs_of::<MembershipRequest>().cloned();
                let leaving = joined.map(|JoinedMesh { request, membership }| MembershipStage::Leaving { request, membership: Some(membership) });
                let Some(first) = leaving.or(receipt) else { return Ok(Outputs::default()) };
                (client, None, first)
            }
            None => return Err(refused(&change.address, "belongs to a machine that is not declared")),
            Some(machine) => {
                let client = Box::pin(claimed.first_login(machine, Identities::of(&state, step))).await?;
                claimed.enroll(machine, &state, &client).await?;
                let is_dialed = |membership: &Membership| client.config().host.parse::<IpAddr>().is_ok_and(|host| membership.addresses.contains(&host));
                for former in state.displaced(name, id, request, enrollment(&change.address, &client)) {
                    let is_reached = former.mesh == id || !former.membership.is_some_and(is_dialed);
                    is_reached.ok_or_else(|| {
                        let mesh = &former.request.mesh;
                        let reason = format!("cannot leave {mesh} first, as SSH reaches the machine through it alone. Give it an address outside of it, or a `jump` host that has one");
                        refused(&change.address, reason)
                    })?;
                    step.perform(Box::pin(claimed.end_membership((name, Some(&client)), former, |member| self.leaves_mesh(former.mesh, member)))).await??;
                }
                let declared = self.inventory.mesh.as_ref().filter(|declared| declared.id == id).map(|declared| &declared.configuration);
                let mesh = match (request.address, declared) {
                    (None, _) => Some(claimed.accounts.mesh(&request.mesh).await?),
                    (Some(_), Some(MeshConfiguration::Wireguard(network))) if step.request.withdrawal().is_none() => {
                        let machines = [(machine.id.clone(), client.clone().into())].into();
                        Some(state.mesh(id).peers(network.clone(), BTreeMap::new()).network(&machines)?.into())
                    }
                    (Some(_), _) => None,
                };
                let first = receipt.unwrap_or_else(|| MembershipStage::Joining { request: enrollment(&change.address, &client), membership: None });
                (Some(client), mesh, first)
            }
        };

        let client = client.as_ref();
        let command = async |step: &mut Step<'_, Infrastructure>, stage: MembershipStage| match stage {
            MembershipStage::Joining { request, membership } => {
                let (client, mesh) = client.zip(mesh.as_ref()).ok_or_else(|| refused(&step.change.address, "joins a mesh that the environment does not declare"))?;
                let machine = client.clone().into();
                let enrollment = Enrollment { request, name: name.as_ref(), within: step.remaining()? };
                match step.perform(mesh.join(&machine, &enrollment)).await? {
                    Ok(membership) => Ok(Next::Complete(Outputs::of::<MembershipRequest>(JoinedMesh { request, membership }))),
                    Err(MeshError::Exposed { membership: exposed, .. }) if membership.is_none() => Ok(Next::Stage(MembershipStage::Joining { request, membership: Some(*exposed) })),
                    Err(error) => Err(error.into()),
                }
            }
            MembershipStage::Leaving { request: peer, membership } => {
                let leaving = MeshEnrollment { id: peer, mesh: id, request, membership: membership.as_ref() };
                step.perform(Box::pin(self.claimed.end_membership((name, client), leaving, |member| self.leaves_mesh(id, member)))).await??;
                Ok(if removes { Next::Complete(Outputs::default()) } else { Next::Undone { reason: "a newer declaration took its place".to_owned() } })
            }
        };
        step.proceed(first, command).await
    }

    pub(super) async fn connect_mesh(&self, id: Uuid, step: &Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (change, state) = (step.change, self.claimed.state());
        match (change.work_of::<MeshConfiguration>().filter(|_| change.action.is_change()), change.action) {
            (None, _) | (Some(MeshConfiguration::Wireguard(_)), Action::Remove) => Ok(Outputs::default()),
            (Some(MeshConfiguration::Account(mesh)), action) => {
                let mut admitted = self.claimed.shared.meshes.lock().await;
                let stays = |_: &Name| action != Action::Remove;
                let external = step.perform(self.claimed.admit_members(id, mesh, stays)).await??;
                admitted.insert(id, (self.claimed.connections(state.mesh(id), stays), external));
                Ok(Outputs::of::<MeshConfiguration>(BTreeMap::new()))
            }
            (Some(MeshConfiguration::Wireguard(network)), _) => {
                let hosts = self.mesh_hosts(id, network, &state).await;
                step.perform(self.connect(state.mesh(id).peers(network.clone(), hosts.clone()))).await??;
                Ok(Outputs::of::<MeshConfiguration>(hosts))
            }
        }
    }

    pub(super) async fn leave_ranges(&self, id: Uuid, step: &Step<'_, Infrastructure>) -> Result<(), DeploymentError> {
        let state = self.claimed.state();
        let mesh = state.mesh(id);
        let Some(peers) = mesh.wireguard() else { return Ok(()) };
        let range = IpNet::V4(peers.declared.range);
        let is_current = |address: &IpAddr| range.contains(address);
        let addresses = mesh.present().flat_map(|(_, joined)| joined.membership.addresses.iter().copied());
        let former = addresses.filter(|address| !is_current(address)).collect::<BTreeSet<_>>();
        if former.is_empty() {
            return Ok(());
        }
        self.require_unused(&step.change.address, |_, address| former.contains(address)).await?;
        step.admit().await?;
        let members = peers.declared.members.clone();
        let untold = self.connect(Peers { ranges: NEBTreeSet::new(peers.declared.range), ..peers }).await?;
        let told = members.keys().map(Id::name).filter(|member| !untold.contains::<str>(member.as_ref())).collect::<BTreeSet<_>>();
        for (machine, _) in mesh.present().filter(|(machine, _)| told.contains(machine)) {
            let member = Address::from(StepKind::Membership(machine, &id));
            let narrowed = |joined: JoinedMesh| match NEBTreeSet::try_from_set(joined.membership.addresses.iter().copied().filter(is_current).collect()) {
                Some(addresses) => JoinedMesh { membership: Membership { addresses, ranges: [range].into(), ..joined.membership }, ..joined },
                None => joined,
            };
            self.claimed.claim.record(&member, |record| record.revise_outputs::<MembershipRequest>(narrowed)).await?;
        }
        Ok(())
    }

    async fn connect(&self, peers: Peers<'_>) -> Result<BTreeSet<String>, DeploymentError> {
        const THREE_HANDSHAKES: Duration = Duration::from_secs(15);
        let turn = self.claimed.shared.meshes.lock().await;
        let state = self.claimed.state();
        let mesh = state.mesh(peers.mesh.id);
        let peers = Peers { mesh, ..peers }.among(|machine| mesh.is_member(machine.name()));
        let machines = self.claimed.reach(peers.declared.members.keys(), &state).await;
        let network = peers.network(&machines)?;
        self.claimed.admit_peers(machines.iter().map(|(member, host)| (member, host, peers.policy(member)))).await?;
        let untold = require_told(network.connect().await, self.review.machine().map(|cut| cut.machine.name()))?;
        drop(turn);
        let closed = self.claimed.closed_ports(&peers, &network, &network.evidence(THREE_HANDSHAKES).await.unreached).await;
        self.notes.lock().insert(mesh.id, closed);
        Ok(untold)
    }

    async fn mesh_hosts(&self, id: Uuid, network: &WireguardNetwork, state: &Snapshot) -> BTreeMap<Id<{ Kind::Machine }>, networks::Host<Address>> {
        let declared = network.members.keys().filter_map(|member| self.hosts.get(member.name()));
        let read = join_all(declared.map(async |host| {
            let observing = async {
                let server = self.claimed.server(host.machine, state.into()).await?;
                let facts = match host.facts() {
                    Some(_) => None,
                    None => Some(Box::pin(self.claimed.observe_host(self.claimed.client(host.machine, state).await?, None)).await?),
                };
                Ok::<_, DeploymentError>((facts, server))
            };
            (host, observing.await.inspect_err(|error| tracing::warn!(machine = %host.machine.id, %error, "its addresses were not read, so the mesh goes on with those it had")).ok())
        }));
        let read = read.await;
        let fresh = read.iter().filter_map(|(host, read)| {
            let (facts, server) = read.as_ref()?;
            Some((host.machine.id.name(), Reported { facts: facts.as_ref().or(host.facts()), server: server.as_ref() }))
        });
        let connectivity = self.claimed.connectivity(&self.placement, state, self.reports().refreshed(fresh));
        let recorded = state.mesh(id).wireguard().map(|peers| peers.hosts);
        let hosts = read.iter().filter_map(|(host, read)| {
            let machine = &host.machine.id;
            let current = read.as_ref().and_then(|_| connectivity.hosts.host(&machine.into())).cloned().map(networks::Host::underlay);
            Some((machine.clone(), current.or_else(|| recorded.as_ref()?.get(machine).cloned())?))
        });
        hosts.collect()
    }

    async fn require_unused(&self, address: &Address, is_left: impl Fn(&Address, &IpAddr) -> bool) -> Result<(), DeploymentError> {
        let connected = self.hosts.values().filter_map(|host| Some((&host.machine.id, host.reported().ok()?.connection.config().host.parse::<IpAddr>().ok()?)));
        let logins = connected.filter(|(machine, dialed)| is_left(&(*machine).into(), dialed)).map(|(machine, _)| machine).collect::<Vec<_>>();
        let alone = || format!("stays, as SSH reaches {} through it alone. Give them an address outside of it, or a `jump` host that has one", logins.iter().format(", "));
        logins.is_empty().ok_or_else(|| refused(address, alone()))?;
        self.claimed.claim.update(Snapshot::settle_paths).await?;
        let current = self.claimed.claim.current().await?;
        let callers = current.callers_through(is_left);
        callers.is_empty().ok_or_else(|| {
            let reason = Pending::Awaiting(format!("{} still use it", callers.iter().format(", ")));
            ChangeError { address: address.clone(), request: None, fault: Fault::Unfinished(reason) }.into()
        })
    }

    // --- [STORAGE]

    pub(super) async fn mount_disk(&self, name: &Name, step: &mut Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (state, address) = (&self.claimed.state(), Address::from(Segment::Disk(name.clone())));
        let disk = self.claimed.require::<Disk>(name)?;
        let machine = &self.host(disk.on.name())?.ready()?.docker.host().machine;
        let asset = self.claimed.asset(&address, Identities::of(state, step)).await?;
        let guest = step.bounded(asset.guest_disk()).await??;
        guest.prepare(&self.claimed, machine, state, step).await
    }

    pub(super) async fn volume(&self, name: &Name, request: Uuid) -> Result<(), DeploymentError> {
        let volume = self.placement.resources.volumes.iter().find(|volume| volume.id.name() == name).ok_or_else(|| DeploymentError::unplanned(name))?;
        let state = self.claimed.state();
        let volume = &*state.volumes.in_place(volume);
        let provide = async |on: &Id<{ Kind::Machine }>| {
            let Runtime { docker, observed, .. } = self.host(on.name())?.ready()?;
            containers::volumes::Declaration { docker, observed, volume, request, on: Some(on), machine: &docker.host().machine, home: EngineHome::System }.provide(self.claimed.claim).await
        };
        if let Some(filesystem) = volume.shared_filesystem() {
            let mounted = volume.on.machines().filter(|on| state.shared_mount(filesystem, on.name()).is_ok());
            let mounted = mounted.sorted_by_key(|on| state.file_server(filesystem) != Some(*on));
            let unmounted = || refused(&(&volume.id).into(), format!("needs {filesystem}, which none of its machines has mounted"));
            return first_success(mounted, provide).await?.ok_or_else(unmounted);
        }
        let machines = volume.on.machines().filter(|on| self.prepares(&Address::from(*on))).collect::<Vec<_>>();
        let clusters = volume.on.clusters().collect::<Vec<_>>();
        (!machines.is_empty() || !clusters.is_empty()).ok_or_else(|| refused(&Address::from(&volume.id), "has no machine and no cluster to stand on"))?;
        let claiming = clusters.into_iter().map(|cluster| self.claimed.provide_claim(cluster, volume));
        let preparing = machines.into_iter().map(provide);
        let (prepared, claimed) = tokio::join!(join_all(preparing), join_all(claiming));
        DeploymentError::collected(prepared.into_iter().chain(claimed))
    }

    pub(super) async fn restore_files(&self, execution: &Execution<Infrastructure>) -> Result<(), DeploymentError> {
        let state = self.claimed.state();
        let Some((environment, filesystems)) = self.claimed.remaining_exports(&state, &execution.unfinished.keys().cloned().collect()) else { return Ok(()) };
        let operator = self.claimed.with_environment(&environment);
        let connectivity = operator.connectivity(&self.placement, &state, self.reports());
        let is_kept = |desired: &Desired<Infrastructure>| matches!(desired.work, Work::Export(_) | Work::Mount(_)) && filesystems.iter().any(|filesystem| filesystem.contains(&desired.address));
        let changes = exports::changes(&connectivity).into_iter().chain(mounts::changes(&connectivity)).filter(is_kept).map(|Desired { address, work, .. }| {
            let server = address.owner();
            let dependencies = (server != address).then(|| (server, BTreeSet::new())).into_iter().collect();
            graph::Change { dependencies, reason: Reason::Unfinished, ..state.change(address, Action::Update, work) }
        });
        let executor = Executor { claimed: self.claimed.context(), machines: &self.claimed.environment.machines, .. };
        executor.execute(Graph::new(changes, &state.records)?, async |step| Box::pin(self.change_files(&environment, step)).await).await.completed().map(drop)
    }

    pub(super) async fn change_files(&self, environment: &Environment, step: &mut Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (state, address) = (self.claimed.state(), &step.change.address);
        let operator = self.claimed.with_environment(environment);
        let connectivity = operator.connectivity(&self.placement, &state, self.reports());
        match (StepKind::of(address), &step.change.work) {
            (Some(kind @ (StepKind::Mount(_, on) | StepKind::MountRelease(_, on))), _) => {
                let client = Box::pin(self.claimed.first_login(self.host(on)?.machine, Identities::of(&state, step))).await?.into();
                match (kind, step.change.action) {
                    (StepKind::MountRelease(..), _) => mounts::unmount(&self.claimed, &client, step).await,
                    (_, Action::Remove) => mounts::release(&client, step).await,
                    _ => mounts::mount(&self.claimed, &client, &connectivity, step).await,
                }
            }
            (_, Work::Export(export)) => {
                let host = self.host(export.on.name())?;
                self.claimed.export(&connectivity, host.machine, host.reported()?, step).await
            }
            _ => {
                let leaving = operator.leaving_exports(&state, step);
                let serving = leaving.first().map(|export| export.work.on.name()).filter(|server| !state.target(*server).is_down());
                if let Some(host) = serving.and_then(|server| self.hosts.get(server)) {
                    let server = Box::pin(self.claimed.first_login(host.machine, Identities::of(&state, step))).await?.into();
                    step.perform(exports::withdraw(&server, leaving, step.remaining()?)).await??;
                }
                Ok(Outputs::default())
            }
        }
    }

    // --- [SUPERVISION]

    pub(super) async fn supervise(&self, name: &Name, step: &Step<'_, Infrastructure>) -> Result<(), DeploymentError> {
        let host = self.host(name)?;
        let (id, runtime, state, complete) = (&host.machine.id, host.ready()?, self.claimed.state(), self.is_complete());
        let facts = host.reported()?;
        let units = ProjectServices::new(&self.claimed, facts.services(), Some(id));

        let exchange = self.exchange(host.instances.iter().map(Instance::name)).await;
        let assigned = self.duties(host, &state);
        let connectivity = self.connectivity(&state);
        let relaying = assigned.hosted.map(async |_| {
            let relays = RelayHost { exchange: &exchange, connectivity: &connectivity, machine: id };
            let (relay, given) = relays.relay(Some(&units.manager.machine)).await?;
            self.record_paths(&relays.caller(), &id.into(), &given).await?;
            Ok(relay)
        });
        let relay = OptionFuture::from(relaying).await.unwrap_or(Ok(None));
        let selects = |owner: &Address| self.readiness(owner) == Readiness::Ready;
        let programs = units.programs(&self.placement.resources.daemons, selects);
        let (mut duties, Programs { daemons: here, services: declared, failures }) = tokio::join!(Box::pin(assigned.read(relay, &facts.machine.platform.architecture)), programs);
        failures.iter().filter(|(owner, _)| selects(owner)).for_each(|(owner, error)| step.settle_part(owner, Err(error.clone())));
        step.admit().await?;

        let beside = declared.into_iter().chain(duties.values().filter_map(|service| service.as_ref().ok()?.clone())).collect::<Vec<_>>();
        let observer = runtime.installed.as_ref().map(|version| assigned.assigned_monitor(&units.manager, version, &beside, complete));
        let observer = OptionFuture::from(observer).await.transpose().map(Option::flatten);
        let services = beside.into_iter().chain(observer.as_ref().ok().into_iter().flatten().cloned()).collect::<Vec<_>>();
        duties.insert(HostDuty::Monitor, observer);

        let is_included = |unit: &UnitName| match unit {
            UnitName::Duty(duty) => duties.get(duty).map_or(complete, |service| service.as_ref().is_ok_and(|service| service.is_some() || complete)),
            UnitName::Daemon(daemon) => {
                let (address, located) = (Address::from(daemon), here.iter().find(|located| located.id == *daemon));
                let is_open = !failures.contains_key(&address) && selects(&address) && !self.keeps(&address);
                is_open && located.map_or(complete, |daemon| !self.claimed.values().is_bound(daemon))
            }
            UnitName::Member(_) | UnitName::Router(_) => false,
        };
        let observed = self.inventory.units.get(name).filter(|_| host.planned.is_some_and(|planned| planned.current(self.claimed.claim.lease()).is_some()));
        let supervised = units.reconcile(&services, &is_included, observed).await;
        if supervised.is_ok() {
            let included = services.iter().filter_map(|service| Some((units.unit(&service.id.name).filter(is_included)?.owner(Some(id))?, service)));
            included.for_each(|(owner, service)| {
                let daemon = here.iter().find(|daemon| Address::from(&daemon.id) == owner);
                step.settle_part(&owner, daemon.map_or_else(|| units.duty(service), |daemon| units.daemon(service, daemon, &state)));
            });
        }
        let unread = duties.into_values().filter_map(Result::err);
        DeploymentError::all(supervised.err().into_iter().chain(unread))
    }

    pub(super) async fn bound_daemon(&self, owner: &Address, step: &Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let daemon = self.placement.daemon(owner).ok_or_else(|| refused(owner, "is no longer declared"))?;
        let units = ProjectServices::new(&self.claimed, self.host(daemon.on.name())?.reported()?.services(), Some(&daemon.on));
        let Programs { services, failures, .. } = units.programs(&self.placement.resources.daemons, |address| address == owner).await;
        DeploymentError::all(failures.into_values())?;
        let trust = trust(EngineHome::new(daemon.scope, &units.manager.home), &self.claimed.project);
        let supplied = self.supplied(&daemon.on, &Probe::Host(&units.manager.machine), &self.claimed.values().daemon(daemon), Some(trust)).await?;
        step.admit().await?;
        units.bind(services, daemon, supplied, &self.claimed.state()).await
    }

    fn duties<'held>(&'held self, host: &'held Host<'run>, state: &'held Snapshot) -> HostDuties<'held> {
        let machine = &host.machine.id;
        let hosted = self.serves(&self.placement, machine.name()).then_some(host.instances.as_slice());
        HostDuties { operator: &self.claimed, placement: &self.placement, state, machine, entrances: &self.entrances, hosted }
    }
}
