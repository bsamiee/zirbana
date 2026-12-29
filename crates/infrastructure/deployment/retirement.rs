use core::fmt;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::serde_as;
use zirbana::reference::{Address, Kind, Segment};
use zirbana::{names::Name, project::Document};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Scope, StateFailure};

use self::discovery::{Discovery, Inputs};
use self::report::{Effect, Outcome, Stage, Target};
use self::{execution::Removing, observation::Runtime};
use crate::DeploymentError;
use crate::apply::{Schedule, execute};
use crate::changes::{self, change};
use crate::disclosure::Kept;
use crate::host::{Host, Run};
use crate::report::ErrorReport;
use crate::state::{Claim, Snapshot, claimed, environment, is_released};
use crate::suppliers::Suppliers;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod data;
mod discovery;
mod execution;
mod hosts;
mod observation;
mod orders;
pub mod report;
pub(crate) mod resources;
mod storage;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Selection {
    Obsolete { data: BTreeSet<String> },
    Workloads,
}

impl Selection {
    const fn is_whole(&self) -> bool { matches!(self, Self::Workloads) }
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Retirement {
    backend: Name,
    pub(crate) environment: Name,
    selection: Selection,
    moves: BTreeMap<Address, Address>,
    basis: BTreeMap<Address, Fingerprint>,
    engines: BTreeMap<Name, String>,
    graph: Graph<Address, Value>,
    pub actions: Vec<(Target, Effect)>,
    pub outcomes: Vec<Outcome>,
    #[serde(skip)]
    seen: Kept<Mutex<Option<Seen>>>,
}

struct Seen {
    basis: Fingerprint,
    machines: BTreeMap<Name, Runtime>,
}

#[serde_as]
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Applied {
    pub outcomes: Vec<Outcome>,
    #[serde_as(serialize_as = "Vec<ErrorReport>")]
    #[schemars(with = "Vec<String>")]
    pub failures: Vec<DeploymentError>,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RemovalError {
    #[error("the environment has unfinished deployment {0}")]
    Deploying(Revision),
    #[error("{difference}")]
    Stale { difference: Difference, selection: Selection },
    #[error("{0}")]
    Refused(Cow<'static, str>),
}

#[derive(Debug, derive_more::Display)]
pub enum Difference {
    #[display("Docker engine changed from {expected} to {actual}")]
    Engine { expected: String, actual: String },
    #[display("the observed dependencies or ownership changed")]
    Observed,
    #[display("{_0} changed after the removal was planned")]
    Recorded(Box<Address>),
}

impl RemovalError {
    pub(crate) fn refused(reason: impl Into<Cow<'static, str>>) -> Self { Self::Refused(reason.into()) }
}

impl From<RemovalError> for DeploymentError {
    fn from(error: RemovalError) -> Self { Self::Retirement(Box::new(error)) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Role {
    Gateway,
    Workloads,
    Daemons,
    Server,
    Share,
    Services,
    Storage,
    Networks,
    Timer,
    Route,
    Zone,
    Machine,
    Hosted,
    Object,
    Order,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ORDER]

impl Role {
    fn of(step: &Address, is_share: bool) -> Self {
        match step.segments() {
            _ if is_share => Self::Share,
            [.., Segment::Order(_)] => Self::Order,
            [Segment::Machine(_)] => Self::Machine,
            [Segment::Machine(_), Segment::Ingress] => Self::Gateway,
            [Segment::Machine(_), Segment::Release] => Self::Workloads,
            [Segment::Machine(_), Segment::Services] => Self::Services,
            [Segment::Machine(_), Segment::Runtime] => Self::Networks,
            [Segment::Machine(_), Segment::Daemons] => Self::Daemons,
            [Segment::Machine(_), ..] => Self::Timer,
            [Segment::Instance(_)] => Self::Server,
            [Segment::Instance(_), ..] => Self::Hosted,
            [Segment::Container(_) | Segment::Volume(_)] | [Segment::App(_), Segment::Process(_), ..] => Self::Storage,
            [Segment::Route(_)] => Self::Route,
            [Segment::Zone(_), ..] => Self::Zone,
            _ => Self::Object,
        }
    }

    const fn waits(self) -> (&'static [Self], &'static [Self]) {
        match self {
            Self::Gateway | Self::Daemons | Self::Share | Self::Order => (&[], &[]),
            Self::Route => (&[Self::Gateway], &[]),
            Self::Workloads => (&[Self::Gateway], &[Self::Route]),
            Self::Server => (&[Self::Workloads, Self::Daemons], &[]),
            Self::Services => (&[Self::Workloads, Self::Daemons], &[Self::Server]),
            Self::Storage => (&[Self::Workloads, Self::Services, Self::Server, Self::Share], &[]),
            Self::Networks => (&[], &[Self::Workloads, Self::Daemons, Self::Services]),
            Self::Timer => (&[Self::Workloads, Self::Daemons, Self::Services], &[]),
            Self::Machine => (&[Self::Workloads, Self::Daemons, Self::Services, Self::Server, Self::Storage, Self::Route], &[Self::Networks]),
            Self::Hosted => (&[Self::Workloads, Self::Daemons, Self::Services, Self::Server], &[]),
            Self::Zone => (&[Self::Route], &[]),
            Self::Object => (&[Self::Machine, Self::Storage], &[]),
        }
    }

    const fn is_recorded(self) -> bool { matches!(self, Self::Share | Self::Route | Self::Zone | Self::Machine | Self::Hosted | Self::Object | Self::Storage | Self::Order) }
}

fn changed(target: &Target, effect: &Effect) -> Address {
    match (target, effect) {
        (Target::Resource(address), _) => address.clone(),
        (Target::Container { machine, .. }, Effect::Container { stage: Stage::ServiceFrontend | Stage::Service, .. }) => changes::machine_address(machine.name(), Some(Segment::Services)),
        (Target::Container { machine, .. } | Target::Volume { machine, .. }, _) => changes::machine_address(machine.name(), Some(Segment::Release)),
        (Target::Network { machine, .. }, _) => changes::machine_address(machine.name(), Some(Segment::Runtime)),
    }
}

fn ordered(inputs: &Inputs<'_>, steps: &BTreeSet<Address>, actions: &[(Target, Effect)]) -> Result<Graph<Address, Value>, DeploymentError> {
    let state = &inputs.state;
    let orders = actions
        .iter()
        .filter_map(|(target, effect)| match (target, effect) {
            (Target::Resource(address), Effect::Order { object, .. }) => Some((address, object)),
            _ => None,
        })
        .collect::<BTreeMap<_, _>>();
    let servers = steps.iter().filter(|step| step.kind() != Kind::Order).filter_map(|step| Some((step, inputs.server(state, step)?.address))).collect::<BTreeMap<_, _>>();
    let roles = steps.iter().chain(servers.values()).map(|step| (Role::of(step, servers.contains_key(step)), step)).collect::<BTreeSet<_>>();
    let playing = |chosen: &[Role]| roles.iter().filter(|(role, _)| chosen.contains(role)).map(|&(_, step)| step.clone()).collect::<BTreeSet<_>>();
    let changes = roles.iter().map(|&(role, step)| {
        let request = inputs.named.retire_machines.iter().find(|request| Address::from(&request.machine) == *step);
        let ((needs, after), recorded) = (role.waits(), role.is_recorded() && (role != Role::Machine || request.is_some()));
        let work = orders.get(step).map_or_else(|| serde_json::to_value(request), serde_json::to_value)?;
        let removal = change(state, step.clone(), if role == Role::Server { Action::Run } else { Action::Remove }, work);
        let prior = orders.keys().copied().filter(|order| {
            *order != step && (step.contains(order) || orders::key(order).and_then(|(owner, id)| orders::request(state, &owner, id)).is_some_and(|pending| pending.dependencies.contains(step)))
        });
        Ok(Change {
            dependencies: playing(needs).into_iter().chain(prior.cloned()).collect(),
            after: playing(after),
            part_of: servers.get(step).cloned(),
            basis: removal.basis.filter(|_| recorded),
            recorded,
            within: removal.within.filter(|_| recorded || matches!(role, Role::Server | Role::Machine)),
            ..removal
        })
    });
    linked(inputs, state, changes.collect::<Result<_, DeploymentError>>()?)
}

fn linked(inputs: &Inputs<'_>, state: &Snapshot, changes: Vec<Change<Address, Value>>) -> Result<Graph<Address, Value>, DeploymentError> {
    let removed = changes.iter().filter(|change| change.action != Action::Run).map(|change| change.address.clone()).collect::<BTreeSet<_>>();
    let judged = state.records.iter().filter(|(address, _)| removed.contains(*address)).map(|(address, record)| {
        let mut record = record.clone().map(|mut request| {
            request.dependencies.retain(|dependency| request.action != Action::Remove && !(address.kind() == Kind::Disk && dependency.kind() == Kind::Machine));
            request
        });
        record.left.clear();
        record.protect(inputs.protection(state, address).is_some());
        (address, record)
    });
    let judged = judged.collect::<BTreeMap<_, _>>();
    Ok(Graph::new(changes, judged.iter().map(|(address, record)| (*address, record)))?)
}

// --- [REVIEW]

pub async fn plan(run: &Run, document: &Document, environment: &Name, host: &Host, selection: Selection) -> Result<Retirement, DeploymentError> {
    let inputs = Inputs::read(run, document, environment, host, &selection).await?;
    let Discovery { machines, actions, outcomes } = run.observing(async || inputs.discover(&inputs.state, &selection, run.parallel).await).await?;
    let emptied = machines.keys().filter(|_| selection.is_whole());
    let emptied = emptied.flat_map(|machine| [Segment::Ingress, Segment::Release].map(|part| changes::machine_address(machine, Some(part))));
    let left = machines.keys().filter(|machine| inputs.former.contains(*machine)).map(|machine| changes::machine_address(machine, Some(Segment::Release)));
    let steps = actions.iter().map(|(target, effect)| changed(target, effect)).chain(emptied).chain(left).collect::<BTreeSet<_>>();
    let planned = Retirement {
        backend: document.backend.clone(),
        environment: environment.clone(),
        selection,
        moves: inputs.state.moving.clone(),
        basis: BTreeMap::new(),
        engines: machines.iter().map(|(machine, runtime)| (machine.clone(), runtime.engine.clone())).collect(),
        graph: ordered(&inputs, &steps, &actions)?,
        actions,
        outcomes,
        seen: Kept(Mutex::new(Some(Seen { basis: Fingerprint::of(&(document, &inputs.state))?, machines }))),
    };
    let scope = planned.scope(&inputs.state);
    planned.require_settled(&inputs.state, &scope)?;
    Ok(Retirement { basis: planned.parts(&inputs.state, &scope)?, ..planned })
}

impl Retirement {
    #[must_use]
    pub fn is_partial(&self) -> bool { self.outcomes.iter().any(Outcome::is_unresolved) }

    fn stale(&self, difference: Difference) -> RemovalError { RemovalError::Stale { difference, selection: self.selection.clone() } }

    fn gives_up(&self) -> bool { !self.actions.is_empty() && self.actions.iter().all(|(_, effect)| matches!(effect, Effect::Abandoned(_))) }

    fn scope(&self, state: &Snapshot) -> Scope {
        let touched = self.actions.iter().map(|(target, effect)| match effect {
            Effect::Container { owner: Some(owner), .. } => claimed(owner),
            Effect::Order { .. } => changed(target, effect).parent().map_or_else(|| changed(target, effect), |address| claimed(&address)),
            _ => claimed(&changed(target, effect)),
        });
        let emptied = self.actions.iter().filter_map(|(target, _)| match target {
            Target::Resource(address) if address.kind() == Kind::Machine => address.root().try_as_machine_ref(),
            _ => None,
        });
        let upkeep = (state.upkeep.is_some() && emptied.clone().next().is_some()).then(environment);
        let left = emptied.flat_map(|machine| state.volumes.on(machine)).map(claimed);
        let storage = self.actions.iter().filter_map(|(_, effect)| match effect {
            Effect::Storage { volumes, data } => Some((volumes, data)),
            _ => None,
        });
        let servers = self.graph.iter().filter_map(|change| change.part_of.as_ref());
        let services = servers.clone().filter_map(|address| {
            let (name, _) = state.services.server(address)?;
            state.service_volume(name)
        });
        let selected = storage.clone().flat_map(|(volumes, _)| volumes).map(|(point, held)| (point, held));
        let mounts = selected.chain(services).flat_map(|(point, volume)| {
            let machine = point.replica.machine.iter().map(|on| changes::machine_address(on, None));
            let disk = volume.backing.iter().map(|backing| Address::from(&backing.disk));
            core::iter::once(point.replica.owner.clone()).chain(machine).chain(disk)
        });
        let affected = storage.flat_map(|(_, data)| data.iter().map(claimed));
        let released = state.records.keys().filter(|address| is_released(address)).map(claimed).chain(state.holders().cloned()).chain([environment()]);
        let written = touched.chain(upkeep).chain(left).chain(servers.cloned()).chain(affected).chain(self.basis.keys().cloned());
        Scope::write(written.chain(released.filter(|_| self.selection.is_whole()))).reading(mounts.chain([environment(), Segment::Backup.into()])).reading(self.moves.values())
    }

    fn parts(&self, state: &Snapshot, scope: &Scope) -> Result<BTreeMap<Address, Fingerprint>, StateFailure> {
        let orders = self.actions.iter().filter_map(|(target, effect)| match (target, effect) {
            (Target::Resource(address), Effect::Order { .. }) => orders::key(address),
            _ => None,
        });
        let mut orders = orders.peekable();
        match orders.peek() {
            None => state.parts(scope),
            Some(_) => {
                let mut state = state.clone();
                orders.for_each(|(owner, id)| state.forget_order(&owner, id));
                state.parts(scope)
            }
        }
    }

    fn gone(&self, inputs: &Inputs<'_>, state: &Snapshot) -> BTreeSet<&Address> {
        let is_gone = |address: &Address| {
            if let Some((owner, id)) = orders::key(address) {
                return state.record(address).is_some_and(|record| record.removed().is_some())
                    || state.record(&owner).is_some_and(|record| record.removed().is_some()) && orders::request(state, &owner, id).is_none();
            }
            state.record(address).is_none_or(|record| record.is_vacant() || record.removed().is_some()) && inputs.server(state, address).is_none() && state.volumes.selected(address).next().is_none()
        };
        let has_left = |change: &Change<Address, Value>| match change.address.segments() {
            [Segment::Machine(name), ..] => !change.recorded && inputs.has_left(name) && !state.hosts.contains_key(name),
            _ => false,
        };
        self.graph.iter().filter(|change| has_left(change) || change.recorded && is_gone(&change.address)).map(|change| &change.address).collect()
    }

    fn require_settled(&self, state: &Snapshot, scope: &Scope) -> Result<(), RemovalError> {
        state.unsettled(scope).filter(|_| !(self.selection.is_whole() || self.gives_up())).map_or(Ok(()), |pending| Err(RemovalError::Deploying(pending.revision)))
    }

    fn require_reviewed(&self, state: &Snapshot, scope: &Scope, gone: &BTreeSet<&Address>) -> Result<(), DeploymentError> {
        let is_begun = |change: &Change<Address, Value>| {
            let latest = state.record(&change.address).and_then(|record| record.latest.as_ref());
            latest.is_some_and(|request| request.action == Action::Remove && request.basis == change.basis)
        };
        let ours = self.graph.iter().filter(|change| gone.contains(&change.address) || change.recorded && is_begun(change)).collect::<Vec<_>>();
        let current = self.parts(state, scope)?;
        let has_emptied = ours.iter().any(|change| change.address.kind() == Kind::Machine);
        let is_ours = |part: &Address| {
            let is_forgotten = self.selection.is_whole() && is_released(part) && state.record(part).is_none();
            let is_left = has_emptied && !current.contains_key(part);
            is_forgotten || is_left || ours.iter().any(|change| [Some(&change.address), change.part_of.as_ref()].into_iter().flatten().any(|above| above.contains(part)))
        };
        let changed = state.unreviewed_move(&self.moves).or_else(|| crate::state::differing(&current, &self.basis, PartialEq::eq).find(|part| !is_ours(part)));
        changed.map_or(Ok(()), |part| Err(self.stale(Difference::Recorded(Box::new(part.clone()))).into()))
    }
}

// --- [REMOVAL]

impl Retirement {
    pub async fn apply(&self, run: &Run, document: &Document, host: &Host) -> Result<Applied, DeploymentError> {
        (document.backend == self.backend).ok_or_else(|| RemovalError::refused(format!("this retirement plan belongs to backend {}, current backend is {}", self.backend, document.backend)))?;
        let inputs = Inputs::read(run, document, &self.environment, host, &self.selection).await?;
        let scope = self.scope(&inputs.state);
        let removing = inputs.operator.reviewed(run, scope.clone(), format!("destroy {}", self.environment), async |review| {
            let state = review.state();
            crate::rotation::ensure_idle(&state, &self.environment)?;
            let gone = self.gone(&inputs, &state);
            self.require_reviewed(&state, &scope, &gone)?;
            self.require_settled(&state, &scope)?;
            let graph = self.remaining(&inputs, &state, &gone)?;
            let discovery = run.observing(async || self.discovery(run, &inputs, &state, &gone).await).await?;
            if state.renaming() {
                let found = discovery.actions.iter().map(|(target, effect)| (target, effect)).collect::<BTreeMap<_, _>>();
                let engines = discovery.machines.iter().all(|(machine, runtime)| self.engines.get(machine) == Some(&runtime.engine));
                let mut remaining = self.actions.iter().filter(|(target, effect)| !gone.contains(&changed(target, effect)));
                let effects = remaining.clone().count() == found.len() && remaining.all(|(target, held)| found.get(target).is_some_and(|effect| held.is_confirmed(effect)));
                (engines && effects && !discovery.outcomes.iter().any(Outcome::is_unresolved)).ok_or_else(|| self.stale(Difference::Observed))?;
            }
            let claim = review.accept().await?;
            let retiring = async || Box::pin(self.execute(run, &inputs, discovery, graph, claim)).await;
            match self.selection {
                Selection::Workloads => Box::pin(crate::workloads::retire(run, &inputs.operator, &state, |address| inputs.protection(&state, address).is_some(), retiring)).await,
                Selection::Obsolete { .. } => retiring().await,
            }
        });
        removing.await
    }

    fn remaining(&self, inputs: &Inputs<'_>, state: &Snapshot, gone: &BTreeSet<&Address>) -> Result<Graph<Address, Value>, DeploymentError> {
        let left = self.graph.iter().filter(|change| !gone.contains(&change.address)).map(|change| Change {
            dependencies: change.dependencies.iter().filter(|needed| !gone.contains(*needed)).cloned().collect(),
            after: change.after.iter().filter(|needed| !gone.contains(*needed)).cloned().collect(),
            ..change.clone()
        });
        linked(inputs, state, left.collect())
    }

    async fn discovery(&self, run: &Run, inputs: &Inputs<'_>, state: &Snapshot, gone: &BTreeSet<&Address>) -> Result<Discovery, DeploymentError> {
        let (seen, basis) = (self.seen.0.lock().take(), Fingerprint::of(&(inputs.operator.document, state))?);
        let selection = match &self.selection {
            Selection::Obsolete { data } => Selection::Obsolete { data: data - &gone.iter().map(ToString::to_string).collect::<BTreeSet<_>>() },
            Selection::Workloads => Selection::Workloads,
        };
        match seen.filter(|held| held.basis == basis && !state.renaming()) {
            Some(Seen { machines, .. }) => Ok(Discovery { machines, actions: self.actions.clone(), outcomes: self.outcomes.clone() }),
            None => inputs.discover(state, &selection, run.parallel).await,
        }
    }

    async fn execute(&self, run: &Run, inputs: &Inputs<'_>, Discovery { machines, actions, mut outcomes }: Discovery, graph: Graph<Address, Value>, claim: &Claim) -> Result<Applied, DeploymentError> {
        let (state, connections) = (claim.state(), inputs.operator.connections(&inputs.recorded));
        let machines = machines.into_iter().map(|(name, runtime)| (name, Runtime { docker: claim.fenced(runtime.docker), ..runtime })).collect::<BTreeMap<_, _>>();
        let ids = inputs.machines().filter_map(|machine| Some((machine.id.clone(), machines.get(machine.id.name())?.docker.clone()))).collect();
        let (reviewed, retiring) = (self.actions.iter().map(|(target, _)| target).collect::<BTreeSet<_>>(), inputs.retiring());
        outcomes.extend(actions.iter().filter(|(target, _)| !reviewed.contains(target)).map(|(target, _)| Outcome::unavailable(target.clone(), self.stale(Difference::Observed))));
        let removing = Removing {
            plan: self,
            inputs,
            suppliers: Suppliers { dockers: &ids, ..inputs.operator.suppliers(&connections, claim, &state) },
            machines: &machines,
            found: actions.iter().map(|(target, effect)| (target, effect)).collect(),
            is_blocked: outcomes.iter().any(|outcome| outcome.blocks_provider(&retiring)),
            bound: run.parallel,
            settled: Mutex::default(),
        };
        let (execution, ended) = execute(run, graph, claim, Schedule { .. }, async |step| removing.perform(step).await).await;
        let mut applied = removing.report(outcomes, execution, ended);
        let is_finished = self.selection.is_whole() && !applied.is_partial();
        let left = claim.state();
        let concluding = claim.update(|draft| {
            if is_finished {
                draft.abandon_release();
                draft.records.retain(|address, _| !is_released(address) || inputs.protection(&left, address).is_some());
            }
            Ok::<_, StateFailure>(())
        });
        applied.failures.extend(concluding.await.err().map(DeploymentError::from));
        Ok(applied)
    }
}

// --- [REPORTS]

impl Applied {
    #[must_use]
    pub fn is_partial(&self) -> bool { !self.failures.is_empty() || self.outcomes.iter().any(Outcome::is_unresolved) }

    #[must_use]
    pub fn unresolved(self) -> Vec<DeploymentError> {
        let unexplained = (self.failures.is_empty() && self.is_partial()).then_some(DeploymentError::Unresolved("removals"));
        self.failures.into_iter().chain(unexplained).collect()
    }
}

impl fmt::Display for Retirement {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Retirement plan for {}.{}", self.backend, self.environment)?;
        self.actions.iter().try_for_each(|(target, effect)| writeln!(out, "  {target}: {effect}"))?;
        self.outcomes.iter().try_for_each(|item| writeln!(out, "  {item}"))?;
        writeln!(out, "Every other volume stays. State history stays in place.")
    }
}

impl fmt::Display for Applied {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.outcomes.iter().try_for_each(|item| writeln!(out, "  {item}")) }
}

fn in_use() -> RemovalError { RemovalError::refused("cannot retire a service while another workload could still be using it") }

pub(crate) fn protected(held: &Address) -> String { format!("{held} is protected. Declare it with `protect` set to `false` and apply that before it can go") }
