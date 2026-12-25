use core::error::Error;
use core::fmt;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::{Mutex, PoisonError};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::DockerError;
use zirbana_docker::containers::{is_running, labels};
use zirbana_provisioning::execution::{Execution, Failure, Outputs, Run as Execute, Step};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Scope, StateFailure};

use self::data::Stored;
use self::discovery::{Discovery, Inputs, Runtime};
use self::observation::present;
use self::report::{Effect, Location, Outcome, ProviderImpact, Removal, Stage, Target};
use self::resources::Resources;
use crate::DeploymentError;
use crate::accounts::AccountError;
use crate::changes::change;
use crate::host::{Host, Run};
use crate::machines::connections::Connections;
use crate::ownership::{WorkloadLabel, labelled};
use crate::state::{Claim, Snapshot, claimed, environment};
use crate::suppliers::Suppliers;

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
    engines: BTreeMap<Id<{ Kind::Machine }>, String>,
    actions: Vec<(Target, Effect)>,
    outcomes: Vec<Outcome>,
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

impl From<zirbana_accounts::ProviderError> for RemovalError {
    fn from(error: zirbana_accounts::ProviderError) -> Self { Self::Account(error.into()) }
}

impl From<RemovalError> for DeploymentError {
    fn from(error: RemovalError) -> Self { Self::Retirement(Box::new(error)) }
}

impl Selection {
    fn require_settled(&self, state: &Snapshot, scope: &Scope) -> Result<(), RemovalError> {
        let pending = state.unsettled(scope).filter(|_| matches!(self, Self::Obsolete { .. }));
        pending.map_or(Ok(()), |pending| Err(RemovalError::Deploying(pending.revision)))
    }
}

impl Retirement {
    pub fn actions(&self) -> impl Iterator<Item = (&Target, &Effect)> { self.actions.iter().map(|(target, effect)| (target, effect)) }

    #[must_use]
    pub fn outcomes(&self) -> &[Outcome] { &self.outcomes }

    pub fn partial(&self) -> bool { self.outcomes.iter().any(Outcome::blocks_retirement) }

    fn scope(selection: &Selection, actions: &[(Target, Effect)], state: &Snapshot) -> Scope {
        let record = &state.contents.record;
        let touched = actions.iter().flat_map(|(target, effect)| match (target, effect) {
            (_, Effect::Docker(Removal { owner: Some(owner), .. })) => vec![owner.clone()],
            (Target::Resource(address), _) => record.home(address).map(|(instance, _)| record.address(instance)).into_iter().chain([claimed(address)]).collect(),
            _ => vec![claimed(&part_of(target, effect))],
        });
        if matches!(selection, Selection::Workloads) { Scope::everything() } else { Scope::write(touched).reading([environment()]) }
    }

    pub async fn apply(&self, run: &Run, document: &Document, host: &Host) -> Result<Applied, DeploymentError> {
        (document.backend == self.backend)
            .then_some(())
            .ok_or_else(|| RemovalError::refused(format!("this retirement plan belongs to backend {}, current backend is {}", self.backend, document.backend)))?;
        let inputs = Inputs::read(run, document, &self.environment, host, &self.selection).await?;
        let scope = Self::scope(&self.selection, &self.actions, &inputs.operator.state().await?);
        inputs
            .operator
            .claimed(run, (scope.clone(), format_args!("destroy {}", self.environment)), async |claim| {
                claim.require_parts(&scope, &self.basis).await?;
                self.selection.require_settled(&claim.state(), &scope)?;
                let recorded = recorded(&claim.state(), inputs.named);
                let accounts = resources::accounts(document, inputs.named, &recorded, &claim.state(), host).await?;
                let removal = Resources { project: &inputs.operator.project, backend: &self.backend, named: inputs.named, recorded: &recorded, accounts: &accounts };
                let live = inputs.discover(&removal, &claim.state(), &self.selection, run.parallel).await?;
                self.execute(run, &inputs, &removal, live, claim).await
            })
            .await
    }

    async fn execute(&self, run: &Run, inputs: &Inputs<'_>, removal: &Resources<'_>, Discovery { machines, actions, mut outcomes }: Discovery, claim: &Claim) -> Result<Applied, DeploymentError> {
        let Resources { project, accounts, recorded, .. } = *removal;
        let (state, found) = (claim.state(), actions.iter().map(|(target, effect)| (target, effect)).collect::<BTreeMap<_, _>>());
        let excluded = inputs.named.retire_machines.iter().map(|request| request.machine.name()).collect::<BTreeSet<_>>();
        outcomes.extend(found.keys().filter(|target| self.actions().all(|(approved, _)| approved != **target)).map(|target| unavailable(Location::Native((*target).clone()), RemovalError::Drift)));
        let connections = Connections::new(&inputs.operator.host.home, project, recorded, accounts, &inputs.operator.held.names);
        let dockers = machines.iter().map(|(machine, runtime)| (machine.clone(), runtime.docker.clone())).collect();
        let suppliers = Suppliers { topology: removal.topology(), connections: &connections, project, ingress: None, claim, dockers: &dockers };
        let is_blocked = outcomes.iter().any(|outcome| outcome.blocks_provider(&excluded));
        let removing = Removing { plan: self, inputs, suppliers, machines: &machines, found: &found, is_blocked, bound: run.parallel, settled: Mutex::default() };
        let executing = Execute { limit: run.parallel, stop: CancellationToken::new(), records: claim.into(), events: Some(&|address, event| crate::apply::reported(address, &event)), .. };
        let Execution { completed, mut failed, withheld } = Box::pin(self.graph(inputs, &state, &machines)?.execute(&executing, async |step, _| Box::pin(removing.perform(step)).await)).await;
        claim.require_current().await?;
        for address in completed.keys().filter(|address| self.actions().any(|(target, _)| *target == Target::Resource((*address).clone()))) {
            suppliers.forget(address).await?;
            if let Some(stored) = self.stored(&state, address, inputs) {
                let forgetting = claim.update(|next| {
                    stored.forget(next);
                    Ok::<_, StateFailure>(())
                });
                forgetting.await?;
            }
        }
        outcomes.extend(removing.settled.into_inner().unwrap_or_else(PoisonError::into_inner));
        for (target, effect) in self.actions() {
            let address = part_of(target, effect);
            let location = match address.segments() {
                [Segment::Machine(machine)] | [Segment::Machine(machine), Segment::Daemons] => Location::Machine(machine.clone()),
                _ => Location::Native(target.clone()),
            };
            let is_absent = matches!(found.get(target), Some(Effect::Resource { resource: None }));
            outcomes.extend(match (withheld.get(&address), effect) {
                (Some(needs), _) => Some(unavailable(location, RemovalError::refused(format!("waits for {}", needs.iter().format(", "))))),
                (None, Effect::Docker(_)) => None,
                (None, _) => Some(match failed.remove(&address) {
                    Some(Failure::Change(error)) => unavailable(location, error),
                    Some(Failure::Effect(error)) => unavailable(location, error),
                    None if is_absent => Outcome::Absent(target.clone()),
                    None => Outcome::Removed(target.clone()),
                }),
            });
        }
        let is_whole = matches!(self.selection, Selection::Workloads) && !outcomes.iter().any(Outcome::blocks_retirement);
        for (machine, runtime) in machines.iter().filter(|_| is_whole) {
            if let zirbana_docker::Host::Ssh(connection) = runtime.docker.host()
                && let Err(error) = crate::continuity::schedule::unschedule((connection, machine.name()), project).await
            {
                outcomes.push(unavailable(Location::Machine(machine.name().clone()), error));
            }
        }
        let applied = Applied { outcomes };
        if is_whole && !applied.partial() {
            let ending = claim.update(|draft| {
                draft.abandon_release();
                draft.records.retain(|address, record| {
                    !matches!(address.segments(), [Segment::App(_), Segment::Release] | [Segment::Container(_), Segment::Ingress]) || record.standing.as_ref().is_some_and(|request| request.protected)
                });
                Ok::<_, StateFailure>(())
            });
            ending.await?;
        }
        Ok(applied)
    }

    fn stored<'state>(&self, state: &'state Snapshot, owner: &Address, inputs: &Inputs<'_>) -> Option<Stored<'state>> {
        let Selection::Obsolete { data } = &self.selection else { return None };
        Stored::find(state, owner, &inputs.desired.declared, data)
    }

    fn graph(&self, inputs: &Inputs<'_>, state: &Snapshot, machines: &BTreeMap<Id<{ Kind::Machine }>, Runtime>) -> Result<Graph<Address, Value>, DeploymentError> {
        let is_serving = |runtime: &Runtime| runtime.view.containers.iter().any(|held| labelled(labels(held), WorkloadLabel::Ingress).is_some() && is_running(held));
        let served = machines
            .iter()
            .filter(|(_, runtime)| matches!(self.selection, Selection::Workloads) && is_serving(runtime))
            .map(|(machine, _)| (Address::from(machine).child(Segment::Ingress), Value::Null));
        let selected = self.actions().map(|(target, effect)| {
            let address = part_of(target, effect);
            let request = inputs.named.retire_machines.iter().find(|request| Address::from(&request.machine) == address);
            Ok((address, serde_json::to_value(request)?))
        });
        let works = served.map(Ok).chain(selected).collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let all = |is_chosen: fn(&[Segment]) -> bool| works.keys().filter(|address| is_chosen(address.segments())).cloned().collect::<BTreeSet<_>>();
        let entrances = all(|segments| matches!(segments, [Segment::Machine(_), Segment::Ingress]));
        let clients = all(|segments| matches!(segments, [Segment::Machine(_), Segment::Release | Segment::Daemons]));
        let users = &clients | &all(|segments| matches!(segments, [Segment::Machine(_), Segment::Services]));
        let retiring = all(|segments| matches!(segments, [Segment::Machine(_)]));
        let hosts = all(|segments| matches!(segments, [Segment::Route(_)]));
        let changes = works.into_iter().map(|(address, work)| {
            let (dependencies, after) = match address.segments() {
                [Segment::Machine(_), Segment::Release] => (entrances.clone(), BTreeSet::new()),
                [Segment::Machine(_), Segment::Services] => (clients.clone(), BTreeSet::new()),
                [Segment::Machine(_), Segment::Runtime] => (BTreeSet::new(), users.clone()),
                [Segment::Machine(_)] | [Segment::Instance(_), ..] => (users.clone(), BTreeSet::new()),
                [Segment::Machine(_), ..] | [Segment::Route(_)] => Default::default(),
                [Segment::Zone(_), ..] => (hosts.clone(), BTreeSet::new()),
                _ if state.contents.record.home(&address).is_some() => (users.clone(), BTreeSet::new()),
                _ => (retiring.clone(), BTreeSet::new()),
            };
            let removal = change(state, address, Action::Remove, work);
            match removal.address.segments() {
                [Segment::Machine(_), _] => Change { dependencies, after, recorded: false, basis: None, within: None, ..removal },
                _ => Change { dependencies, after, ..removal },
            }
        });
        let changes = changes.collect::<Vec<_>>();
        let records = state.records.iter().filter(|(address, _)| changes.iter().any(|change| change.address == **address)).collect::<Vec<_>>();
        Graph::new(changes, records).map_err(|invalid| RemovalError::refused(invalid.to_string()).into())
    }
}

fn part_of(target: &Target, effect: &Effect) -> Address {
    match (target, effect) {
        (Target::Resource(address), _) => address.clone(),
        (Target::Daemons(machine), _) => Address::from(machine).child(Segment::Daemons),
        (Target::Container { machine, .. }, Effect::Docker(Removal { stage: Stage::ServiceFrontend | Stage::Service, .. })) => Address::from(machine).child(Segment::Services),
        (Target::Container { machine, .. }, _) => Address::from(machine).child(Segment::Release),
        (Target::Network { machine, .. }, _) => Address::from(machine).child(Segment::Runtime),
    }
}

struct Removing<'run> {
    plan: &'run Retirement,
    inputs: &'run Inputs<'run>,
    suppliers: Suppliers<'run>,
    machines: &'run BTreeMap<Id<{ Kind::Machine }>, Runtime>,
    found: &'run BTreeMap<&'run Target, &'run Effect>,
    is_blocked: bool,
    bound: NonZero<usize>,
    settled: Mutex<Vec<Outcome>>,
}

impl Removing<'_> {
    async fn perform(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let address = &step.change.address.clone();
        match address.segments() {
            [Segment::Machine(name), Segment::Ingress] => {
                let (machine, runtime) = self.machine(name)?;
                crate::ingress::detach(self.suppliers.project, &runtime.docker, machine, &self.suppliers.claim.state()).await?;
            }
            [Segment::Machine(name), Segment::Daemons] => {
                let (machine, runtime) = self.machine(name)?;
                self.require(&Target::Daemons(machine.clone()), &Effect::Supervisor)?;
                Box::pin(supervisor::retire(&runtime.docker, name, self.suppliers.project, &self.suppliers.claim.state())).await?;
            }
            [Segment::Machine(name), _] => self.discard(name, address).await?,
            _ => {
                let (target, effect) = self.plan.actions().find(|(target, _)| **target == Target::Resource(address.clone())).ok_or(RemovalError::Drift)?;
                self.require(target, effect)?;
                if let Effect::Machine(reviewed) = effect {
                    let is_gone = matches!(self.found.get(target), Some(Effect::Machine(found)) if found.power.is_none());
                    (!self.is_blocked || is_gone).ok_or_else(in_use)?;
                    let request = self.inputs.named.retire_machines.iter().find(|request| Address::from(&request.machine) == *address).ok_or(RemovalError::Drift)?;
                    let (owned, _) = provider::owned(request, &self.suppliers.claim.state())?;
                    let is_same = (&owned.identity.id, &owned.identity.immutable, request.storage) == (&reviewed.id, &reviewed.immutable_id, reviewed.storage);
                    is_same.ok_or(RemovalError::Drift)?;
                }
                let state = self.suppliers.claim.state();
                if let Some(stored) = self.plan.stored(&state, address, self.inputs) {
                    let (project, accounts) = (self.suppliers.project, self.suppliers.topology.accounts);
                    return Box::pin(stored.dispose(&state, (project, accounts), self.machines, self.bound)).await.map(|()| Outputs::default());
                }
                return Box::pin(self.suppliers.perform(step, None)).await;
            }
        }
        Ok(Outputs::default())
    }

    fn machine(&self, name: &Name) -> Result<(&Id<{ Kind::Machine }>, &Runtime), RemovalError> {
        let (machine, runtime) = self.machines.iter().find(|(machine, _)| machine.name() == name).ok_or(RemovalError::Drift)?;
        let reviewed = self.plan.engines.get(machine).ok_or(RemovalError::Drift)?;
        let refused = || RemovalError::DifferentEngine { expected: reviewed.clone(), actual: runtime.engine.clone() };
        (runtime.engine == *reviewed).ok_or_else(refused).map(|()| (machine, runtime))
    }

    fn require(&self, target: &Target, reviewed: &Effect) -> Result<(), RemovalError> {
        let is_confirmed = match (reviewed, self.found.get(target)) {
            (Effect::Dns { records }, Some(Effect::Dns { records: found })) => found.is_subset(records),
            (Effect::Machine(reviewed), Some(Effect::Machine(found))) => *found == ProviderImpact { power: found.power.and(reviewed.power), ..reviewed.clone() },
            (Effect::Resource { resource }, Some(Effect::Resource { resource: found })) => found == resource || found.is_none(),
            (Effect::Docker(reviewed), Some(Effect::Docker(found))) => found == reviewed,
            (Effect::Supervisor, Some(Effect::Supervisor)) => true,
            _ => false,
        };
        is_confirmed.ok_or(RemovalError::Drift)
    }

    async fn discard(&self, name: &Name, part: &Address) -> Result<(), DeploymentError> {
        let (_, runtime) = self.machine(name)?;
        let steps = self.plan.actions().filter(|(target, effect)| part_of(target, effect) == *part);
        let steps = steps.filter_map(|(target, effect)| if let Effect::Docker(step) = effect { Some((target, effect, step)) } else { None }).sorted_by_key(|(.., step)| step.stage);
        let mut failed = BTreeSet::new();
        for (target, effect, step) in steps {
            let id = &step.asset.id;
            let removed = async {
                if !self.found.contains_key(target) && !present(&runtime.view, id) {
                    return Ok(Outcome::Absent(target.clone()));
                }
                self.require(target, effect)?;
                (!step.dependencies.iter().any(|needed| failed.contains(needed))).ok_or_else(|| RemovalError::refused("a container that uses it could not be removed"))?;
                (!self.is_blocked || matches!(step.stage, Stage::Workload | Stage::Network)).ok_or_else(in_use)?;
                self.suppliers.claim.require_current().await?;
                runtime.docker.remove_owned(self.suppliers.project, id).await.map_err(RemovalError::from)?;
                Ok::<_, DeploymentError>(Outcome::Removed(target.clone()))
            };
            let outcome = DeploymentError::contained(removed.await)?.unwrap_or_else(|error| {
                failed.insert(id);
                unavailable(Location::Native(target.clone()), error)
            });
            self.settled.lock().unwrap_or_else(PoisonError::into_inner).push(outcome);
        }
        failed.is_empty().ok_or(DeploymentError::Unresolved("removals"))
    }
}

fn in_use() -> RemovalError { RemovalError::refused("cannot retire a service while another workload could still be using it") }

impl Applied {
    pub fn partial(&self) -> bool { self.outcomes.iter().any(Outcome::blocks_retirement) }
}

impl fmt::Display for Retirement {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Retirement plan for {}.{}", self.backend, self.environment)?;
        self.actions().try_for_each(|(target, effect)| writeln!(out, "  {target}: {effect}"))?;
        self.outcomes.iter().try_for_each(|item| writeln!(out, "  {item}"))?;
        writeln!(out, "Removing a Docker container preserves its mounts. The disks of a retired machine follow their declared disposition. State history stays in place.")
    }
}

impl fmt::Display for Applied {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.outcomes.iter().try_for_each(|item| writeln!(out, "  {item}")) }
}

fn recorded(state: &Snapshot, named: &Environment) -> Environment { state.contents.declared.as_deref().cloned().unwrap_or_else(|| Environment::new(named.id.clone())) }

pub async fn plan(run: &Run, document: &Document, environment: &Name, host: &Host, selection: Selection) -> Result<Retirement, DeploymentError> {
    let inputs = Inputs::read(run, document, environment, host, &selection).await?;
    let state = inputs.operator.state().await?;
    let recorded = recorded(&state, inputs.named);
    let accounts = resources::accounts(document, inputs.named, &recorded, &state, host).await?;
    let removal = Resources { project: &inputs.operator.project, backend: &document.backend, named: inputs.named, recorded: &recorded, accounts: &accounts };
    let Discovery { machines, actions, outcomes } = inputs.discover(&removal, &state, &selection, run.parallel).await?;
    let scope = Retirement::scope(&selection, &actions, &state);
    selection.require_settled(&state, &scope)?;
    let engines = machines.into_iter().map(|(machine, runtime)| (machine, runtime.engine)).collect();
    Ok(Retirement { backend: document.backend.clone(), environment: environment.clone(), selection, basis: state.parts(&scope)?, engines, actions, outcomes })
}

fn protected(held: &Address) -> String { format!("{held} is protected. Declare it with `protect` set to `false` and apply that before it can go") }

fn unavailable(location: Location, error: impl Error) -> Outcome { Outcome::Unavailable { location, error: Report::new(error).to_string() } }

mod data;
mod discovery;
mod observation;
pub(crate) mod provider;
pub mod report;
pub(crate) mod resources;
mod supervisor;
