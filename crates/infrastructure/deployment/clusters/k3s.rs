use core::net::IpAddr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep, timeout};
use zirbana::backups::{BackupSchedule, Backups};
use zirbana::cluster::{Cluster, Distribution, K3s};
use zirbana::environment::Environment;
use zirbana::machine::{Machine, Reach};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_docker::Project;
use zirbana_firewall::{Admission, Forwarding};
use zirbana_k3s::configuration::{self, Node, NodeName, Role, Token};
use zirbana_k3s::membership::{self, Action, Cordon, Departure, Topology};
use zirbana_k3s::release::Release;
use zirbana_k3s::{K3sError, Members, Policy, recovery, snapshots};
use zirbana_kubernetes::nodes::{Drain, Loss, Readiness};
use zirbana_machine::facts::network::Interface;
use zirbana_provisioning::errors::{ChangeError, Fault, Pending};
use zirbana_provisioning::execution::Step;
use zirbana_ssh::Client;
use zirbana_state::{Scope, StateFailure};

use crate::DeploymentError;
use crate::changes::machine_address;
use crate::definition::target;
use crate::errors::refused;
use crate::host::{Host, Run};
use crate::machines::connections::Connections;
use crate::machines::{self, fencing};
use crate::network::connectivity::Connectivity;
use crate::operator::Operator;
use crate::state::availability::{Availability, Cause, Evidence, Vacancy};
use crate::state::work::clusters::{self, ClusterDetails, ClusterTokens, Member};
use crate::state::work::servers::HostedServer;
use crate::state::work::{Infrastructure, Outputs, Resource, Secrets};
use crate::state::{Claim, Snapshot};

// --- [VALUES] --------------------------------------------------------------------------

const PAUSE: Duration = Duration::from_secs(2);

const TURN: Duration = Duration::from_secs(30);

const UNATTENDED: Duration = Duration::from_mins(30);

const LOST: &str = "has no server left that holds its state. Go back to a snapshot with `zirbana cluster recover`";

// --- [TYPES] ---------------------------------------------------------------------------

struct Installation {
    address: Address,
    topology: Topology,
    names: BTreeMap<NodeName, Id<{ Kind::Machine }>>,
    returning: BTreeSet<NodeName>,
    machines: BTreeMap<NodeName, zirbana_machine::Machine>,
    policy: Policy,
}

impl Installation {
    const fn members<'run>(&'run self, fenced: &'run BTreeSet<NodeName>) -> Members<'run> { Members { topology: &self.topology, machines: &self.machines, fenced, policy: &self.policy } }

    fn fences<'state>(&self, state: &'state Snapshot, node: &NodeName) -> impl Iterator<Item = &'state Address> + use<'state> {
        let machine = self.names.get(node).map(Id::name);
        let (whole, member) = (machine.map(|name| machine_address(name, None)), machine.map(|name| self.address.child(Segment::Machine(name.clone()))));
        let condition = machine.and_then(|name| state.condition(name));
        let is_lost = self.returning.contains(node) || machine.is_some_and(|name| state.is_off(name));
        condition.into_iter().flat_map(|condition| condition.fences.keys()).filter(move |fence| Some(*fence) == member.as_ref() || is_lost && Some(*fence) == whole.as_ref())
    }

    fn fenced(&self, state: &Snapshot) -> BTreeSet<NodeName> { self.names.keys().filter(|node| self.fences(state, node).next().is_some()).cloned().collect() }

    async fn lift(&self, claim: &Claim, node: &NodeName) -> Result<(), DeploymentError> {
        let state = claim.state();
        let member = self.fences(&state, node).filter(|fence| self.address.contains(fence)).cloned().collect::<BTreeSet<_>>();
        match self.names.get(node).filter(|_| !member.is_empty()) {
            Some(machine) => fencing::lift(claim, machine.name(), &member).await,
            None => Ok(()),
        }
    }

    fn joining(&self, command: &membership::Command) -> Option<&Id<{ Kind::Machine }>> { if let Action::Join { node, .. } = command.action() { self.names.get(node) } else { None } }

    async fn next(&self, claim: &Claim) -> Result<(BTreeSet<NodeName>, membership::Step), DeploymentError> {
        let fenced = self.fenced(&claim.state());
        let observation = self.members(&fenced).observe().await?;
        let order = self.topology.next(&observation, &fenced);
        Ok((fenced, order))
    }

    async fn proceed(&self, claim: &Claim, patience: Duration) -> Result<Vacancy, DeploymentError> {
        let deadline = Instant::now() + patience;
        loop {
            let (fenced, order) = self.next(claim).await?;
            match order {
                membership::Step::Settled => break Ok(Vacancy::Ready),
                membership::Step::Wait(reason) if reason.is_transient() && Instant::now() < deadline => sleep(PAUSE).await,
                membership::Step::Wait(reason) => break Ok(Vacancy::Waiting { reason: format!("{}: {reason}", self.address) }),
                membership::Step::Run(command) if matches!(command.action(), Action::Found(_)) => break Ok(Vacancy::Waiting { reason: format!("{} {LOST}", self.address) }),
                membership::Step::Run(command) => {
                    let forgotten = if let Action::Forget { node, .. } = command.action() { Some(node.clone()) } else { None };
                    claim.admit().await?;
                    self.members(&fenced).run(command).await?;
                    if let Some(node) = forgotten {
                        self.lift(claim, &node).await?;
                    }
                }
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INSTALLATION]

pub(crate) async fn converge(
    connectivity: &Connectivity<'_>,
    connections: &Connections<'_>,
    claim: &Claim,
    cluster: &Cluster,
    step: &mut Step<'_, Infrastructure, DeploymentError>,
) -> Result<(BTreeMap<Id<{ Kind::Machine }>, Member>, ClusterTokens, Vec<snapshots::Snapshot>), DeploymentError> {
    let address = Address::from(&cluster.id);
    let k3s = cluster.k3s().ok_or_else(|| refused(&address, "runs no K3s"))?;
    let state = claim.state();
    let details = state.outputs::<clusters::Cluster>(&address);
    let is_recovering = details.is_some_and(|details| details.recovery.is_some());
    (!is_recovering).ok_or_else(|| refused(&address, "has a recovery that is not over. Go on with `zirbana cluster recover`"))?;
    let recorded = details.map(|details| &details.members);
    let kept = step.secrets().and_then(clusters::Cluster::secrets).or_else(|| state.secrets::<clusters::Cluster>(&address)).filter(|tokens| tokens.current.is_some()).cloned();
    let tokens = kept.map_or_else(|| drawn(&address, ClusterTokens::default()), Ok)?;
    if step.secrets().is_none() {
        step.keep_secrets(Secrets::Cluster(tokens.clone())).await?;
    }
    let saving = Saving::read(connections.operator, connectivity.environment.backup.as_ref(), &cluster.id).await?;
    let members = located(connectivity, k3s, recorded)?;
    let former = recorded.into_iter().flat_map(BTreeMap::keys).filter(|member| !members.contains_key(*member));
    let clients = opened(connections, members.keys().chain(former), &state).await;
    let installation = installation((&address, k3s, current(&address, &tokens)?), &members, &clients, &saving)?;
    let is_whole = connectivity.environment.machines.iter().all(|machine| claim.writes(&Address::from(&machine.id)));
    open_ports(claim, (connectivity.project, connectivity.environment), (&installation.topology.cluster, k3s, &members), &clients).await?;
    loop {
        let (fenced, order) = installation.next(claim).await?;
        match order {
            membership::Step::Settled => break,
            membership::Step::Wait(reason) if reason.is_transient() => step.pause(PAUSE, &reason.to_string()).await?,
            membership::Step::Wait(reason) => {
                let fault = Fault::Unfinished(Pending::Awaiting(reason.to_string()));
                return Err(ChangeError { address, request: None, fault }.into());
            }
            membership::Step::Run(command) if details.is_some() && matches!(command.action(), Action::Found(_)) => return Err(refused(&address, LOST)),
            membership::Step::Run(command) if is_whole && installation.joining(&command).and_then(|joining| unadmitted(&claim.state(), connectivity.environment, &cluster.id, joining)).is_some() => {
                step.pause(PAUSE, "a server it uses does not admit its next member yet").await?;
            }
            membership::Step::Run(command) => {
                let forgotten = if let Action::Forget { node, .. } = command.action() { Some(node.clone()) } else { None };
                tracing::info!(cluster = %cluster.id, "{command}");
                step.admit().await?;
                step.bounded(installation.members(&fenced).run(command)).await??;
                if let Some(node) = forgotten {
                    installation.lift(claim, &node).await?;
                }
            }
        }
    }
    for node in installation.names.keys() {
        installation.lift(claim, node).await?;
    }
    let listed = installation.members(&BTreeSet::new()).snapshots().await;
    let snapshots = listed.unwrap_or_else(|_| details.map_or_default(|details| details.snapshots.clone()));
    Ok((members, ClusterTokens { former: None, ..tokens }, snapshots))
}

pub(crate) async fn remove(connections: &Connections<'_>, claim: &Claim, id: &Id<{ Kind::Cluster }>, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
    let address = Address::from(id);
    let state = claim.state();
    let Some(Recorded { k3s, members, token }) = Recorded::read(&state, &address)? else { return Ok(()) };
    let clients = opened(connections, members.keys(), &state).await;
    let silent = members.keys().filter(|member| !clients.contains_key(*member) && !state.is_down(member.name())).join(", ");
    silent.is_empty().ok_or_else(|| refused(&address, format!("cannot be removed while {silent} does not answer")))?;
    let installation = installation((&address, k3s, token), &members, &clients, &Saving::default())?;
    let fenced = installation.fenced(&state);
    step.admit().await?;
    step.bounded(installation.members(&fenced).uninstall()).await?.map_err(DeploymentError::from)
}

pub(super) async fn connect(connections: &Connections<'_>, cluster: &Cluster, k3s: &K3s) -> Result<zirbana_kubernetes::Cluster, DeploymentError> {
    let state = connections.operator.state().await?;
    let clients = opened(connections, &k3s.servers, &state).await;
    let servers = NEVec::try_from_vec(clients.into_values().map(zirbana_machine::Machine::from).collect());
    let servers = servers.ok_or_else(|| refused(&Address::from(&cluster.id), "has no server that answers"))?;
    zirbana_k3s::connect(servers).await.map_err(DeploymentError::from)
}

// --- [TURNS]

pub(super) async fn vacate(operator: &Operator<'_>, claim: &Claim, cluster: &Cluster, machine: &Machine) -> Result<Vacancy, DeploymentError> {
    let (address, state) = (Address::from(&cluster.id), claim.state());
    let Some((Recorded { k3s, members, token }, environment)) = Recorded::read(&state, &address)?.filter(|recorded| recorded.members.contains_key(&machine.id)).zip(operator.environment) else {
        return Ok(Vacancy::Ready);
    };
    let clients = opened(&operator.connections(environment), members.keys(), &state).await;
    let saving = Saving::applied(operator, &state, &cluster.id).await?;
    let is_final = matches!(state.availability(machine), Availability::Cordoned { cause: Cause::Replacement | Cause::Retirement, .. });
    if !is_final {
        let (installation, node) = (installation((&address, k3s, token), &members, &clients, &saving)?, node_name(&machine.id));
        let fenced = installation.fenced(&state);
        let members = installation.members(&fenced);
        let observation = members.observe().await?;
        return match observation.absence(&node, Departure::Temporary) {
            Err(reason) => Ok(Vacancy::Waiting { reason: format!("{address}: {reason}") }),
            Ok(_) => {
                claim.admit().await?;
                match members.drain(&node, Cordon::Maintenance).await {
                    Err(occupied @ K3sError::Occupied { .. }) => Ok(Vacancy::Waiting { reason: format!("{address}: {occupied}") }),
                    drained => drained.map(|()| Vacancy::Ready).map_err(DeploymentError::from),
                }
            }
        };
    }
    let servers = k3s.servers.iter().filter(|server| **server != machine.id).cloned().collect::<Vec<_>>();
    match NEVec::try_from_vec(servers) {
        None => Ok(Vacancy::Waiting { reason: format!("{address} has no other server. Add one and let it join first") }),
        Some(servers) => {
            let agents = k3s.agents.iter().filter(|agent| **agent != machine.id).cloned().collect();
            let (left, others) = (K3s { servers, agents, ..k3s.clone() }, members.iter().filter(|(member, _)| **member != machine.id).map(|(member, known)| (member.clone(), known.clone())).collect());
            installation((&address, &left, token), &others, &clients, &saving)?.proceed(claim, TURN).await
        }
    }
}

pub(super) async fn give_up(operator: &Operator<'_>, claim: &Claim, cluster: &Cluster, machine: &Machine) -> Result<Vacancy, DeploymentError> {
    let (address, name, state) = (Address::from(&cluster.id), machine.id.name(), claim.state());
    let Some(environment) = operator.environment.filter(|_| state.is_off(name) && is_installed(&state, cluster)) else { return Ok(Vacancy::Ready) };
    let fence = state.condition(name).and_then(|condition| condition.fences.get(&machine_address(name, None)));
    let is_proven = matches!(fence.map(|fenced| &fenced.evidence), Some(Evidence::Off { .. } | Evidence::Suspended { .. } | Evidence::Gone { .. }));
    let giving_up = async {
        let (kubernetes, node) = (operator.connections(environment).cluster(cluster).await?, node_name(&machine.id).to_string());
        match kubernetes.node(&node).await?.filter(|known| !known.is_out_of_service) {
            None => Ok(Vacancy::Ready),
            Some(known) if !is_proven && known.readiness == Readiness::Ready => Ok(Vacancy::Waiting { reason: format!("{address} still hears from {}", machine.id) }),
            Some(_) => {
                claim.admit().await?;
                kubernetes.take_out_of_service(&node).await?;
                Ok::<_, DeploymentError>(Vacancy::Ready)
            }
        }
    };
    timeout(TURN, giving_up).await.unwrap_or_else(|_| Ok(Vacancy::Waiting { reason: format!("{address} does not answer") }))
}

pub(super) async fn readmit(operator: &Operator<'_>, claim: &Claim, cluster: &Cluster, machine: &Machine) -> Result<Vacancy, DeploymentError> {
    let (address, state) = (Address::from(&cluster.id), claim.state());
    let Some((Recorded { k3s, mut members, token }, environment)) = Recorded::read(&state, &address)?.filter(|recorded| recorded.members.contains_key(&machine.id)).zip(operator.environment) else {
        return Ok(Vacancy::Ready);
    };
    if let Some(server) = unadmitted(&state, environment, &cluster.id, &machine.id) {
        return Ok(Vacancy::Waiting { reason: format!("{address}: {server} does not admit {} yet", machine.id) });
    }
    let clients = opened(&operator.connections(environment), members.keys(), &state).await;
    let saving = Saving::applied(operator, &state, &cluster.id).await?;
    let (Some(client), Some(former)) = (clients.get(&machine.id), members.get(&machine.id).map(|member| member.address)) else {
        return Ok(Vacancy::Waiting { reason: format!("{address}: {} does not answer", machine.id) });
    };
    let present = moved(&client.clone().into(), former, state.mesh_address(machine.id.name())).await?;
    let present = present.ok_or_else(|| refused(&address, format!("finds no address of {} in the network of its former one, {former}", machine.id)))?;
    members.entry(machine.id.clone()).and_modify(|member| member.address = present);
    let node = node_name(&machine.id);
    let installation = Installation { returning: [node.clone()].into(), ..installation((&address, k3s, token), &members, &clients, &saving)? };
    let others = members.keys().filter(|member| **member != machine.id).map(|member| machine_address(member.name(), Some(Segment::Runtime)));
    let unclaimed = others.chain([address.clone()]).filter(|part| !claim.writes(part)).collect::<BTreeSet<_>>();
    let beside = match OptionFuture::from((!unclaimed.is_empty()).then(|| claim.beside(unclaimed))).await.transpose() {
        Err(held @ StateFailure::Held { .. }) => return Ok(Vacancy::Waiting { reason: held.to_string() }),
        beside => beside?,
    };
    let holding = beside.as_ref().unwrap_or(claim);
    let returning = async {
        let (own, hosts) = ((&operator.project, environment), (&installation.topology.cluster, k3s, &members));
        open_ports(claim, own, hosts, &clients).await?;
        open_ports(holding, own, hosts, &clients).await?;
        let vacancy = installation.proceed(claim, TURN).await?;
        if vacancy == Vacancy::Ready {
            claim.admit().await?;
            installation.members(&BTreeSet::new()).readmit(&node, Cordon::Maintenance).await?;
            installation.lift(claim, &node).await?;
            let recording = holding.record(&address, |record| {
                if let Some(Outputs::Cluster(details)) = record.outputs_mut().map(|outputs| &mut outputs.values) {
                    details.members.entry(machine.id.clone()).and_modify(|member| member.address = present);
                }
            });
            recording.await?;
        }
        Ok::<_, DeploymentError>(vacancy)
    };
    let returned = returning.await;
    match beside {
        Some(beside) => beside.finish(returned).await,
        None => returned,
    }
}

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let named = target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let state = run.bounded(async || operator.state().await).await?;
    let is_steady = |cluster: &&Cluster| {
        let details = state.outputs::<clusters::Cluster>(&Address::from(&cluster.id));
        let mut members = named.machines.iter().filter(|machine| cluster.members().any(|member| *member == machine.id));
        !state.is_stopped() && cluster.k3s().is_some() && details.is_some_and(|details| details.recovery.is_none()) && members.all(|member| state.availability(member).accepts_work())
    };
    let looking = named.clusters.iter().filter(is_steady).map(async |cluster| {
        let converging = async |claim: &Claim| {
            let state = claim.state();
            let installed = Installed::open(&operator, cluster, &state).await?;
            let vacancy = installed.installation.proceed(claim, UNATTENDED).await?;
            installed.record_snapshots(claim).await?;
            if vacancy == Vacancy::Ready && installed.tokens.former.is_some() {
                installed.end_rotation(claim).await?;
            }
            Ok::<_, DeploymentError>(vacancy)
        };
        let looked = Box::pin(operator.claimed(run, Scope::write([Address::from(&cluster.id)]), format_args!("look after {}", cluster.id), converging)).await?;
        if let Vacancy::Waiting { reason } = looked {
            tracing::info!(cluster = %cluster.id, reason, "a cluster waits");
        }
        Ok::<_, DeploymentError>(())
    });
    DeploymentError::all(join_all(looking).await.into_iter().filter_map(Result::err))
}

// --- [REQUESTS]

pub(crate) struct Installed<'state> {
    address: Address,
    tokens: &'state ClusterTokens,
    details: &'state ClusterDetails,
    k3s: &'state K3s,
    clients: BTreeMap<Id<{ Kind::Machine }>, Client>,
    members: BTreeMap<Id<{ Kind::Machine }>, Member>,
    installation: Installation,
    fenced: BTreeSet<NodeName>,
}

pub(crate) fn is_installed(state: &Snapshot, cluster: &Cluster) -> bool { state.outputs::<clusters::Cluster>(&Address::from(&cluster.id)).is_some() }

impl<'state> Installed<'state> {
    pub(crate) async fn open(operator: &Operator<'_>, cluster: &Cluster, state: &'state Snapshot) -> Result<Self, DeploymentError> {
        let address = Address::from(&cluster.id);
        let absent = || refused(&address, "has no K3s that this environment installed");
        let recorded = Recorded::read(state, &address)?.zip(state.outputs::<clusters::Cluster>(&address)).zip(state.secrets::<clusters::Cluster>(&address));
        let ((Recorded { k3s, mut members, token }, details), tokens) = recorded.ok_or_else(absent)?;
        let environment = operator.environment.ok_or_else(absent)?;
        let clients = opened(&operator.connections(environment), members.keys(), state).await;
        for (machine, member) in &mut members {
            if let Some(client) = clients.get(machine) {
                let present = moved(&client.clone().into(), member.address, state.mesh_address(machine.name())).await?;
                member.address = present.unwrap_or(member.address);
            }
        }
        let saving = Saving::applied(operator, state, &cluster.id).await?;
        let installation = installation((&address, k3s, token), &members, &clients, &saving)?;
        let fenced = installation.fenced(state);
        Ok(Self { address, tokens, details, k3s, clients, members, installation, fenced })
    }

    const fn members(&self) -> Members<'_> { self.installation.members(&self.fenced) }

    pub(crate) async fn observe(&self) -> Result<BTreeMap<Id<{ Kind::Machine }>, (Option<String>, bool)>, DeploymentError> {
        let observation = self.members().observe().await?;
        let votes = |node: &NodeName| observation.control_plane.as_ref().is_ok_and(|control_plane| control_plane.voters.get(node).is_some_and(|voter| voter.is_ready));
        let release = |node: &NodeName| match &observation.hosts.get(node)?.host()?.started.as_ref()?.release {
            Ok(version) => Some(version.to_string()),
            Err(zirbana_k3s::release::InvalidVersion(version)) => Some(version.clone()),
        };
        Ok(self.installation.names.iter().map(|(node, machine)| (machine.clone(), (release(node), votes(node)))).collect())
    }

    pub(crate) async fn snapshots(&self) -> Result<Vec<snapshots::Snapshot>, DeploymentError> {
        match self.members().snapshots().await {
            Ok(snapshots) => Ok(snapshots),
            Err(_) => {
                let on_disk = self.members().snapshots_on_disk().await?;
                let recorded = self.details.snapshots.iter().filter(|recorded| !on_disk.iter().any(|found| found.name == recorded.name));
                Ok(recorded.chain(&on_disk).cloned().collect())
            }
        }
    }

    pub(crate) async fn take_snapshot(&self, claim: &Claim, name: &str) -> Result<snapshots::Snapshot, DeploymentError> {
        let taken = self.members().take_snapshot(name).await?;
        self.record_snapshots(claim).await?;
        Ok(taken)
    }

    async fn end_rotation(&self, claim: &Claim) -> Result<(), DeploymentError> {
        let needed = self.members().snapshots().await?.into_iter().filter_map(|snapshot| snapshot.token).collect::<BTreeSet<_>>();
        let ClusterTokens { current, known, .. } = self.tokens.clone();
        let known = known.into_iter().filter(|(token, _)| Some(token) == current.as_ref() || needed.contains(token)).collect();
        keep(claim, &self.address, ClusterTokens { current, former: None, known }).await
    }

    async fn record_snapshots(&self, claim: &Claim) -> Result<(), DeploymentError> {
        let snapshots = self.members().snapshots().await?;
        self.record(claim, |details| details.snapshots = snapshots).await
    }

    async fn record(&self, claim: &Claim, change: impl FnOnce(&mut ClusterDetails)) -> Result<(), DeploymentError> {
        let recording = claim.record(&self.address, |record| {
            if let Some(Outputs::Cluster(details)) = record.outputs_mut().map(|outputs| &mut outputs.values) {
                change(details);
            }
        });
        Ok(recording.await?)
    }

    pub(crate) async fn stage(&self, name: &str) -> Result<recovery::Stage, DeploymentError> {
        if let Some(stage) = &self.details.recovery {
            return Ok(stage.clone());
        }
        let snapshots = self.snapshots().await?;
        let snapshot = snapshots.iter().find(|snapshot| snapshot.name == name);
        let known = || snapshots.iter().map(|snapshot| format!("`{}`", snapshot.name)).join(", ");
        Ok(snapshot.cloned().ok_or_else(|| refused(&self.address, format!("has no snapshot `{name}` on a server that answers. There are: {}", known())))?.into())
    }

    pub(crate) async fn recover(mut self, operator: &Operator<'_>, claim: &Claim, stage: recovery::Stage, former: Option<&str>) -> Result<Vec<String>, DeploymentError> {
        const WITHIN: Duration = Duration::from_hours(1);
        let hash = match &stage {
            recovery::Stage::Checking { snapshot } | recovery::Stage::Stopping { snapshot, .. } | recovery::Stage::Restoring { snapshot, .. } => snapshot.token.as_ref(),
            recovery::Stage::Clearing { .. } | recovery::Stage::Starting | recovery::Stage::Rejoining | recovery::Stage::Resuming => None,
        };
        let known = hash.and_then(|hash| self.tokens.known.get(hash)).map(|token| token.expose_secret());
        let token = former.or(known).map_or_else(|| current(&self.address, self.tokens), |token| parsed(&self.address, token))?;
        self.installation.returning = self.installation.names.keys().cloned().collect();
        self.fenced = self.installation.fenced(&claim.state());
        if let Some(environment) = operator.environment {
            open_ports(claim, (&operator.project, environment), (&self.installation.topology.cluster, self.k3s, &self.members), &self.clients).await?;
        }
        let record = async |stage: Option<recovery::Stage>| self.record(claim, |details| details.recovery = stage).await;
        let outcome = self.members().recover(stage, &token, WITHIN, |stage| record(Some(stage))).await?;
        match outcome {
            recovery::Outcome::Recovered { volumes } => {
                let returned = |details: &mut ClusterDetails| (details.recovery, details.members) = (None, self.members.clone());
                self.record(claim, returned).await?;
                for node in self.installation.names.keys() {
                    self.installation.lift(claim, node).await?;
                }
                Ok(volumes.iter().map(ToString::to_string).collect())
            }
            undone @ recovery::Outcome::Undone => {
                record(None).await?;
                Err(refused(&self.address, undone.to_string()))
            }
            waiting @ recovery::Outcome::Waiting(_) => Err(refused(&self.address, format!("{waiting}. Run the command again afterwards"))),
        }
    }
}

pub(crate) async fn rotate(operator: &Operator<'_>, claim: &Claim, cluster: &Cluster) -> Result<(), DeploymentError> {
    let address = Address::from(&cluster.id);
    let tokens = claim.state().secrets::<clusters::Cluster>(&address).cloned().unwrap_or_default();
    current(&address, &tokens)?;
    if tokens.former.is_none() {
        keep(claim, &address, drawn(&address, tokens)?).await?;
    }
    let state = claim.state();
    let installed = Installed::open(operator, cluster, &state).await?;
    match installed.installation.proceed(claim, UNATTENDED).await? {
        Vacancy::Waiting { reason } => Err(refused(&address, format!("has not changed its token everywhere yet, as {reason}. Run the command again afterwards"))),
        Vacancy::Ready => installed.end_rotation(claim).await,
    }
}

async fn keep(claim: &Claim, address: &Address, tokens: ClusterTokens) -> Result<(), DeploymentError> {
    let recording = claim.record(address, |record| {
        if let Some(outputs) = record.outputs_mut() {
            outputs.secrets = Secrets::Cluster(tokens);
        }
    });
    Ok(recording.await?)
}

// --- [RECORD]

struct Recorded<'state> {
    k3s: &'state K3s,
    members: BTreeMap<Id<{ Kind::Machine }>, Member>,
    token: Token,
}

impl<'state> Recorded<'state> {
    fn read(state: &'state Snapshot, address: &Address) -> Result<Option<Self>, DeploymentError> {
        let work = state.work(address).and_then(clusters::Cluster::work);
        let k3s = work.and_then(|work| if let Distribution::K3s(k3s) = &work.distribution { Some(k3s) } else { None });
        let installed = k3s.zip(state.outputs::<clusters::Cluster>(address)).zip(state.secrets::<clusters::Cluster>(address));
        let read = |((k3s, details), tokens): ((_, &ClusterDetails), &ClusterTokens)| Ok(Self { k3s, members: details.members.clone(), token: current(address, tokens)? });
        installed.map(read).transpose()
    }
}

fn drawn(address: &Address, ClusterTokens { current, known, .. }: ClusterTokens) -> Result<ClusterTokens, DeploymentError> {
    let secret = Snapshot::fresh_key();
    let token = parsed(address, secret.expose_secret())?.hash();
    Ok(ClusterTokens { current: Some(token.clone()), former: current, known: known.into_iter().chain([(token, secret.into())]).collect() })
}

fn current(address: &Address, ClusterTokens { current, known, .. }: &ClusterTokens) -> Result<Token, DeploymentError> {
    let token = current.as_ref().and_then(|token| known.get(token)).ok_or_else(|| refused(address, "has no token in the state, so nobody can open it"))?;
    parsed(address, token.expose_secret())
}

fn parsed(address: &Address, token: &str) -> Result<Token, DeploymentError> { token.parse().map_err(|failure: configuration::InvalidToken| refused(address, failure.to_string())) }

// --- [DECLARATION]

#[derive(Default)]
struct Saving {
    storage: Option<configuration::ObjectStorage>,
    schedule: Option<BackupSchedule>,
}

impl Saving {
    async fn read(operator: &Operator<'_>, policy: Option<&Backups>, cluster: &Id<{ Kind::Cluster }>) -> Result<Self, DeploymentError> {
        let Some(Backups { store, schedule, .. }) = policy else { return Ok(Self::default()) };
        let storage = match operator.supplier_accounts().await?.access_key(store).await? {
            Some((endpoint, access_key, secret_key)) => {
                let address = endpoint.url.parse().map_err(|failure: http::uri::InvalidUri| refused(&cluster.into(), format!("cannot reach {store}: {failure}")))?;
                let folder = format!("{}/{}", operator.project.name, cluster.name());
                Some(configuration::ObjectStorage { endpoint: address, region: endpoint.region, bucket: store.name().to_owned(), folder, access_key, secret_key, .. })
            }
            None => {
                tracing::warn!(%cluster, %store, "K3s signs in to a bucket with an S3 access key alone, so its snapshots stay on the disks of its servers");
                None
            }
        };
        Ok(Self { storage, schedule: *schedule })
    }

    async fn applied(operator: &Operator<'_>, state: &Snapshot, cluster: &Id<{ Kind::Cluster }>) -> Result<Self, DeploymentError> {
        let policy = state.declared.as_deref().or(operator.environment).and_then(|environment| environment.backup.as_ref());
        Self::read(operator, policy, cluster).await
    }
}

pub(crate) fn node_name(machine: &Id<{ Kind::Machine }>) -> NodeName { NodeName::from(machine.name().to_string().as_str()) }

fn declared(k3s: &K3s, token: Token, Saving { storage, schedule }: &Saving) -> Result<configuration::Cluster, serde_json::Error> {
    const INTERVAL: &str = "etcd-snapshot-schedule-cron";
    const KEPT: [&str; 2] = ["etcd-snapshot-retention", "etcd-s3-retention"];
    let seconds = |time: quantities::Duration| Duration::from(time).as_secs().max(1);
    let times = schedule.iter().flat_map(|schedule| {
        let (every, keep) = (seconds(schedule.every.into()), seconds(schedule.keep));
        KEPT.map(|option| (option.to_owned(), json!(keep.div_ceil(every)))).into_iter().chain([(INTERVAL.to_owned(), json!(format!("@every {every}s")))])
    });
    let settings = k3s.settings.iter().map(|(option, value)| Ok((option.clone(), serde_json::to_value(value)?))).collect::<Result<Vec<_>, serde_json::Error>>()?;
    let settings = times.chain(settings).collect();
    Ok(configuration::Cluster { token, snapshots: storage.clone(), pods: nev![IpNet::from(k3s.pods)], services: nev![IpNet::from(k3s.services)], settings, .. })
}

fn node(machine: &Id<{ Kind::Machine }>, Member { address, reserved, .. }: &Member) -> Node {
    let settings = (!reserved.is_empty()).then(|| ("kubelet-arg+".to_owned(), json!([format!("system-reserved={reserved}")])));
    Node { name: node_name(machine), addresses: nev![*address], settings: settings.into_iter().collect::<BTreeMap<String, Value>>(), .. }
}

fn installation(
    (address, k3s, token): (&Address, &K3s, Token),
    members: &BTreeMap<Id<{ Kind::Machine }>, Member>,
    clients: &BTreeMap<Id<{ Kind::Machine }>, Client>,
    saving: &Saving,
) -> Result<Installation, DeploymentError> {
    let of_kubelet = k3s.settings.iter().filter(|(option, _)| option.trim_end_matches('+') == "kubelet-arg");
    let is_reserving = of_kubelet.filter_map(|(_, value)| serde_json::to_string(value).ok()).any(|value| value.contains("system-reserved"));
    (!is_reserving).ok_or_else(|| refused(address, "cannot state `system-reserved`, as it follows from what else is placed on its machines"))?;
    let member = |member: &Id<{ Kind::Machine }>| members.get(member).map(|known| node(member, known)).ok_or_else(|| refused(address, format!("has no address of {member}")));
    let servers = k3s.servers.iter().map(member).collect::<Result<Vec<_>, _>>()?;
    let agents = k3s.agents.iter().map(member).collect::<Result<Vec<_>, _>>()?;
    let servers = NEVec::try_from_vec(servers).ok_or_else(|| refused(address, "has no server"))?;
    let version = k3s.version.to_string().parse().map_err(|failure: zirbana_k3s::release::InvalidVersion| refused(address, failure.to_string()))?;
    let topology = Topology::new(declared(k3s, token, saving)?, Release { version, .. }, servers, agents).map_err(|failure| refused(address, failure.to_string()))?;
    let names = members.keys().chain(clients.keys()).map(|machine| (node_name(machine), machine.clone())).collect();
    let machines = clients.iter().map(|(machine, client)| (node_name(machine), client.clone().into())).collect();
    let policy = Policy { drain: Drain { accepts: [Loss::LocalData].into(), .. }, .. };
    Ok(Installation { address: address.clone(), topology, names, returning: BTreeSet::new(), machines, policy })
}

// --- [ADDRESSES]

fn located(connectivity: &Connectivity<'_>, k3s: &K3s, recorded: Option<&BTreeMap<Id<{ Kind::Machine }>, Member>>) -> Result<BTreeMap<Id<{ Kind::Machine }>, Member>, DeploymentError> {
    let members = k3s.members().collect::<Vec<_>>();
    let located = members.iter().map(|&member| {
        let own = connectivity.hosts.host(&member.into()).map_or_default(|host| host.addresses.iter().copied().filter(IpAddr::is_ipv4).collect::<Vec<_>>());
        let known = recorded.and_then(|recorded| recorded.get(member)).map(|member| member.address);
        let is_reached = |address: &IpAddr| {
            let mut others = members.iter().filter(|other| **other != member);
            others.all(|&other| connectivity.hosts.between(&other.into(), &member.into()).any(|link| link.to.address == Some(*address)))
        };
        let machine = connectivity.environment.machines.iter().find(|machine| machine.id == *member);
        let dialed = machine.and_then(|machine| if let Reach::Direct(host, _) = machine.reach() { host.to_string().parse::<IpAddr>().ok() } else { None });
        let chosen = known.filter(|known| own.is_empty() || own.contains(known)).or_else(|| own.iter().copied().find(is_reached));
        let chosen = chosen.or_else(|| own.iter().copied().find(IpAddr::is_global)).or(dialed.filter(|dialed| own.contains(dialed)));
        let unlocated = || refused(&member.into(), "has no address at which the other members of its cluster reach it. Give them a network or a mesh in common");
        chosen.map(|address| (member.clone(), Member { address, reserved: connectivity.placement.reserved.get(member).map_or_default(clusters::amounts), pods: Vec::new() })).ok_or_else(unlocated)
    });
    located.collect()
}

async fn moved(machine: &zirbana_machine::Machine, former: IpAddr, meshed: Option<IpAddr>) -> Result<Option<IpAddr>, DeploymentError> {
    let interfaces = Interface::observe(machine).await?;
    let assigned = || interfaces.iter().flat_map(|interface| &interface.addresses).map(|assigned| assigned.network);
    let own = |address: IpAddr| assigned().any(|network| network.addr() == address);
    let beside = assigned().find(|network| network.contains(&former)).map(|network| network.addr());
    let global = assigned().map(|network| network.addr()).find(|address| address.is_ipv4() && former.is_global() && address.is_global());
    Ok(Some(former).filter(|former| own(*former)).or(beside).or(meshed.filter(|address| own(*address))).or(global))
}

// --- [HOSTS]

async fn opened(connections: &Connections<'_>, members: impl IntoIterator<Item = &Id<{ Kind::Machine }>>, state: &Snapshot) -> BTreeMap<Id<{ Kind::Machine }>, Client> {
    let machines = members.into_iter().filter(|member| !state.is_down(member.name())).filter_map(|member| connections.declared(member, state));
    let opening = machines.map(async |machine| match connections.open(machine, state.into()).await {
        Ok(client) => Some((machine.id.clone(), client)),
        Err(error) => {
            tracing::warn!(machine = %machine.id, %error, "does not answer, so its cluster goes on without it");
            None
        }
    });
    join_all(opening).await.into_iter().flatten().collect()
}

// --- [DATABASES]

fn unadmitted(state: &Snapshot, environment: &Environment, cluster: &Id<{ Kind::Cluster }>, member: &Id<{ Kind::Machine }>) -> Option<Address> {
    let servers = state.records.keys().filter_map(|address| state.hosted_server(address));
    let mut serving = servers.filter(|server| server.consumers.contains(&ComputeTarget::from(cluster.clone()))).map(HostedServer::address);
    serving.find(|server| !state.admits(environment, server, &member.into()))
}

// --- [FIREWALL]

pub(crate) fn admitted(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> (BTreeSet<Admission>, BTreeSet<Forwarding>) {
    let clusters = state.records.keys().filter(|address| matches!(address.segments(), [Segment::Cluster(_)]));
    let recorded = clusters.filter_map(|address| Recorded::read(state, address).ok().flatten()).filter(|recorded| recorded.members.contains_key(machine));
    let rules = recorded.filter_map(|Recorded { k3s, members, token }| Some(rules(&declared(k3s, token, &Saving::default()).ok()?, k3s, &members, machine)));
    rules.reduce(|(admissions, forwarded), (others, forwardings)| (&admissions | &others, &forwarded | &forwardings)).unwrap_or_default()
}

fn rules(cluster: &configuration::Cluster, k3s: &K3s, members: &BTreeMap<Id<{ Kind::Machine }>, Member>, machine: &Id<{ Kind::Machine }>) -> (BTreeSet<Admission>, BTreeSet<Forwarding>) {
    let role = |member: &Id<{ Kind::Machine }>| if k3s.servers.iter().any(|server| server == member) { Role::Server } else { Role::Agent };
    let nodes = members.iter().filter(|(member, _)| *member != machine).map(|(member, known)| (role(member), node(member, known))).collect::<Vec<_>>();
    (cluster.admissions(role(machine), nodes.iter().map(|(role, node)| (*role, node))), cluster.forwarded())
}

async fn open_ports(
    claim: &Claim,
    (project, environment): (&Project, &Environment),
    (cluster, k3s, members): (&configuration::Cluster, &K3s, &BTreeMap<Id<{ Kind::Machine }>, Member>),
    clients: &BTreeMap<Id<{ Kind::Machine }>, Client>,
) -> Result<(), DeploymentError> {
    let claimed = clients.iter().filter(|(machine, _)| members.contains_key(*machine) && claim.writes(&machine_address(machine.name(), Some(Segment::Runtime))));
    let claimed = claimed.filter_map(|(id, client)| Some((environment.machines.iter().find(|machine| machine.id == *id)?, client)));
    let opening = claimed.map(async |(machine, client)| {
        let rules = rules(cluster, k3s, members, &machine.id);
        machines::configuration::admit(claim, project, &rules, (machine, client)).await.map_err(|error| error.at(&machine.id))
    });
    DeploymentError::all(join_all(opening).await.into_iter().filter_map(Result::err))
}

// --- [FAILURES]

impl From<K3sError> for DeploymentError {
    fn from(error: K3sError) -> Self { Self::foreign(error.kind().into(), error) }
}
