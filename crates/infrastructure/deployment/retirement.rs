use core::error::Error;
use core::fmt;
use core::future::pending;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::Path;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Segment};
use zirbana_docker::DockerError;
use zirbana_docker::containers::{is_running, labels};
use zirbana_machine::Machine;
use zirbana_provisioning::execution::{Execution, Outputs, Step};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Scope, StateFailure};

use self::data::Cleared;
use self::discovery::{Discovery, Inputs};
use self::observation::Runtime;
use self::report::{Effect, Outcome, Reason, Settlement, Stage, Target};
use crate::DeploymentError;
use crate::accounts::AccountError;
use crate::apply::execute;
use crate::changes::{self, change};
use crate::host::{Host, Run, processors};
use crate::machines::connections::Connections;
use crate::machines::daemons::{manager, supervise};
use crate::ownership::{WorkloadLabel, labelled};
use crate::state::{Claim, Snapshot, claimed, environment, is_released};
use crate::suppliers::Suppliers;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod data;
mod discovery;
mod observation;
pub mod report;
pub(crate) mod resources;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Selection {
    Obsolete { data: BTreeSet<String> },
    Workloads,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Retirement {
    backend: Name,
    pub(crate) environment: Name,
    selection: Selection,
    basis: BTreeMap<Address, Fingerprint>,
    engines: BTreeMap<Name, String>,
    pub actions: Vec<(Target, Effect)>,
    pub outcomes: Vec<Outcome>,
}

#[derive(Debug, Serialize)]
pub struct Applied {
    pub outcomes: Vec<Outcome>,
}

#[derive(Debug, thiserror::Error)]
pub enum RemovalError {
    #[error("the environment has unfinished deployment {0}")]
    Deploying(Revision),
    #[error("Docker engine changed from {expected} to {actual}")]
    DifferentEngine { expected: String, actual: String },
    #[error("the observed dependencies or ownership changed")]
    Drift,
    #[error("the provider has yet to establish that the machine is retired")]
    ProviderPending,
    #[error("{0}")]
    Refused(Cow<'static, str>),
    #[error(transparent)]
    Account(#[from] AccountError),
    #[error(transparent)]
    Docker(#[from] DockerError),
}

impl RemovalError {
    pub(crate) fn refused(reason: impl Into<Cow<'static, str>>) -> Self { Self::Refused(reason.into()) }
}

impl From<RemovalError> for DeploymentError {
    fn from(error: RemovalError) -> Self { Self::Retirement(Box::new(error)) }
}

struct Removing<'run> {
    plan: &'run Retirement,
    inputs: &'run Inputs<'run>,
    suppliers: Suppliers<'run>,
    machines: &'run BTreeMap<Name, Runtime>,
    found: BTreeMap<&'run Target, &'run Effect>,
    is_blocked: bool,
    settled: Mutex<Vec<Outcome>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn plan(run: &Run, document: &Document, environment: &Name, host: &Host, selection: Selection) -> Result<Retirement, DeploymentError> {
    let inputs = Inputs::read(run, document, environment, host, &selection).await?;
    let Discovery { machines, actions, outcomes } = run.bounded(async || inputs.discover(&inputs.state, &selection, run.parallel).await).await?;
    let engines = machines.into_iter().map(|(machine, runtime)| (machine, runtime.engine)).collect();
    let planned = Retirement { backend: document.backend.clone(), environment: environment.clone(), selection, basis: BTreeMap::new(), engines, actions, outcomes };
    let scope = planned.scope(&inputs.state);
    planned.require_settled(&inputs.state, &scope)?;
    Ok(Retirement { basis: inputs.state.parts(&scope)?, ..planned })
}

impl Retirement {
    #[must_use]
    pub fn partial(&self) -> bool { self.outcomes.iter().any(Outcome::is_unresolved) }

    const fn is_whole(&self) -> bool { matches!(self.selection, Selection::Workloads) }

    fn require_settled(&self, state: &Snapshot, scope: &Scope) -> Result<(), RemovalError> {
        state.unsettled(scope).filter(|_| !self.is_whole()).map_or(Ok(()), |pending| Err(RemovalError::Deploying(pending.revision)))
    }

    fn scope(&self, state: &Snapshot) -> Scope {
        let touched = self.actions.iter().flat_map(|(target, effect)| match (target, effect) {
            (_, Effect::Container { owner: Some(owner), .. }) => vec![claimed(owner)],
            (Target::Resource(address), _) => state.services.home(address).map(|(instance, _)| state.services.address(instance)).into_iter().chain([claimed(address)]).collect(),
            _ => vec![changed(target, effect)],
        });
        let released = state.records.keys().filter(|address| is_released(address)).map(claimed).chain(state.holders().cloned()).chain([environment()]);
        Scope::write(touched.chain(released.filter(|_| self.is_whole()))).reading([environment()])
    }

    pub async fn apply(&self, run: &Run, document: &Document, host: &Host) -> Result<Applied, DeploymentError> {
        (document.backend == self.backend).ok_or_else(|| RemovalError::refused(format!("this retirement plan belongs to backend {}, current backend is {}", self.backend, document.backend)))?;
        let inputs = Inputs::read(run, document, &self.environment, host, &self.selection).await?;
        let scope = self.scope(&inputs.state);
        let removing = inputs.operator.claimed(run, scope.clone(), format!("destroy {}", self.environment), async |claim| {
            let live = run.bounded(async || {
                claim.require_parts(&self.basis).await?;
                self.require_settled(&claim.state(), &scope)?;
                inputs.discover(&claim.state(), &self.selection, run.parallel).await
            });
            Box::pin(self.execute(run, &inputs, live.await?, claim)).await
        });
        removing.await
    }

    async fn execute(&self, run: &Run, inputs: &Inputs<'_>, Discovery { machines, actions, mut outcomes }: Discovery, claim: &Claim) -> Result<Applied, DeploymentError> {
        let (state, project) = (claim.state(), &inputs.operator.project);
        let connections = Connections::new(&inputs.operator.host.home, project, &inputs.recorded, &inputs.accounts, &inputs.operator.held.names);
        let ids = inputs.named.machines.iter().filter_map(|machine| Some((machine.id.clone(), machines.get(machine.id.name())?.docker.clone()))).collect();
        let found = actions.iter().map(|(target, effect)| (target, effect)).collect::<BTreeMap<_, _>>();
        let added = found.keys().filter(|target| self.actions.iter().all(|(approved, _)| approved != **target));
        outcomes.extend(added.map(|target| unavailable((*target).clone(), RemovalError::Drift)));
        let removing = Removing {
            plan: self,
            inputs,
            suppliers: Suppliers { backend: &self.backend, connections: &connections, claim, dockers: &ids, .. },
            machines: &machines,
            found,
            is_blocked: outcomes.iter().any(|outcome| outcome.blocks_provider(&inputs.retiring())),
            settled: Mutex::default(),
        };
        let graph = self.graph(inputs, &state, &machines)?;
        let (Execution { failed, withheld, .. }, ended) = execute(run, graph, BTreeMap::new(), claim, false, pending(), async |step| removing.perform(step).await).await;
        claim.require_current().await?;
        outcomes.extend(removing.settled.into_inner());
        outcomes.extend(self.actions.iter().filter(|(target, _)| matches!(target, Target::Resource(_))).map(|(target, effect)| {
            let address = changed(target, effect);
            let needs = withheld.get(&address);
            match (failed.get(&address).or_else(|| needs?.iter().find_map(|needed| failed.get(needed))), needs) {
                (Some(failure), _) => unavailable(target.clone(), failure),
                (None, Some(needs)) => unavailable(target.clone(), RemovalError::refused(format!("waits for {}", needs.iter().format(", ")))),
                (None, None) if matches!(removing.found.get(target), Some(Effect::Object(None))) => Outcome { target: target.clone(), settlement: Settlement::Absent },
                (None, None) => Outcome { target: target.clone(), settlement: Settlement::Removed },
            }
        }));
        ended.map_or(Ok(()), Err)?;
        let applied = Applied { outcomes };
        if self.is_whole() && !applied.partial() {
            let ending = claim.update(|draft| {
                draft.abandon_release();
                draft.records.retain(|address, record| !is_released(address) || record.standing.as_ref().is_some_and(|request| request.protected));
                Ok::<_, StateFailure>(())
            });
            ending.await?;
        }
        Ok(applied)
    }

    fn graph(&self, inputs: &Inputs<'_>, state: &Snapshot, machines: &BTreeMap<Name, Runtime>) -> Result<Graph<Address, Value>, DeploymentError> {
        let is_serving = |runtime: &Runtime| runtime.view.containers.iter().any(|held| labelled(labels(held), WorkloadLabel::Ingress).is_some() && is_running(held));
        let served = machines.iter().filter(|(_, runtime)| self.is_whole() && is_serving(runtime)).map(|(machine, _)| changes::machine(machine, Some(Segment::Ingress)));
        let selected = self.actions.iter().map(|(target, effect)| changed(target, effect));
        let addresses = served.chain(selected).collect::<BTreeSet<_>>();
        let all = |is_chosen: fn(&[Segment]) -> bool| addresses.iter().filter(|address| is_chosen(address.segments())).cloned().collect::<BTreeSet<_>>();
        let entrances = all(|segments| matches!(segments, [Segment::Machine(_), Segment::Ingress]));
        let clients = all(|segments| matches!(segments, [Segment::Machine(_), Segment::Release | Segment::Daemons]));
        let users = &clients | &all(|segments| matches!(segments, [Segment::Machine(_), Segment::Services]));
        let retiring = all(|segments| matches!(segments, [Segment::Machine(_)]));
        let hosts = all(|segments| matches!(segments, [Segment::Route(_)]));
        let homes = addresses.iter().filter_map(|address| Some((address, inputs.server(state, address)?.address))).collect::<BTreeMap<_, _>>();
        let servers = homes.values().cloned().collect::<BTreeSet<_>>();
        let changes = addresses.iter().map(|address| {
            let (dependencies, after) = match address.segments() {
                [Segment::Machine(_), Segment::Release] | [Segment::Route(_)] => (entrances.clone(), BTreeSet::new()),
                _ if homes.contains_key(address) => Default::default(),
                [Segment::Machine(_), Segment::Services] => (clients.clone(), servers.clone()),
                [Segment::Machine(_), Segment::Runtime] => (BTreeSet::new(), users.clone()),
                [Segment::Instance(_), ..] | [Segment::Machine(_)] => (&users | &servers, BTreeSet::new()),
                [Segment::Machine(_), Segment::Daemon(_)] => (users.clone(), BTreeSet::new()),
                [Segment::Machine(_), ..] => Default::default(),
                [Segment::Zone(_), ..] => (hosts.clone(), BTreeSet::new()),
                _ => (retiring.clone(), BTreeSet::new()),
            };
            let request = inputs.named.retire_machines.iter().find(|request| Address::from(&request.machine) == *address);
            let removal = change(state, address.clone(), Action::Remove, serde_json::to_value(request)?);
            let is_part = matches!(address.segments(), [Segment::Machine(_), _]);
            let (basis, within) = if is_part { (None, None) } else { (removal.basis, removal.within) };
            Ok(Change { dependencies, after, part_of: homes.get(address).cloned(), recorded: !is_part, basis, within, ..removal })
        });
        let clearing = servers.iter().map(|server| Ok(Change { dependencies: clients.clone(), recorded: false, basis: None, ..change(state, server.clone(), Action::Run, Value::Null) }));
        let changes = changes.chain(clearing).collect::<Result<Vec<_>, DeploymentError>>()?;
        let records = state.records.iter().filter(|(address, _)| addresses.contains(address)).collect::<Vec<_>>();
        Graph::new(changes, records).map_err(|invalid| RemovalError::refused(invalid.to_string()).into())
    }
}

// --- [REMOVALS]

impl Removing<'_> {
    async fn perform(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let (address, state) = (&step.change.address.clone(), self.suppliers.claim.state());
        if let [Segment::Machine(name), Segment::Release | Segment::Services | Segment::Runtime] = address.segments() {
            return Box::pin(self.discard(name, address)).await.map(|()| Outputs::default());
        }
        if step.change.action == Action::Run {
            return Box::pin(self.clear(step)).await.map(|()| Outputs::default());
        }
        if let [Segment::Machine(name), Segment::Ingress] = address.segments() {
            let machine = self.inputs.named.machines.iter().find(|machine| machine.id.name() == name).ok_or(RemovalError::Drift)?;
            return crate::ingress::detach(self.suppliers.connections.project, &self.runtime(name)?.docker, &machine.id, &state).await.map(|()| Outputs::default());
        }
        let (target, effect) = self.plan.actions.iter().find(|(target, _)| *target == Target::Resource(address.clone())).ok_or(RemovalError::Drift)?;
        self.require(target, effect)?;
        if let Selection::Obsolete { data } = &self.plan.selection {
            let reason = self.inputs.unnamed(&state, address, data, processors()).await?;
            reason.map_or(Ok(()), |reason| Err(RemovalError::refused(reason)))?;
        }
        match (address.segments(), effect) {
            ([Segment::Machine(name), part], _) => {
                let zirbana_docker::Host::Ssh(connection) = self.runtime(name)?.docker.host() else {
                    return Err(RemovalError::refused(format!("the supervisor on {name} has no SSH connection")).into());
                };
                let (machine, project) = (Machine::from(connection.clone()), self.suppliers.connections.project);
                let home = machine.home().await?;
                let is_included = |daemon: &_| state.protection(&Address::from(daemon)).is_none();
                match part {
                    Segment::Daemons => supervise(&manager(machine, &home), Path::new("/"), project, None, &[], &is_included, processors()).await?,
                    _ => crate::continuity::schedule::unschedule(&machine, &home, project).await?,
                }
                Ok(Outputs::default())
            }
            (_, Effect::Machine(_)) if self.is_blocked && !matches!(self.found.get(target), Some(Effect::Machine(found)) if found.power.is_none()) => Err(in_use().into()),
            _ => Box::pin(self.suppliers.perform(step, None)).await,
        }
    }

    async fn clear(&self, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let (state, address) = (self.suppliers.claim.state(), &step.change.address);
        let named = self.plan.actions.iter().filter_map(|(target, effect)| if let Target::Resource(owner) = target { Some((owner, target, effect)) } else { None });
        let held = named.filter_map(|(owner, target, effect)| Some((self.inputs.server(&state, owner).filter(|server| server.address == *address)?, owner, target, effect))).collect::<Vec<_>>();
        held.iter().try_for_each(|(_, _, target, effect)| self.require(target, effect))?;
        let Some((server, ..)) = held.first() else { return Ok(()) };
        let owners = held.iter().map(|(_, owner, ..)| *owner).collect();
        let Cleared { settled, unnamed } =
            server.clear(&owners, &state, (self.suppliers.connections.project, &self.inputs.accounts), self.machines, (self.is_blocked, processors())).await?;
        settled.into_iter().for_each(|(owner, result)| step.settle_part(&owner, result));
        if !unnamed.is_empty() {
            let whole = server.whole();
            let reason = Reason::Stated(format!("it holds {}, which nobody named. Name `{whole}` to delete its volume with everything on it", unnamed.iter().format(", ")));
            self.settled.lock().await.push(Outcome { target: Target::Resource(whole), settlement: Settlement::Kept(reason) });
        }
        Ok(())
    }

    fn runtime(&self, name: &Name) -> Result<&Runtime, RemovalError> {
        let (runtime, reviewed) = self.machines.get(name).zip(self.plan.engines.get(name)).ok_or(RemovalError::Drift)?;
        (runtime.engine == *reviewed).then_some(runtime).ok_or_else(|| RemovalError::DifferentEngine { expected: reviewed.clone(), actual: runtime.engine.clone() })
    }

    fn require(&self, target: &Target, reviewed: &Effect) -> Result<(), RemovalError> { self.found.get(target).is_some_and(|found| reviewed.is_confirmed(found)).ok_or(RemovalError::Drift) }

    async fn discard(&self, name: &Name, part: &Address) -> Result<(), DeploymentError> {
        let runtime = self.runtime(name)?;
        let mut failed = BTreeSet::new();
        for (target, effect) in self.plan.actions.iter().filter(|(target, effect)| changed(target, effect) == *part) {
            let (Target::Container { id, .. } | Target::Network { id, .. }, Effect::Container { before, .. } | Effect::Network { before }) = (target, effect) else { continue };
            let removed = async {
                if !self.found.contains_key(target) && !runtime.holds(id) {
                    return Ok(Settlement::Absent);
                }
                self.require(target, effect)?;
                before.is_disjoint(&failed).ok_or_else(|| RemovalError::refused("a container that uses it could not be removed"))?;
                let is_service = matches!(effect, Effect::Container { stage: Stage::Service | Stage::ServiceFrontend, .. });
                (!(self.is_blocked && is_service)).ok_or_else(in_use)?;
                self.suppliers.claim.require_current().await?;
                let removing = match target {
                    Target::Network { .. } => runtime.docker.remove_owned_network(self.suppliers.connections.project, id).await,
                    _ => runtime.docker.remove_owned(self.suppliers.connections.project, id).await,
                };
                removing.map_err(RemovalError::from)?;
                Ok::<_, DeploymentError>(Settlement::Removed)
            };
            let settlement = DeploymentError::contained(removed.await)?.unwrap_or_else(|error| {
                failed.insert(id.clone());
                Settlement::Unavailable(Report::new(error).to_string())
            });
            self.settled.lock().await.push(Outcome { target: target.clone(), settlement });
        }
        failed.is_empty().ok_or(DeploymentError::Unresolved("removals"))
    }
}

// --- [REPORTS]

impl Applied {
    #[must_use]
    pub fn partial(&self) -> bool { self.outcomes.iter().any(Outcome::is_unresolved) }
}

impl fmt::Display for Retirement {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Retirement plan for {}.{}", self.backend, self.environment)?;
        self.actions.iter().try_for_each(|(target, effect)| writeln!(out, "  {target}: {effect}"))?;
        self.outcomes.iter().try_for_each(|item| writeln!(out, "  {item}"))?;
        writeln!(out, "Removing a Docker container preserves its mounts. The disks of a retired machine follow their declared disposition. State history stays in place.")
    }
}

impl fmt::Display for Applied {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.outcomes.iter().try_for_each(|item| writeln!(out, "  {item}")) }
}

fn changed(target: &Target, effect: &Effect) -> Address {
    match (target, effect) {
        (Target::Resource(address), _) => address.clone(),
        (Target::Container { machine, .. }, Effect::Container { stage: Stage::ServiceFrontend | Stage::Service, .. }) => changes::machine(machine.name(), Some(Segment::Services)),
        (Target::Container { machine, .. } | Target::Volume { machine, .. }, _) => changes::machine(machine.name(), Some(Segment::Release)),
        (Target::Network { machine, .. }, _) => changes::machine(machine.name(), Some(Segment::Runtime)),
    }
}

fn in_use() -> RemovalError { RemovalError::refused("cannot retire a service while another workload could still be using it") }

pub(crate) fn protected(held: &Address) -> String { format!("{held} is protected. Declare it with `protect` set to `false` and apply that before it can go") }

fn unavailable(target: Target, error: impl Error) -> Outcome { Outcome { target, settlement: Settlement::Unavailable(Report::new(error).to_string()) } }
