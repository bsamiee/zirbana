use core::{fmt, future::pending};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::serde_as;
use shlex::Quoter;
use zirbana::reference::{Address, Kind, Segment};
use zirbana::{names::Name, project::Document};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::record::Record;
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Scope, StateFailure};

use self::discovery::{Discovery, Inputs};
use self::report::{Effect, Outcome, Stage, Target};
use self::{execution::Removing, observation::Runtime};
use crate::changes::{self, change};
use crate::disclosure::Kept;
use crate::host::{Host, Run};
use crate::report::ErrorReport;
use crate::state::{Claim, Snapshot, claimed, environment, is_released};
use crate::suppliers::Suppliers;
use crate::{DeploymentError, apply::execute};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod data;
mod discovery;
mod execution;
mod hosts;
mod observation;
pub mod report;
pub(crate) mod resources;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Selection {
    Obsolete { data: BTreeSet<String> },
    Workloads,
}

impl Selection {
    const fn is_whole(&self) -> bool { matches!(self, Self::Workloads) }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Retirement {
    backend: Name,
    pub(crate) environment: Name,
    selection: Selection,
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
#[derive(Debug, Serialize)]
pub struct Applied {
    pub outcomes: Vec<Outcome>,
    #[serde_as(serialize_as = "Vec<ErrorReport>")]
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
    Networks,
    Timer,
    Route,
    Zone,
    Machine,
    Hosted,
    Object,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ORDER]

impl Role {
    fn of(step: &Address, is_share: bool) -> Self {
        match step.segments() {
            _ if is_share => Self::Share,
            [Segment::Machine(_)] => Self::Machine,
            [Segment::Machine(_), Segment::Ingress] => Self::Gateway,
            [Segment::Machine(_), Segment::Release] => Self::Workloads,
            [Segment::Machine(_), Segment::Services] => Self::Services,
            [Segment::Machine(_), Segment::Runtime] => Self::Networks,
            [Segment::Machine(_), Segment::Daemons] => Self::Daemons,
            [Segment::Machine(_), ..] => Self::Timer,
            [Segment::Instance(_)] => Self::Server,
            [Segment::Instance(_), ..] => Self::Hosted,
            [Segment::Route(_)] => Self::Route,
            [Segment::Zone(_), ..] => Self::Zone,
            _ => Self::Object,
        }
    }

    const fn waits(self) -> (&'static [Self], &'static [Self]) {
        match self {
            Self::Gateway | Self::Daemons | Self::Share => (&[], &[]),
            Self::Route => (&[Self::Gateway], &[]),
            Self::Workloads => (&[Self::Gateway], &[Self::Route]),
            Self::Server => (&[Self::Workloads, Self::Daemons], &[]),
            Self::Services => (&[Self::Workloads, Self::Daemons], &[Self::Server]),
            Self::Networks => (&[], &[Self::Workloads, Self::Daemons, Self::Services]),
            Self::Timer => (&[Self::Workloads, Self::Daemons, Self::Services], &[]),
            Self::Machine => (&[Self::Workloads, Self::Daemons, Self::Services, Self::Server, Self::Route], &[Self::Networks]),
            Self::Hosted => (&[Self::Workloads, Self::Daemons, Self::Services, Self::Server], &[]),
            Self::Zone => (&[Self::Route], &[]),
            Self::Object => (&[Self::Machine], &[]),
        }
    }

    const fn is_recorded(self) -> bool { matches!(self, Self::Share | Self::Route | Self::Zone | Self::Machine | Self::Hosted | Self::Object) }
}

fn changed(target: &Target, effect: &Effect) -> Address {
    match (target, effect) {
        (Target::Resource(address), _) => address.clone(),
        (Target::Container { machine, .. }, Effect::Container { stage: Stage::ServiceFrontend | Stage::Service, .. }) => changes::machine_address(machine.name(), Some(Segment::Services)),
        (Target::Container { machine, .. } | Target::Volume { machine, .. }, _) => changes::machine_address(machine.name(), Some(Segment::Release)),
        (Target::Network { machine, .. }, _) => changes::machine_address(machine.name(), Some(Segment::Runtime)),
    }
}

fn ordered(inputs: &Inputs<'_>, steps: &BTreeSet<Address>) -> Result<Graph<Address, Value>, DeploymentError> {
    let state = &inputs.state;
    let servers = steps.iter().filter_map(|step| Some((step, inputs.server(state, step)?.address))).collect::<BTreeMap<_, _>>();
    let roles = steps.iter().chain(servers.values()).map(|step| (Role::of(step, servers.contains_key(step)), step)).collect::<BTreeSet<_>>();
    let playing = |chosen: &[Role]| roles.iter().filter(|(role, _)| chosen.contains(role)).map(|&(_, step)| step.clone()).collect();
    let changes = roles.iter().map(|&(role, step)| {
        let request = inputs.named.retire_machines.iter().find(|request| Address::from(&request.machine) == *step);
        let ((needs, after), recorded) = (role.waits(), role.is_recorded() && (role != Role::Machine || request.is_some()));
        let removal = change(state, step.clone(), if role == Role::Server { Action::Run } else { Action::Remove }, serde_json::to_value(request)?);
        Ok(Change {
            dependencies: playing(needs),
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
        let mut record = record.clone();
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
        basis: BTreeMap::new(),
        engines: machines.iter().map(|(machine, runtime)| (machine.clone(), runtime.engine.clone())).collect(),
        graph: ordered(&inputs, &steps)?,
        actions,
        outcomes,
        seen: Kept(Mutex::new(Some(Seen { basis: Fingerprint::of(&(document, &inputs.state))?, machines }))),
    };
    let scope = planned.scope(&inputs.state);
    planned.require_settled(&inputs.state, &scope)?;
    Ok(Retirement { basis: inputs.state.parts(&scope)?, ..planned })
}

impl Retirement {
    #[must_use]
    pub fn is_partial(&self) -> bool { self.outcomes.iter().any(Outcome::is_unresolved) }

    fn stale(&self, difference: Difference) -> RemovalError { RemovalError::Stale { difference, selection: self.selection.clone() } }

    fn gives_up(&self) -> bool { !self.actions.is_empty() && self.actions.iter().all(|(_, effect)| matches!(effect, Effect::Abandoned(_))) }

    fn scope(&self, state: &Snapshot) -> Scope {
        let touched = self.actions.iter().map(|(target, effect)| match effect {
            Effect::Container { owner: Some(owner), .. } => claimed(owner),
            _ => claimed(&changed(target, effect)),
        });
        let emptied = self.actions.iter().filter_map(|(target, _)| match target {
            Target::Resource(address) =>
                if let [Segment::Machine(name)] = address.segments() {
                    Some(name)
                } else {
                    None
                },
            Target::Container { .. } | Target::Network { .. } | Target::Volume { .. } => None,
        });
        let left = emptied.flat_map(|machine| state.volumes.on(machine)).cloned();
        let servers = self.graph.iter().filter_map(|change| change.part_of.clone());
        let released = state.records.keys().filter(|address| is_released(address)).map(claimed).chain(state.holders().cloned()).chain([environment()]);
        Scope::write(touched.chain(left).chain(servers).chain(self.basis.keys().cloned()).chain(released.filter(|_| self.selection.is_whole()))).reading([environment()])
    }

    fn gone(&self, inputs: &Inputs<'_>, state: &Snapshot) -> BTreeSet<&Address> {
        let is_gone = |address: &Address| state.record(address).is_none_or(Record::is_vacant) && inputs.server(state, address).is_none();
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
        let current = state.parts(scope)?;
        let has_emptied = ours.iter().any(|change| change.address.kind() == Kind::Machine);
        let is_ours = |part: &Address| {
            let is_forgotten = self.selection.is_whole() && is_released(part) && state.record(part).is_none();
            let is_left = has_emptied && !current.contains_key(part);
            is_forgotten || is_left || ours.iter().any(|change| [Some(&change.address), change.part_of.as_ref()].into_iter().flatten().any(|above| above.contains(part)))
        };
        let changed = current.keys().chain(self.basis.keys()).find(|part| current.get(*part) != self.basis.get(*part) && !is_ours(part));
        changed.map_or(Ok(()), |part| Err(self.stale(Difference::Recorded(Box::new(part.clone()))).into()))
    }
}

// --- [REMOVAL]

impl Retirement {
    pub async fn apply(&self, run: &Run, document: &Document, host: &Host) -> Result<Applied, DeploymentError> {
        (document.backend == self.backend).ok_or_else(|| RemovalError::refused(format!("this retirement plan belongs to backend {}, current backend is {}", self.backend, document.backend)))?;
        let inputs = Inputs::read(run, document, &self.environment, host, &self.selection).await?;
        let scope = self.scope(&inputs.state);
        let removing = inputs.operator.claimed(run, scope.clone(), format!("destroy {}", self.environment), async |claim| {
            let state = claim.state();
            let gone = self.gone(&inputs, &state);
            self.require_reviewed(&state, &scope, &gone)?;
            self.require_settled(&state, &scope)?;
            let graph = self.remaining(&inputs, &state, &gone)?;
            let discovery = run.observing(async || self.discovery(run, &inputs, &state, &gone).await).await?;
            Box::pin(self.execute(run, &inputs, discovery, graph, claim)).await
        });
        removing.await
    }

    fn remaining(&self, inputs: &Inputs<'_>, state: &Snapshot, gone: &BTreeSet<&Address>) -> Result<Graph<Address, Value>, DeploymentError> {
        let left = self
            .graph
            .iter()
            .filter(|change| !gone.contains(&change.address))
            .map(|change| Change { dependencies: change.dependencies.iter().filter(|needed| !gone.contains(*needed)).cloned().collect(), ..change.clone() });
        linked(inputs, state, left.collect())
    }

    async fn discovery(&self, run: &Run, inputs: &Inputs<'_>, state: &Snapshot, gone: &BTreeSet<&Address>) -> Result<Discovery, DeploymentError> {
        let (seen, basis) = (self.seen.0.lock().take(), Fingerprint::of(&(inputs.operator.document, state))?);
        let selection = match &self.selection {
            Selection::Obsolete { data } => Selection::Obsolete { data: data - &gone.iter().map(ToString::to_string).collect::<BTreeSet<_>>() },
            Selection::Workloads => Selection::Workloads,
        };
        match seen.filter(|held| held.basis == basis) {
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
        let (execution, ended) = execute(run, graph, BTreeMap::new(), claim, false, pending(), async |step| removing.perform(step).await).await;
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

impl fmt::Display for Selection {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Obsolete { data } => data.iter().try_for_each(|named| write!(out, " --delete {}", Quoter::new().allow_nul(true).quote(named).map_err(|_| fmt::Error)?)),
            Self::Workloads => out.write_str(" --workloads"),
        }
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
