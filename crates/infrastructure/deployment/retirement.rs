use core::{fmt, mem, num::NonZero};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use futures::future::join_all;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, Segment};
use zirbana::{names::Name, project::Document};
use zirbana_compute::machines::Lifecycle;
use zirbana_provisioning::execution::{Execution, Step, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Graph, waiting};
use zirbana_provisioning::outputs::Outputs;
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Scope, StateFailure};

use self::clusters::ProgramRemoval;
use self::report::{Allocation, Effect, Outcome, ProviderImpact, Reason, Settlement, Target};
use self::selection::{Discovery, Inputs};
use self::workloads::{ContainerRemoval, Runtime};
use crate::changes::execution::{Executed, Executor};
use crate::changes::{self, change};
use crate::continuity::server_copies;
use crate::definition::disclosure::Kept;
use crate::errors::failure::Suggestion;
use crate::errors::{ErrorReport, Recovery, refused};
use crate::grants::{Grants, borrowers};
use crate::host::{Host, Run};
use crate::machines::configuration;
use crate::machines::connections::Connections;
use crate::machines::filesystems::exports;
use crate::plan::notes::Note;
use crate::state::volumes::{VolumeEntry, Volumes};
use crate::state::work::meshes::MeshConfiguration;
use crate::state::work::{Disclosed, Infrastructure, Work};
use crate::state::{Basis, Claim, Snapshot, claimed, environment_address, is_released};
use crate::{DeploymentError, FailureClass, SuggestedCall, SuggestedRemoval};

// --- [MODULES] -------------------------------------------------------------------------

mod clusters;
mod hosts;
mod objects;
pub(crate) mod removal;
pub mod report;
pub(crate) mod selection;
pub(crate) mod services;
mod volumes;
mod workloads;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Selection {
    Obsolete { data: BTreeSet<Address> },
    Workloads,
}

impl Selection {
    const fn is_whole(&self) -> bool { matches!(self, Self::Workloads) }

    fn suggested(&self, environment: &Name) -> SuggestedRemoval {
        let delete = match self {
            Self::Obsolete { data } => data.clone(),
            Self::Workloads => BTreeSet::new(),
        };
        SuggestedRemoval { environment: environment.clone(), workloads: self.is_whole(), delete, place: None }
    }
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Retirement {
    backend: Name,
    pub(crate) environment: Name,
    selection: Selection,
    basis: Basis,
    engines: BTreeMap<Name, String>,
    #[serde(skip)]
    pub(crate) graph: Kept<Vec<Change<Infrastructure>>>,
    #[serde(skip_deserializing)]
    pub changes: Option<Graph<Disclosed>>,
    pub withdrawals: BTreeMap<Address, BTreeSet<EnvironmentAddress>>,
    pub yielding: BTreeMap<Address, BTreeSet<EnvironmentAddress>>,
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
    Stale { environment: Name, difference: Difference, selection: Selection },
    #[error("{0}")]
    Refused(Cow<'static, str>),
}

#[derive(Debug, derive_more::Display)]
pub enum Difference {
    #[display("Docker engine changed from {expected} to {actual}")]
    Engine { expected: String, actual: String },
    #[display("the Docker volume identity changed for {}. Plan the removal again", _0.iter().format(", "))]
    Volume(BTreeSet<String>),
    #[display("the observed dependencies or ownership changed")]
    Observed,
    #[display("{_0} changed after the removal was planned")]
    Recorded(Box<Address>),
}

impl RemovalError {
    pub(crate) fn refused(reason: impl Into<Cow<'static, str>>) -> Self { Self::Refused(reason.into()) }
}

impl From<RemovalError> for DeploymentError {
    fn from(error: RemovalError) -> Self {
        let (class, next) = match &error {
            RemovalError::Deploying(_) => (FailureClass::Refused, Some(Suggestion::Here(SuggestedCall::StateInspect))),
            RemovalError::Stale { environment, selection, .. } => (FailureClass::Retry, Some(SuggestedCall::Destroy(selection.suggested(environment)).into())),
            RemovalError::Refused(_) => (FailureClass::Refused, None),
        };
        Self::raised(Recovery { class, next, .. }, error)
    }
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
    Cluster,
    Networks,
    Timer,
    Route,
    Zone,
    Machine,
    Hosted,
    Object,
    Order,
}

struct Removing<'run> {
    plan: &'run Retirement,
    inputs: &'run Inputs<'run>,
    connections: &'run Connections<'run>,
    claim: &'run Claim,
    machines: &'run BTreeMap<Name, Runtime>,
    found: BTreeMap<&'run Target, &'run Effect>,
    is_blocked: bool,
    bound: NonZero<usize>,
    settled: Mutex<BTreeMap<Target, Settlement>>,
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
            [Segment::Machine(_) | Segment::Cluster(_), Segment::Release] => Self::Workloads,
            [Segment::Cluster(_)] => Self::Cluster,
            [Segment::Machine(_), Segment::Services] => Self::Services,
            [Segment::Machine(_), Segment::Runtime] => Self::Networks,
            [Segment::Machine(_), Segment::Daemons] => Self::Daemons,
            [Segment::Machine(_), ..] => Self::Timer,
            [Segment::Instance(_)] => Self::Server,
            [Segment::Instance(_), ..] => Self::Hosted,
            [Segment::Container(_) | Segment::Volume(_)] | [Segment::App(_), Segment::Process(_), ..] => Self::Storage,
            [Segment::Route(_)] | [Segment::Route(_), Segment::Certificate] => Self::Route,
            [Segment::Zone(_), ..] | [Segment::Ingress, Segment::Certificate] => Self::Zone,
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
            Self::Cluster => (&[Self::Workloads, Self::Storage], &[Self::Route]),
            Self::Networks => (&[], &[Self::Workloads, Self::Daemons, Self::Services]),
            Self::Timer => (&[Self::Workloads, Self::Daemons, Self::Services], &[]),
            Self::Machine => (&[Self::Workloads, Self::Daemons, Self::Services, Self::Server, Self::Storage, Self::Cluster, Self::Route], &[Self::Networks]),
            Self::Hosted => (&[Self::Workloads, Self::Daemons, Self::Services, Self::Server], &[]),
            Self::Zone => (&[Self::Route], &[]),
            Self::Object => (&[Self::Machine, Self::Storage], &[]),
        }
    }

    const fn is_recorded(self) -> bool { matches!(self, Self::Share | Self::Route | Self::Zone | Self::Machine | Self::Hosted | Self::Object | Self::Storage | Self::Cluster | Self::Order) }
}

fn changed(target: &Target, effect: &Effect) -> Address {
    match (target, effect) {
        (Target::Resource(address), _) => address.clone(),
        (Target::Container { machine, .. }, Effect::Container(removal)) => removal.step(machine.name()),
        (Target::Container { machine, .. } | Target::Volume { machine, .. }, _) => changes::machine_address(machine.name(), Some(Segment::Release)),
        (Target::Network { machine, .. }, _) => changes::machine_address(machine.name(), Some(Segment::Runtime)),
        (Target::Program { cluster, .. }, _) => Address::from(cluster).child(Segment::Release),
    }
}

fn ordered(inputs: &Inputs<'_>, steps: &BTreeSet<Address>, actions: &[(Target, Effect)]) -> Result<Graph<Infrastructure>, DeploymentError> {
    let state = &inputs.state;
    let orders = actions
        .iter()
        .filter_map(|(target, effect)| match (target, effect) {
            (Target::Resource(address), Effect::Order { .. }) => Some(address),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let servers = steps.iter().filter(|step| step.kind() != Kind::Order).filter_map(|step| Some((step, inputs.server(state, step)?.address))).collect::<BTreeMap<_, _>>();
    let roles = steps.iter().chain(servers.values()).map(|step| (Role::of(step, servers.contains_key(step)), step)).collect::<BTreeSet<_>>();
    let playing = |chosen: &[Role]| roles.iter().filter(|(role, _)| chosen.contains(role)).map(|&(_, step)| step.clone()).collect::<BTreeSet<_>>();
    let changes = roles.iter().map(|&(role, step)| {
        let request = inputs.named.retire_machines.iter().find(|request| Address::from(&request.machine) == *step);
        let (needs, after) = objects::key(step).map_or(role, |(owner, _)| Role::of(&owner, false)).waits();
        let recorded = role.is_recorded() && (role != Role::Machine || request.is_some());
        let work = request.cloned().map_or(Work::None, Work::Retirement);
        let removal = change(state, step.clone(), if role == Role::Server { Action::Run } else { Action::Remove }, work);
        let prior = orders.iter().copied().filter(|order| {
            *order != step && (step.contains(order) || objects::key(order).and_then(|(owner, id)| objects::failed(state, &owner, id)).is_some_and(|pending| pending.dependencies.contains(step)))
        });
        let behind = inputs.behind(step).map(|machine| Address::from(&machine.id)).filter(|machine| steps.contains(machine));
        Change {
            dependencies: playing(needs).into_iter().chain(prior.cloned()).chain(behind).map(|address| (address, BTreeSet::new())).collect(),
            after: playing(after).into_iter().chain(exports::earlier(state, step).into_iter().filter(|machine| role == Role::Machine && steps.contains(machine))).collect(),
            part_of: servers.get(step).cloned(),
            basis: removal.basis.filter(|_| recorded),
            recorded,
            action: if step.kind() == Kind::Certificate { Action::Remove } else { removal.action },
            supersedes: removal.supersedes || step.kind() == Kind::Certificate,
            within: removal.within.filter(|_| recorded || matches!(role, Role::Server | Role::Machine)),
            ..removal
        }
    });
    linked(inputs, state, changes.collect())
}

fn linked(inputs: &Inputs<'_>, state: &Snapshot, changes: Vec<Change<Infrastructure>>) -> Result<Graph<Infrastructure>, DeploymentError> {
    let removed = changes.iter().filter(|change| change.action != Action::Run).map(|change| change.address.clone()).collect::<BTreeSet<_>>();
    let judged = state.records.iter().filter(|(address, _)| removed.contains(*address)).map(|(address, record)| {
        let mut record = record.clone().map(|mut request| {
            request.dependencies.retain(|dependency| request.action != Action::Remove && !(address.kind() == Kind::Disk && dependency.kind() == Kind::Machine));
            request
        });
        record.abandoned.clear();
        record.protect(inputs.protection(state, address).is_some());
        (address, record)
    });
    let judged = judged.collect::<BTreeMap<_, _>>();
    Ok(Graph::new(changes, judged.iter().map(|(address, record)| (*address, record)))?)
}

// --- [REVIEW]

pub async fn plan(run: &Run, document: &Document, environment: &Name, host: &Host, selection: Selection) -> Result<Retirement, DeploymentError> {
    let inputs = Inputs::read(run, document, environment, host, &selection).await?;
    let selection = inputs.selected(selection);
    let Discovery { machines, actions, outcomes } = run.observing(async || inputs.discover(&inputs.state, &selection, run.parallel).await).await?;
    let emptied = machines.keys().filter(|_| selection.is_whole());
    let emptied = emptied.flat_map(|machine| [Segment::Ingress, Segment::Release].map(|part| changes::machine_address(machine, Some(part))));
    let left = machines.keys().filter(|machine| inputs.former.contains(*machine)).map(|machine| changes::machine_address(machine, Some(Segment::Release)));
    let steps = actions.iter().map(|(target, effect)| changed(target, effect)).chain(emptied).chain(left).collect::<BTreeSet<_>>();
    let graph = ordered(&inputs, &steps, &actions)?;
    let changes = Some(Disclosed::graph(graph.clone()));
    let ends = |object: &Address| actions.iter().any(|(_, effect)| matches!(effect, Effect::Container(ContainerRemoval { owner: Some(owner), .. }) if owner == object));
    let planned = Retirement {
        backend: document.backend.clone(),
        environment: environment.clone(),
        selection,
        basis: Basis::of(&inputs.state, Scope::default())?,
        engines: machines.iter().map(|(machine, runtime)| (machine.clone(), runtime.engine.clone())).collect(),
        graph: Kept(graph.into_iter().collect()),
        changes,
        withdrawals: withdrawals(&inputs.state, &actions),
        yielding: inputs.yielding.iter().filter(|(object, _)| ends(object)).map(|(object, users)| (object.clone(), users.clone())).collect(),
        actions,
        outcomes,
        seen: Kept(Mutex::new(Some(Seen { basis: Fingerprint::of(&(document, &inputs.state))?, machines }))),
    };
    let scope = planned.scope(&inputs);
    planned.require_settled(&inputs.state, &scope)?;
    Ok(Retirement { basis: planned.observed(&inputs.state, scope)?, ..planned })
}

fn withdrawals(state: &Snapshot, actions: &[(Target, Effect)]) -> BTreeMap<Address, BTreeSet<EnvironmentAddress>> {
    let removed = actions.iter().filter_map(|(target, effect)| match (target, effect) {
        (Target::Resource(address), Effect::Storage { data, .. }) => Some((address, Some(data))),
        (Target::Resource(address), _) if address.kind() != Kind::Order => Some((address, None)),
        _ => None,
    });
    let leaving = state.grants.iter().filter(|(object, _)| removed.clone().any(|(owner, data)| owner.contains(object) || data.into_iter().flatten().any(|share| share.contains(object))));
    leaving.map(|(object, grant)| (object.clone(), grant.leases().map(|(consumer, ..)| consumer.clone()).collect())).collect()
}

impl Retirement {
    #[must_use]
    pub fn is_partial(&self) -> bool { self.outcomes.iter().any(Outcome::is_unresolved) }

    fn stale(&self, difference: Difference) -> RemovalError { RemovalError::Stale { environment: self.environment.clone(), difference, selection: self.selection.clone() } }

    fn gives_up(&self) -> bool { !self.actions.is_empty() && self.actions.iter().all(|(_, effect)| matches!(effect, Effect::Abandoned(_))) }

    fn scope(&self, Inputs { state, kept, .. }: &Inputs<'_>) -> Scope {
        let touched = self.actions.iter().map(|(target, effect)| match effect {
            Effect::Container(ContainerRemoval { owner: Some(owner), .. }) | Effect::Program(ProgramRemoval { owner: Some(owner), .. }) => claimed(owner),
            Effect::Order { .. } if let Some((owner, _)) = objects::key(&changed(target, effect)) => claimed(&owner),
            _ => claimed(&changed(target, effect)),
        });
        let emptied = self.actions.iter().filter_map(|(target, _)| match target {
            Target::Resource(address) if address.kind() == Kind::Machine => address.root().try_as_machine_ref(),
            _ => None,
        });
        let left = emptied.clone().flat_map(|machine| state.volumes.on(machine)).map(|volume| claimed(&volume.owner()));
        let left = left.chain(emptied.clone().flat_map(|machine| state.files_on(machine)).map(claimed));
        let storage = self.actions.iter().filter_map(|(_, effect)| match effect {
            Effect::Storage { deleted, forgotten, data, .. } => Some((deleted, forgotten, data)),
            _ => None,
        });
        let servers = self.graph.0.iter().filter_map(|change| change.part_of.as_ref());
        let services = servers.clone().filter_map(|address| state.services.server(address)).flat_map(|(name, _)| state.service_volumes(name)).collect_vec();
        let selected = storage.clone().flat_map(|(deleted, forgotten, _)| deleted.values().chain([forgotten])).flat_map(Volumes::iter);
        let machines = storage.clone().flat_map(|(deleted, ..)| deleted.keys()).chain(services.iter().copied().flat_map(VolumeEntry::machines)).map(|on| changes::machine_address(on, None));
        let mounts = selected.chain(services.iter().copied()).flat_map(|volume| core::iter::once(volume.owner()).chain(volume.filesystem())).chain(machines);
        let affected = storage.flat_map(|(.., data)| data.iter().map(claimed));
        let released = state.records.keys().filter(|address| is_released(address)).map(claimed).chain(state.releases.unfinished().map(|(holder, _)| holder.clone())).chain([environment_address()]);
        let withdrawn = self.actions.iter().filter_map(|(target, _)| if let [Segment::Route(host)] = target.resource()?.segments() { state.name(host) } else { None });
        let moving = withdrawn.map(|known| known.declared.id()).filter(|zone| state.zone_move(zone).is_some()).map(|zone| Address::from(zone).operation());
        let operating = touched.clone().map(|address| address.operation()).chain(moving).chain(self.selection.is_whole().then(|| Segment::Operation.into()));
        let clusters = self.actions.iter().filter_map(|(target, _)| if let Target::Program { cluster, .. } = target { Some(Address::from(cluster)) } else { None });
        let forgotten = self.actions.iter().filter_map(|(target, _)| Id::<{ Kind::Cluster }>::try_from(target.resource()?).ok());
        let clustered = forgotten.flat_map(|cluster| state.recorded_in(&cluster)).flat_map(|held| [claimed(&held), held.operation()]);
        let memberships = emptied.flat_map(|machine| state.membership_requests().filter(move |(member, ..)| *member == machine));
        let meshes = memberships.map(|(_, mesh, _)| Address::from(Segment::Mesh(mesh)));
        let deserted = state.left_meshes(None).filter(|_| self.selection.is_whole()).map(|(mesh, _)| Address::from(Segment::Mesh(mesh)));
        let written = touched
            .chain(clusters)
            .chain(clustered)
            .chain(kept.yielding.keys().cloned())
            .chain(left)
            .chain(meshes)
            .chain(deserted)
            .chain(servers.cloned())
            .chain(affected)
            .chain(self.basis.parts.keys().cloned())
            .chain(operating);
        Scope::write(written.chain(released.filter(|_| self.selection.is_whole()))).reading(mounts.chain([environment_address(), Segment::Backup.into()])).reading(self.basis.moves.values())
    }

    fn observed(&self, state: &Snapshot, scope: Scope) -> Result<Basis, StateFailure> { Basis::of(&objects::without(state, &self.actions), scope) }

    fn gone(&self, inputs: &Inputs<'_>, state: &Snapshot) -> BTreeSet<&Address> {
        let is_gone = |address: &Address| {
            if objects::key(address).is_some() {
                return objects::was_removed(state, address);
            }
            let is_named = matches!(address.segments(), [Segment::Route(host)] if state.names().any(|(named, _)| named == host));
            let is_vacant = state.record(address).is_none_or(|record| record.is_vacant() || record.removed().is_some());
            is_vacant && !is_named && inputs.server(state, address).is_none() && state.volumes.selected(address).next().is_none()
        };
        let has_left = |change: &Change<Infrastructure>| match change.address.segments() {
            [Segment::Machine(name), ..] => !change.recorded && inputs.has_left(name) && !state.hosts.contains_key(name),
            _ => false,
        };
        self.graph.0.iter().filter(|change| has_left(change) || change.recorded && is_gone(&change.address)).map(|change| &change.address).collect()
    }

    fn require_settled(&self, state: &Snapshot, scope: &Scope) -> Result<(), RemovalError> {
        state.releases.unsettled(scope).filter(|_| !(self.selection.is_whole() || self.gives_up())).map_or(Ok(()), |pending| Err(RemovalError::Deploying(pending.revision)))
    }

    fn require_reviewed(&self, state: &Snapshot, scope: &Scope, gone: &BTreeSet<&Address>) -> Result<(), DeploymentError> {
        let is_begun = |change: &Change<Infrastructure>| {
            let latest = state.record(&change.address).and_then(|record| record.latest.as_ref());
            latest.is_some_and(|request| request.action == Action::Remove && request.basis == change.basis)
        };
        let ours = self.graph.0.iter().filter(|change| gone.contains(&change.address) || change.recorded && is_begun(change)).collect::<Vec<_>>();
        let current = self.observed(state, scope.clone())?;
        let has_emptied = ours.iter().any(|change| change.address.kind() == Kind::Machine);
        let is_ours = |part: &Address| {
            let is_forgotten = self.selection.is_whole() && is_released(part) && state.record(part).is_none();
            let is_left = has_emptied && !current.parts.contains_key(part);
            is_forgotten || is_left || ours.iter().any(|change| [Some(&change.address), change.part_of.as_ref()].into_iter().flatten().any(|above| above.contains(part)))
        };
        let changed = state.unreviewed_move(&self.basis.moves).or_else(|| self.basis.changed(&current).find(|part| !is_ours(part)));
        changed.map_or(Ok(()), |part| Err(self.stale(Difference::Recorded(Box::new(part.clone()))).into()))
    }

    fn require_unchanged(&self, Discovery { machines, actions, .. }: &Discovery) -> Result<(), RemovalError> {
        let found = actions.iter().map(|(target, effect)| (target, effect)).collect::<BTreeMap<_, _>>();
        machines.iter().filter_map(|(machine, runtime)| Some((self.engines.get(machine)?, runtime))).try_for_each(|(reviewed, runtime)| self.require_engine(reviewed, runtime))?;
        self.actions.iter().filter_map(|(target, reviewed)| Some((reviewed, *found.get(target)?))).try_for_each(|(reviewed, found)| self.require_confirmed(reviewed, found))
    }

    fn require_engine(&self, reviewed: &str, runtime: &Runtime) -> Result<(), RemovalError> {
        (runtime.engine == reviewed).ok_or_else(|| self.stale(Difference::Engine { expected: reviewed.to_owned(), actual: runtime.engine.clone() }))
    }

    fn require_confirmed(&self, reviewed: &Effect, found: &Effect) -> Result<(), RemovalError> {
        reviewed.is_confirmed(found).ok_or_else(|| match (reviewed, found) {
            (Effect::Storage { identities, .. }, Effect::Storage { identities: current, .. }) if !current.is_subset(identities) => {
                let names = current.difference(identities).map(|(name, _)| name.clone()).collect();
                self.stale(Difference::Volume(names))
            }
            _ => self.stale(Difference::Observed),
        })
    }
}

// --- [REMOVAL]

impl Retirement {
    pub async fn apply(&self, run: &Run, document: &Document, host: &Host) -> Result<Applied, DeploymentError> {
        (document.backend == self.backend).ok_or_else(|| RemovalError::refused(format!("this retirement plan belongs to backend {}, current backend is {}", self.backend, document.backend)))?;
        server_copies::settle(run, document, &self.environment, host).await?;
        let inputs = Inputs::read(run, document, &self.environment, host, &self.selection).await?;
        let scope = self.scope(&inputs);
        let removing = inputs.operator.reviewed(run, scope.clone(), format!("destroy {}", self.environment), async |review| {
            let state = review.state();
            let gone = self.gone(&inputs, &state);
            self.require_reviewed(&state, &scope, &gone)?;
            self.require_settled(&state, &scope)?;
            let replaced = state.replaced().map(|machine| {
                refused(
                    &machine,
                    format!("gets a new server, which is paid for already. Give that back with `zirbana machine return {} {machine}`, or let the replacement end first", self.environment),
                )
            });
            DeploymentError::all(replaced)?;
            let offers = withdrawals(&state, &self.actions);
            offers.iter().all(|(object, users)| self.withdrawals.get(object).is_some_and(|known| users.is_subset(known))).ok_or_else(|| self.stale(Difference::Observed))?;
            let graph = self.remaining(&inputs, &state, &gone)?;
            let discovery = run.observing(async || self.discovery(run, &inputs, &state, &gone).await).await?;
            self.require_unchanged(&discovery)?;
            if state.renaming() {
                let remaining = self.actions.iter().filter(|(target, effect)| !gone.contains(&changed(target, effect))).count();
                let is_whole = remaining == discovery.actions.len() && discovery.machines.keys().all(|machine| self.engines.contains_key(machine));
                (is_whole && !discovery.outcomes.iter().any(Outcome::is_unresolved)).ok_or_else(|| self.stale(Difference::Observed))?;
            }
            let claim = review.accept().await?;
            let retiring = async || Box::pin(self.execute(run, &inputs, discovery, graph, claim)).await;
            match self.selection {
                Selection::Workloads => Box::pin(crate::application::workloads::retire(run, &inputs.operator, &state, |address| inputs.protection(&state, address).is_some(), retiring)).await,
                Selection::Obsolete { .. } => retiring().await,
            }
        });
        removing.await
    }

    fn remaining(&self, inputs: &Inputs<'_>, state: &Snapshot, gone: &BTreeSet<&Address>) -> Result<Graph<Infrastructure>, DeploymentError> {
        let left = self.graph.0.iter().filter(|change| !gone.contains(&change.address)).map(|change| Change {
            dependencies: change.dependencies.iter().filter(|(address, _)| !gone.contains(*address)).map(|(address, names)| (address.clone(), names.clone())).collect(),
            after: change.after.iter().filter(|needed| !gone.contains(*needed)).cloned().collect(),
            ..change.clone()
        });
        linked(inputs, state, left.collect())
    }

    async fn discovery(&self, run: &Run, inputs: &Inputs<'_>, state: &Snapshot, gone: &BTreeSet<&Address>) -> Result<Discovery, DeploymentError> {
        let (seen, basis) = (self.seen.0.lock().take(), Fingerprint::of(&(inputs.operator.document, state))?);
        let selection = match &self.selection {
            Selection::Obsolete { data } => Selection::Obsolete { data: data.iter().filter(|address| !gone.contains(address)).cloned().collect() },
            Selection::Workloads => Selection::Workloads,
        };
        match seen.filter(|held| held.basis == basis && !state.renaming()) {
            Some(Seen { machines, .. }) => Ok(Discovery { machines, actions: self.actions.clone(), outcomes: self.outcomes.clone() }),
            None => inputs.discover(state, &selection, run.parallel).await,
        }
    }

    async fn execute(&self, run: &Run, inputs: &Inputs<'_>, Discovery { machines, actions, mut outcomes }: Discovery, graph: Graph<Infrastructure>, claim: &Claim) -> Result<Applied, DeploymentError> {
        let operator = &inputs.operator;
        let is_leaving = |object: &Address| self.withdrawals.keys().any(|above| above.contains(object));
        if !self.withdrawals.is_empty() {
            let grants = Grants::read(operator, Some(&claim.state())).await;
            let remaining = grants.standing(inputs.named, &claim.state(), claim.scope().clone()).without(is_leaving);
            DeploymentError::all(grants.settle((run, operator, inputs.named, claim), &remaining, false).await)?;
            let used = borrowers(&claim.state().grants).into_iter().find(|(object, _)| is_leaving(object));
            used.map_or(Ok(()), |(object, users)| Err(RemovalError::refused(Reason::Granted { object: Box::new(object), users }.to_string())))?;
            DeploymentError::all(grants.settle((run, operator, inputs.named, claim), &remaining, true).await)?;
        }
        let connections = inputs.operator.connections(&inputs.recorded);
        let machines = machines.into_iter().map(|(name, runtime)| (name, runtime.fenced(claim))).collect::<BTreeMap<_, _>>();
        let (reviewed, retiring) = (self.actions.iter().map(|(target, _)| target).collect::<BTreeSet<_>>(), inputs.retiring());
        outcomes.extend(actions.iter().filter(|(target, _)| !reviewed.contains(target)).map(|(target, _)| Outcome::unavailable(target.clone(), self.stale(Difference::Observed))));
        let removing = Removing {
            plan: self,
            inputs,
            connections: &connections,
            claim,
            machines: &machines,
            found: actions.iter().map(|(target, effect)| (target, effect)).collect(),
            is_blocked: outcomes.iter().any(|outcome| outcome.blocks_provider(&retiring)),
            bound: run.parallel,
            settled: Mutex::default(),
        };
        let executed = Executor { run, claim, .. }.execute(graph, async |step| removing.perform(step).await).await;
        let mut applied = removing.report(outcomes, executed);
        let is_finished = self.selection.is_whole() && !applied.is_partial();
        let left = claim.state();
        let concluding = claim.update(|draft| {
            if is_finished {
                draft.abandon_release();
                draft.records.retain(|address, _| !is_released(address) || inputs.protection(&left, address).is_some());
                draft.forget_operations();
            }
            draft.waiting.retain(|app, _| !claim.writes(app) || !is_finished && inputs.declares(app));
            draft.keep(&inputs.kept, |owner| claim.writes(owner));
            draft.forget_replicas(|address| claim.writes(address));
            draft.forget_names(|address| claim.writes(address));
            draft.forget_drained(|address| claim.writes(address));
            Ok::<_, StateFailure>(())
        });
        applied.failures.extend(concluding.await.err().map(DeploymentError::from));
        applied.failures.extend(claim.forget_writers().await.err());
        applied.failures.extend(removing.close_former_ports().await);
        applied.failures.extend(removing.close_deserted_meshes().await);
        let grants = Grants::read(operator, Some(&claim.state())).await;
        let remaining = grants.standing(inputs.named, &claim.state(), claim.scope().clone()).without(is_leaving);
        applied.failures.extend(grants.settle((run, operator, inputs.named, claim), &remaining, true).await);
        Ok(applied)
    }
}

// --- [STEPS]

impl Removing<'_> {
    async fn close_former_ports(&self) -> Vec<DeploymentError> {
        let Self { inputs: Inputs { operator, recorded, .. }, connections, claim, .. } = *self;
        let state = claim.state();
        let hosts = recorded.machines.iter().filter(|machine| state.hosts.contains_key(&machine.id) && state.availability(machine).retains_work()).collect_vec();
        let former = state.firewalls.keys().filter(|process| claim.writes(&process.operation()) && !state.replicas.contains_key(*process));
        let closing = former.flat_map(|process| state.installed_rules(process).filter_map(|(on, _)| Some((process, *hosts.iter().find(|machine| machine.id == *on)?))).collect_vec());
        let closed = closing.map(async |(process, machine)| configuration::withdraw_copies(claim, &operator.project, process, (machine, &connections.client(machine, &state).await?)).await);
        join_all(closed).await.into_iter().filter_map(Result::err).collect()
    }

    async fn close_deserted_meshes(&self) -> Vec<DeploymentError> {
        let Self { inputs: Inputs { operator, .. }, claim, .. } = *self;
        let state = claim.state();
        let joined = state.membership_requests().map(|(_, mesh, _)| mesh).collect::<BTreeSet<_>>();
        let deserted = state.left_meshes(None).filter(|(mesh, _)| !joined.contains(mesh)).map(|(mesh, configuration)| (mesh, Address::from(Segment::Mesh(mesh)), configuration));
        let closed = deserted.filter(|(_, address, _)| claim.writes(address)).map(async |(mesh, address, configuration)| {
            if let MeshConfiguration::Account(declared) = configuration {
                let account = operator.supplier_accounts().await?.mesh(declared).await?;
                claim.admit().await?;
                account.admit((mesh, &state), declared, &BTreeMap::new()).await?;
            }
            let forgetting = claim.update(|draft| {
                drop(draft.records.remove(&address));
                Ok::<_, StateFailure>(())
            });
            Ok::<_, DeploymentError>(forgetting.await?)
        });
        join_all(closed).await.into_iter().filter_map(Result::err).collect()
    }

    async fn perform(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = &step.change.address;
        let is_former = matches!(address.segments(), [Segment::Machine(name), ..] if self.inputs.former.contains(name)) && address.kind() != Kind::Order;
        if is_former {
            self.expired(step).await?;
        }
        let performed = match Role::of(address, step.change.part_of.is_some()) {
            Role::Gateway => self.close(address).await,
            Role::Workloads if matches!(address.root(), Segment::Cluster(_)) => Box::pin(self.end_programs(step)).await,
            Role::Workloads | Role::Services | Role::Networks => Box::pin(self.discard(step)).await,
            Role::Storage => Box::pin(self.storage(step)).await,
            Role::Daemons | Role::Timer => self.stop(step).await,
            Role::Server => Box::pin(self.clear(step)).await,
            Role::Machine if !step.change.recorded => Box::pin(self.empty(step)).await,
            Role::Share => Err(RemovalError::refused("its server still holds what nobody named").into()),
            Role::Order => Box::pin(self.order(step)).await,
            Role::Route | Role::Zone | Role::Machine | Role::Cluster | Role::Hosted | Role::Object => return Box::pin(self.supply(step)).await,
        };
        performed.map(|()| Outputs::default())
    }

    fn actions(&self, step: &Address) -> impl Iterator<Item = (&Target, &Effect)> {
        self.plan.actions.iter().filter(move |(target, effect)| changed(target, effect) == *step).map(|(target, effect)| (target, effect))
    }

    fn confirmed(&self, target: &Target, reviewed: &Effect) -> Result<&Effect, RemovalError> {
        let found = self.found.get(target).copied().ok_or_else(|| self.plan.stale(Difference::Observed))?;
        self.plan.require_confirmed(reviewed, found).map(|()| found)
    }

    fn reviewed(&self, step: &Address) -> Result<&Effect, RemovalError> {
        let (target, effect) = self.actions(step).next().ok_or_else(|| self.plan.stale(Difference::Observed))?;
        self.confirmed(target, effect)
    }

    fn runtime(&self, step: &Address) -> Result<&Runtime, RemovalError> {
        let (runtime, reviewed) = step.root().try_as_machine_ref().and_then(|name| self.machines.get(name).zip(self.plan.engines.get(name))).ok_or_else(|| self.plan.stale(Difference::Observed))?;
        self.plan.require_engine(reviewed, runtime).map(|()| runtime)
    }

    fn report(&self, outcomes: Vec<Outcome>, Executed { execution, ended }: Executed) -> Applied {
        let (Execution { completed, unfinished }, mut settled) = (execution, mem::take(&mut *self.settled.lock()));
        let unsettled = |target: &Target, step: &Address| match unfinished.get(step) {
            Some(Unfinished::Pending(failure) | Unfinished::Failed(failure)) => Settlement::unavailable(failure),
            Some(Unfinished::Withheld(needs)) if needs.is_empty() => Settlement::Unavailable("the run ended before it was done".to_owned()),
            Some(Unfinished::Withheld(needs)) => Settlement::Unavailable(waiting(needs).to_string()),
            None if matches!(self.found.get(target), Some(Effect::Abandoned(_))) => Settlement::Forgotten,
            None if matches!(self.found.get(target), Some(Effect::Cluster(removal)) if removal.is_forgotten()) => Settlement::Forgotten,
            None if completed.contains_key(step) => match self.found.get(target) {
                Some(Effect::Host(_)) => Settlement::Emptied,
                Some(Effect::Object(None) | Effect::Order { found: None, .. }) => Settlement::Absent,
                Some(Effect::Order { is_adopted: true, .. }) => Settlement::Released,
                Some(Effect::Storage { deleted, .. }) if deleted.is_empty() => Settlement::Forgotten,
                Some(
                    Effect::Machine(ProviderImpact { allocation: Some(Allocation { lifecycle: Lifecycle::Prepaid, .. }), .. })
                    | Effect::Order { machine: Some(ProviderImpact { allocation: Some(Allocation { lifecycle: Lifecycle::Prepaid, .. }), .. }), .. },
                ) => Settlement::Kept(Reason::Stated("its renewal is off, so it runs until its paid term ends. Its record is gone".to_owned())),
                _ => Settlement::Removed,
            },
            None => Settlement::Absent,
        };
        let planned = self.plan.actions.iter().map(|(target, effect)| {
            let settlement = settled.remove(target).unwrap_or_else(|| unsettled(target, &changed(target, effect)));
            Outcome { target: target.clone(), settlement }
        });
        let planned = planned.collect::<Vec<_>>();
        let beside = settled.into_iter().map(|(target, settlement)| Outcome { target, settlement });
        let failures = unfinished.into_iter().filter_map(|(address, unfinished)| match unfinished {
            Unfinished::Pending(failure) | Unfinished::Failed(failure) => Some(failure.at(address)),
            Unfinished::Withheld(_) => None,
        });
        Applied { outcomes: outcomes.into_iter().chain(planned).chain(beside).collect(), failures: failures.chain(ended).collect() }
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
        self.withdrawals.iter().try_for_each(|(object, users)| writeln!(out, "  Withdraw the offer of {object} to {}", users.iter().format(", ")))?;
        self.yielding.iter().try_for_each(|(object, users)| writeln!(out, "  {}", Note::YieldingUse { object: object.clone(), users: users.clone() }))?;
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
