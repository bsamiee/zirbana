use core::{fmt, iter, mem};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use futures::future::join_all;
use itertools::{Itertools, chain};
use serde::{Deserialize, Serialize};
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, Segment};
use zirbana_provisioning::execution::{Execution, Step, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Graph, waiting};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_provisioning::resources::Resources;
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Scope, StateFailure};

use self::report::{Effect, Outcome, Reason, Removals, Settlement, Target};
use self::selection::{Discovery, Inputs, Survey};
use self::workloads::Runtime;
use crate::changes::execution::{Executed, Executor};
use crate::definition::disclosure::Kept;
use crate::errors::failure::Suggestion;
use crate::errors::{Recovery, refused};
use crate::grants::borrowers;
use crate::machines::configuration::Rules;
use crate::operator::{Claimed, Operator};
use crate::plan::notes::Note;
use crate::state::volumes::{VolumeEntry, Volumes};
use crate::state::work::meshes::MeshConfiguration;
use crate::state::work::steps::StepKind;
use crate::state::work::{Disclosed, Infrastructure, Work};
use crate::state::{Basis, Snapshot, claimed, environment_address, is_released};
use crate::{DeploymentError, FailureClass, SuggestedCall, SuggestedRemoval};

// --- [MODULES] -------------------------------------------------------------------------

mod clusters;
mod hosts;
mod objects;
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
    const fn data(&self) -> Option<&BTreeSet<Address>> { if let Self::Obsolete { data } = self { Some(data) } else { None } }

    const fn is_whole(&self) -> bool { self.data().is_none() }

    fn suggested(&self, environment: &Name) -> SuggestedRemoval {
        SuggestedRemoval { environment: environment.clone(), workloads: self.is_whole(), delete: self.data().cloned().unwrap_or_default(), place: None }
    }
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(bound = "")]
#[schemars(rename = "Retirement", bound = "Graph<R>: schemars::JsonSchema")]
pub struct Retirement<R: Resources = Infrastructure> {
    backend: Name,
    pub(crate) environment: Name,
    selection: Selection,
    basis: Basis,
    engines: BTreeMap<Name, String>,
    pub changes: Graph<R>,
    pub withdrawals: BTreeMap<Address, BTreeSet<EnvironmentAddress>>,
    pub yielding: BTreeMap<Address, BTreeSet<EnvironmentAddress>>,
    pub removals: Removals,
    pub outcomes: Vec<Outcome>,
    #[serde(skip)]
    observation: Kept<Mutex<Option<Observation>>>,
}

struct Observation {
    basis: Fingerprint,
    machines: BTreeMap<Name, Runtime>,
}

#[derive(Debug, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Applied {
    pub outcomes: Vec<Outcome>,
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
    Kept(Box<Reason>),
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

    fn in_use() -> Self { Self::refused("cannot retire a service while another workload could still be using it") }
}

impl From<RemovalError> for DeploymentError {
    fn from(error: RemovalError) -> Self {
        let (class, next) = match &error {
            RemovalError::Deploying(_) => (FailureClass::Refused, Some(Suggestion::Here(SuggestedCall::StateInspect))),
            RemovalError::Stale { environment, selection, .. } => (FailureClass::Retry, Some(SuggestedCall::Destroy(selection.suggested(environment)).into())),
            RemovalError::Kept(_) | RemovalError::Refused(_) => (FailureClass::Refused, None),
        };
        Self::raised(Recovery { class, next, .. }, error)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Phase {
    Traffic,
    Names,
    Zones,
    Programs,
    Contents,
    Services,
    Storage,
    Networks,
    Clusters,
    Machines,
    Objects,
}

impl Phase {
    fn of(step: &Address) -> Self {
        match (StepKind::of(step), step.root()) {
            (Some(StepKind::Proxy(_)), _) => Self::Traffic,
            (_, Segment::Route(_)) => Self::Names,
            (_, Segment::Zone(_) | Segment::Ingress) => Self::Zones,
            (Some(StepKind::MachineRelease(_) | StepKind::ClusterRelease(_) | StepKind::Daemons(_)), _) => Self::Programs,
            (Some(StepKind::Server(_)), _) => Self::Contents,
            (Some(StepKind::Services(_)), _) => Self::Services,
            (Some(StepKind::Runtime(_)), _) => Self::Networks,
            (Some(StepKind::Cluster(_)), _) => Self::Clusters,
            (Some(StepKind::Machine(_)), _) => Self::Machines,
            (_, Segment::App(_) | Segment::Container(_) | Segment::Instance(_) | Segment::Machine(_) | Segment::Volume(_)) => Self::Storage,
            _ => Self::Objects,
        }
    }

    const fn needs(self) -> &'static [Self] {
        match self {
            Self::Traffic | Self::Networks => &[],
            Self::Names | Self::Programs => &[Self::Traffic],
            Self::Zones => &[Self::Names],
            Self::Contents | Self::Services => &[Self::Programs],
            Self::Storage => &[Self::Programs, Self::Contents, Self::Services],
            Self::Clusters => &[Self::Programs, Self::Storage],
            Self::Machines => &[Self::Names, Self::Programs, Self::Contents, Self::Services, Self::Storage, Self::Clusters],
            Self::Objects => &[Self::Storage, Self::Machines],
        }
    }
}

struct Removing<'run> {
    plan: &'run Retirement,
    inputs: &'run Inputs<'run>,
    claimed: Claimed<'run>,
    machines: BTreeMap<Name, Runtime>,
    found: Removals,
    is_blocked: bool,
    settled: Mutex<BTreeMap<Target, Settlement>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ORDER]

impl Survey<'_> {
    fn ordered(&self, steps: &BTreeSet<Address>, removals: &Removals) -> Result<Graph<Infrastructure>, DeploymentError> {
        let servers = steps.iter().filter(|step| step.order().is_none()).filter_map(|step| Some((step.clone(), self.server(step)?.address))).collect::<BTreeMap<_, _>>();
        let phase = |step: &Address| {
            let subject = step.order().map_or_else(|| step.clone(), |(owner, _)| owner);
            if servers.contains_key(&subject) { Phase::Contents } else { Phase::of(&subject) }
        };
        let phases = grouped::<_, _, BTreeSet<_>>(steps.iter().chain(servers.values()).map(|step| (phase(step), [step])));
        let changes = phases.iter().flat_map(|(phase, leaving)| leaving.iter().map(move |step| (phase, *step))).map(|(phase, step)| {
            let needed = phase.needs().iter().filter_map(|earlier| phases.get(earlier)).flatten().map(|step| (*step).clone());
            let behind = self.behind(step).map(|machine| Address::from(&machine.id)).filter(|machine| steps.contains(machine));
            let earlier = phases.range(..phase).filter(|(earlier, _)| !phase.needs().contains(earlier)).flat_map(|(_, steps)| steps).map(|step| (*step).clone());
            let clients = self.state.earlier_clients(step).into_iter().filter(|machine| *phase == Phase::Machines && steps.contains(machine));
            let work = self.retiring.get(step).map_or(Work::None, |request| Work::Retirement((*request).clone()));
            let action = if matches!(StepKind::of(step), Some(StepKind::Server(_))) { Action::Run } else { Action::Remove };
            let is_certificate = step.kind() == Kind::Certificate;
            let removal = self.state.change(step.clone(), action, work);
            Change {
                dependencies: needed.chain(behind).map(|address| (address, BTreeSet::new())).collect(),
                after: earlier.chain(clients).collect(),
                part_of: servers.get(step).cloned(),
                recorded: removals.resources.get(step).is_some_and(|effect| effect.is_recorded(step)),
                action: if is_certificate { Action::Remove } else { removal.action },
                supersedes: removal.supersedes || is_certificate,
                ..removal
            }
        });
        self.linked(changes.collect())
    }

    fn linked(&self, changes: Vec<Change<Infrastructure>>) -> Result<Graph<Infrastructure>, DeploymentError> {
        let removed = changes.iter().filter(|change| change.action != Action::Run).map(|change| &change.address).collect::<BTreeSet<_>>();
        let own = self.state.records.iter().filter(|(address, _)| removed.contains(address)).map(|(address, record)| {
            let mut record = Record { abandoned: Vec::new(), ..record.clone() };
            record.protect(self.protection(address).is_some());
            (address.clone(), record)
        });
        let left = removed.iter().filter_map(|left| {
            let (owner, order) = left.order()?;
            let request = objects::failed(self.state, &owner, order)?;
            let dependencies = request.dependencies.iter().cloned().chain(owner.ancestors()).collect();
            Some(((*left).clone(), Record { current: Some(Request { dependencies, protected: false, ..request.clone() }), ..Record::default() }))
        });
        let judged = own.chain(left).map(|(address, record)| {
            let is_disk = matches!(address.root(), Segment::Disk(_));
            let record = record.map(|mut request| {
                request.dependencies.retain(|dependency| request.action != Action::Remove && !(is_disk && dependency.kind() == Kind::Machine));
                request
            });
            (address, record)
        });
        let judged = judged.collect::<BTreeMap<_, _>>();
        Ok(Graph::new(changes, &judged)?)
    }
}

// --- [REVIEW]

impl Operator<'_> {
    pub async fn retirement(&self, selection: Selection) -> Result<Retirement, DeploymentError> {
        let inputs = Inputs::read(self, &selection).await?;
        let selection = inputs.selected(selection);
        let survey = Survey { inputs: &inputs, state: &inputs.state, selection: &selection };
        let Discovery { machines, removals, outcomes } = self.run.observing(async || survey.discover().await).await?;
        let emptied = machines.keys().flat_map(|machine| {
            let proxy = selection.is_whole().then(|| StepKind::Proxy(machine).into());
            proxy.into_iter().chain((selection.is_whole() || inputs.empties(machine)).then(|| StepKind::MachineRelease(machine).into()))
        });
        let steps = removals.steps().map(|(_, step)| step).chain(emptied).collect::<BTreeSet<_>>();
        let changes = survey.ordered(&steps, &removals)?;
        let ends = |object: &Address| removals.docker.iter().any(|container| container.owner.as_ref() == Some(object));
        let planned = Retirement {
            backend: self.document.backend.clone(),
            environment: self.name().clone(),
            selection,
            basis: Basis::of(&inputs.state, Scope::default())?,
            engines: machines.iter().map(|(machine, runtime)| (machine.clone(), runtime.engine.clone())).collect(),
            changes,
            withdrawals: withdrawals(&inputs.state, &removals),
            yielding: inputs.yielding.iter().filter(|(object, _)| ends(object)).map(|(object, users)| (object.clone(), users.clone())).collect(),
            removals,
            outcomes,
            observation: Kept(Mutex::new(Some(Observation { basis: Fingerprint::of(&(self.document, &inputs.state))?, machines }))),
        };
        let scope = planned.scope(&inputs);
        planned.require_settled(&inputs.state, &scope)?;
        Ok(Retirement { basis: planned.observed(&inputs.state, scope)?, ..planned })
    }
}

fn withdrawals(state: &Snapshot, removals: &Removals) -> BTreeMap<Address, BTreeSet<EnvironmentAddress>> {
    let is_leaving = |object: &Address| {
        removals.resources.iter().filter(|(address, _)| address.order().is_none()).any(|(owner, effect)| {
            let shares = if let Effect::Storage { data, .. } = effect { Some(data) } else { None };
            iter::once(owner).chain(shares.into_iter().flatten()).any(|above| above.contains(object))
        })
    };
    let leaving = state.grants.iter().filter(|(object, _)| is_leaving(object));
    leaving.map(|(object, grant)| (object.clone(), grant.leases().map(|(consumer, ..)| consumer.clone()).collect())).collect()
}

impl<R: Resources> Retirement<R> {
    pub fn is_partial(&self) -> bool { self.outcomes.iter().any(Outcome::is_unresolved) }
}

impl Retirement {
    pub fn disclosed(&self) -> Retirement<Disclosed> {
        let Self { backend, environment, selection, basis, engines, changes, withdrawals, yielding, removals, outcomes, observation: _ } = self;
        Retirement {
            backend: backend.clone(),
            environment: environment.clone(),
            selection: selection.clone(),
            basis: basis.clone(),
            engines: engines.clone(),
            changes: Disclosed::graph(changes.clone()),
            withdrawals: withdrawals.clone(),
            yielding: yielding.clone(),
            removals: removals.clone(),
            outcomes: outcomes.clone(),
            observation: Kept::default(),
        }
    }

    fn stale(&self, difference: Difference) -> RemovalError { RemovalError::Stale { environment: self.environment.clone(), difference, selection: self.selection.clone() } }

    fn scope(&self, inputs: &Inputs<'_>) -> Scope {
        let (state, Removals { docker, programs, resources }) = (&inputs.state, &self.removals);
        let owned = |owner: Option<&Address>, step: &Address| {
            let subject = claimed(owner.unwrap_or(step));
            [subject.operation(), subject]
        };
        let ended = docker.iter().map(|removal| (removal.owner.as_ref(), removal.step())).chain(programs.iter().map(|removal| (removal.owner.as_ref(), removal.step())));
        let ended = ended.flat_map(|(owner, step)| owned(owner, &step)).chain(programs.iter().map(|program| Address::from(&program.cluster)));
        let freed = resources.keys().flat_map(|address| {
            let beside: Vec<Address> = match StepKind::of(address) {
                Some(StepKind::Machine(machine)) => {
                    let meshes = state.membership_requests().filter(|(member, ..)| *member == machine).map(|(_, mesh, _)| StepKind::Mesh(&mesh).into());
                    chain!(state.volumes.on(machine).map(|volume| claimed(&volume.owner())), state.files_on(machine).map(claimed), meshes).collect()
                }
                Some(StepKind::Route(host)) => {
                    let zone = state.name(host).map(|known| known.declared.id()).filter(|zone| state.zone_move(zone).is_some());
                    zone.map(|zone| Address::from(zone).operation()).into_iter().collect()
                }
                Some(StepKind::Cluster(_)) =>
                    Id::<{ Kind::Cluster }>::try_from(address).into_iter().flat_map(|cluster| state.recorded_in(&cluster)).flat_map(|held| [claimed(&held), held.operation()]).collect(),
                _ => Vec::new(),
            };
            owned(address.order().as_ref().map(|(owner, _)| owner), address).into_iter().chain(beside)
        });

        let storage = resources.values().filter_map(|effect| if let Effect::Storage { deleted, forgotten, data, .. } = effect { Some((deleted, forgotten, data)) } else { None });
        let affected = storage.clone().flat_map(|(.., data)| data.iter().map(claimed));
        let servers = self.changes.iter().filter_map(|change| change.part_of.clone()).collect::<BTreeSet<_>>();
        let services = servers.iter().filter_map(|address| state.services.server(address)).flat_map(|(name, _)| state.service_volumes(name)).collect::<Vec<_>>();
        let selected = storage.clone().flat_map(|(deleted, forgotten, _)| deleted.values().chain([forgotten])).flat_map(Volumes::iter).chain(services.iter().copied());
        let hosts = storage.flat_map(|(deleted, ..)| deleted.keys()).chain(services.iter().copied().flat_map(VolumeEntry::machines)).map(|on| StepKind::Machine(on).into());
        let mounts = selected.flat_map(|volume| iter::once(volume.owner()).chain(volume.filesystem())).chain(hosts).collect::<BTreeSet<_>>();

        let whole = self.selection.is_whole().then(|| {
            let released = state.records.keys().filter(|address| is_released(address)).map(claimed);
            let deserted = state.left_meshes(None).map(|(mesh, _)| Segment::Mesh(mesh).into());
            let unfinished = state.releases.unfinished().map(|(holder, _)| holder.clone());
            chain!(released, deserted, unfinished, [environment_address(), Segment::Operation.into()]).collect::<Vec<_>>()
        });
        let recorded = inputs.kept.yielding.keys().chain(self.basis.parts.keys()).cloned();
        let written = chain!(ended, freed, affected, servers, whole.into_iter().flatten(), recorded);
        Scope::write(written).reading(mounts).reading([environment_address(), Segment::Backup.into()]).reading(self.basis.moves.values())
    }

    fn observed(&self, state: &Snapshot, scope: Scope) -> Result<Basis, StateFailure> { Basis::of(&objects::without(state, self.removals.resources.keys()), scope) }

    fn gone(&self, survey: &Survey<'_>) -> BTreeSet<&Address> {
        let state = survey.state;
        let is_gone = |address: &Address| {
            if address.order().is_some() {
                return objects::was_removed(state, address);
            }
            let is_named = matches!(address.segments(), [Segment::Route(host)] if state.names().any(|(named, _)| named == host));
            let is_vacant = state.record(address).is_none_or(|record| record.is_vacant() || record.removed().is_some());
            is_vacant && !is_named && survey.server(address).is_none() && state.volumes.selected(address).next().is_none()
        };
        let has_left = |address: &Address| address.on_machine().0.is_some_and(|machine| survey.has_left(machine) && !state.hosts.contains_key(machine));
        self.changes.iter().filter(|change| if change.recorded { is_gone(&change.address) } else { has_left(&change.address) }).map(|change| &change.address).collect()
    }

    fn require_settled(&self, state: &Snapshot, scope: &Scope) -> Result<(), RemovalError> {
        let Removals { docker, programs, resources } = &self.removals;
        let is_forgetting = resources.values().all(|effect| matches!(effect, Effect::Forgotten(report::Forgotten::Machine(_))));
        let gives_up = !resources.is_empty() && is_forgetting && docker.is_empty() && programs.is_empty();
        state.releases.unsettled(scope).filter(|_| !(self.selection.is_whole() || gives_up)).map_or(Ok(()), |pending| Err(RemovalError::Deploying(pending.revision)))
    }

    fn require_reviewed(&self, state: &Snapshot, scope: &Scope, gone: &BTreeSet<&Address>) -> Result<(), DeploymentError> {
        let is_begun = |change: &Change<Infrastructure>| {
            let latest = state.record(&change.address).and_then(|record| record.latest.as_ref());
            latest.is_some_and(|request| request.action == Action::Remove && request.basis == change.basis)
        };
        let ours = self.changes.iter().filter(|change| gone.contains(&change.address) || change.recorded && is_begun(change)).collect::<Vec<_>>();
        let current = self.observed(state, scope.clone())?;
        let has_emptied = ours.iter().any(|change| change.address.kind() == Kind::Machine);
        let is_ours = |part: &Address| {
            let is_forgotten = self.selection.is_whole() && is_released(part) && state.record(part).is_none();
            let is_left = has_emptied && !current.parts.contains_key(part);
            is_forgotten || is_left || ours.iter().any(|change| iter::once(&change.address).chain(&change.part_of).any(|above| above.contains(part)))
        };
        let changed = state.unreviewed_move(&self.basis.moves).or_else(|| self.basis.changed(&current).find(|part| !is_ours(part)));
        changed.map_or(Ok(()), |part| Err(self.stale(Difference::Recorded(Box::new(part.clone()))).into()))
    }

    fn require_unchanged(&self, Discovery { machines, removals, .. }: &Discovery) -> Result<(), RemovalError> {
        let mut engines = machines.iter().filter_map(|(machine, runtime)| Some((self.engines.get(machine)?, &runtime.engine)));
        let replaced = engines.find(|(expected, actual)| expected != actual).map(|(expected, actual)| Difference::Engine { expected: expected.clone(), actual: actual.clone() });
        replaced.or_else(|| self.removals.difference(removals)).map_or(Ok(()), |difference| Err(self.stale(difference)))
    }
}

// --- [REMOVAL]

impl Retirement {
    pub async fn apply(&self, operator: &Operator<'_>) -> Result<Applied, DeploymentError> {
        let (backend, environment) = (&operator.document.backend, operator.name());
        ((backend, environment) == (&self.backend, &self.environment))
            .ok_or_else(|| RemovalError::refused(format!("this retirement plan belongs to {}.{}, and the definition stands for {backend}.{environment}", self.backend, self.environment)))?;
        operator.settle_server_copies().await?;
        let inputs = Inputs::read(operator, &self.selection).await?;
        let scope = self.scope(&inputs);
        let removing = operator.reviewed(scope.clone(), format!("destroy {environment}"), async |review| {
            let state = review.state();
            let survey = Survey { inputs: &inputs, state: &state, selection: &self.selection };
            let gone = self.gone(&survey);
            self.require_reviewed(&state, &scope, &gone)?;
            self.require_settled(&state, &scope)?;
            let replaced = state.replaced().map(|machine| {
                let next = format!("Give that back with `zirbana machine return {environment} {machine}`, or let the replacement end first");
                refused(&machine, format!("gets a new server, which is paid for already. {next}"))
            });
            DeploymentError::all(replaced)?;
            let offers = withdrawals(&state, &self.removals);
            offers.iter().all(|(object, users)| self.withdrawals.get(object).is_some_and(|known| users.is_subset(known))).ok_or_else(|| self.stale(Difference::Observed))?;
            let graph = self.remaining(&survey, &gone)?;
            let discovery = operator.run.observing(async || self.discovery(survey, &gone).await).await?;
            self.require_unchanged(&discovery)?;
            if state.renaming() {
                let remaining = self.removals.steps().filter(|(_, step)| !gone.contains(step)).count();
                let is_whole = remaining == discovery.removals.steps().count() && discovery.machines.keys().all(|machine| self.engines.contains_key(machine));
                (is_whole && !discovery.outcomes.iter().any(Outcome::is_unresolved)).ok_or_else(|| self.stale(Difference::Observed))?;
            }
            let claimed = review.accept().await?;
            let retiring = async || Box::pin(self.execute(&inputs, discovery, graph, claimed)).await;
            if self.selection.is_whole() { Box::pin(operator.retire_workloads(&state, |address| survey.protection(address).is_some(), retiring)).await } else { retiring().await }
        });
        removing.await
    }

    fn remaining(&self, survey: &Survey<'_>, gone: &BTreeSet<&Address>) -> Result<Graph<Infrastructure>, DeploymentError> {
        let left = self.changes.iter().filter(|change| !gone.contains(&change.address)).map(|change| Change {
            dependencies: change.dependencies.iter().filter(|(address, _)| !gone.contains(*address)).map(|(address, names)| (address.clone(), names.clone())).collect(),
            after: change.after.iter().filter(|needed| !gone.contains(*needed)).cloned().collect(),
            ..change.clone()
        });
        survey.linked(left.collect())
    }

    async fn discovery(&self, survey: Survey<'_>, gone: &BTreeSet<&Address>) -> Result<Discovery, DeploymentError> {
        let basis = Fingerprint::of(&(survey.operator.document, survey.state))?;
        let observation = self.observation.0.lock().take().filter(|observation| observation.basis == basis && !survey.state.renaming());
        let selection = match &self.selection {
            Selection::Obsolete { data } => Selection::Obsolete { data: data.iter().filter(|address| !gone.contains(address)).cloned().collect() },
            Selection::Workloads => Selection::Workloads,
        };
        match observation {
            Some(Observation { machines, .. }) => Ok(Discovery { machines, removals: self.removals.clone(), outcomes: self.outcomes.clone() }),
            None => Survey { selection: &selection, ..survey }.discover().await,
        }
    }

    async fn execute(&self, inputs: &Inputs<'_>, Discovery { machines, removals, mut outcomes }: Discovery, graph: Graph<Infrastructure>, claimed: Claimed<'_>) -> Result<Applied, DeploymentError> {
        let claim = claimed.claim;
        let is_leaving = |object: &Address| self.withdrawals.keys().any(|above| above.contains(object));
        if !self.withdrawals.is_empty() {
            let grants = claimed.grants(Some(&claim.state())).await;
            let remaining = grants.unchanged(&claim.state(), claim.scope().clone()).without(is_leaving);
            grants.settle(&claimed, &remaining, |_| false).await?;
            let used = borrowers(&claim.state().grants).into_iter().find(|(object, _)| is_leaving(object));
            used.map_or(Ok(()), |(object, users)| Err(Reason::Granted { object: Box::new(object), users }))?;
            grants.settle(&claimed, &remaining, |_| true).await?;
        }
        let recorded = claimed.with_environment(&inputs.recorded);
        let reviewed = self.removals.targets();
        let unreviewed = removals.steps().filter(|(target, _)| !reviewed.contains(target));
        outcomes.extend(unreviewed.map(|(target, _)| Outcome { target, settlement: Settlement::unavailable(self.stale(Difference::Observed)) }));
        let removing = Removing {
            plan: self,
            inputs,
            claimed: Claimed::new(&recorded, claim),
            machines: machines.into_iter().map(|(name, runtime)| (name, runtime.fenced(claim))).collect(),
            found: removals,
            is_blocked: outcomes.iter().any(|outcome| outcome.blocks_provider(&inputs.retiring)),
            settled: Mutex::default(),
        };
        let executed = Executor { claimed: claimed.context(), .. }.execute(graph, async |step| removing.perform(step).await).await;
        let mut applied = removing.report(outcomes, executed);
        let is_finished = self.selection.is_whole() && !applied.is_partial();
        let left = claim.state();
        let survey = Survey { inputs, state: &left, selection: &self.selection };
        let concluding = claim.update(|draft| {
            if is_finished {
                draft.abandon_release();
                draft.records.retain(|address, _| !is_released(address) || survey.protection(address).is_some());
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
        let grants = claimed.grants(Some(&claim.state())).await;
        let remaining = grants.unchanged(&claim.state(), claim.scope().clone()).without(is_leaving);
        applied.failures.extend(grants.settle(&claimed, &remaining, |_| true).await.err());
        Ok(applied)
    }
}

// --- [STEPS]

impl Removing<'_> {
    async fn perform(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = &step.change.address;
        if address.order().is_none() && address.on_machine().0.is_some_and(|machine| self.inputs.empties(machine)) {
            self.await_expiry(step).await?;
        }
        let performed = match (StepKind::of(address), self.found.resources.get(address)) {
            _ if step.change.part_of.is_some() => Err(RemovalError::refused("its server still holds what nobody named").into()),
            (_, Some(effect @ Effect::Release(_))) => Box::pin(self.order(step, effect)).await,
            (_, Some(effect)) if address.order().is_some() => Box::pin(self.order(step, effect)).await,
            (_, Some(Effect::Units)) => self.stop(step).await,
            (_, Some(effect @ (Effect::Host { .. } | Effect::Forgotten(report::Forgotten::Machine(_))))) => Box::pin(self.empty(step, effect)).await,
            (_, Some(Effect::Storage { deleted, .. })) => Box::pin(self.delete_volumes(step, deleted)).await,
            (_, Some(Effect::Claim { cluster, name, uid })) => Box::pin(self.delete_claim(step, cluster, name, uid)).await,
            (_, Some(effect @ (Effect::Server(_) | Effect::Records(_) | Effect::Object(_) | Effect::Forgotten(_)))) => return Box::pin(self.supply(step, effect)).await,
            (Some(StepKind::Proxy(_)), None) => self.close(address).await,
            (Some(StepKind::ClusterRelease(_)), None) => Box::pin(self.end_programs(step)).await,
            (Some(StepKind::MachineRelease(_) | StepKind::Services(_) | StepKind::Runtime(_)), None) => Box::pin(self.discard(step)).await,
            (Some(StepKind::Server(_)), None) => Box::pin(self.clear(step)).await,
            (_, None) => Err(self.plan.stale(Difference::Observed).into()),
        };
        performed.map(|()| Outputs::default())
    }

    fn runtime(&self, machine: &Name) -> Result<&Runtime, RemovalError> {
        self.machines.get(machine).filter(|_| self.plan.engines.contains_key(machine)).ok_or_else(|| self.plan.stale(Difference::Observed))
    }

    fn host<'step>(&self, step: &'step Address) -> Result<(&'step Name, &Runtime), RemovalError> {
        let machine = step.on_machine().0.ok_or_else(|| self.plan.stale(Difference::Observed))?;
        Ok((machine, self.runtime(machine)?))
    }

    const fn survey<'state>(&'state self, state: &'state Snapshot) -> Survey<'state> { Survey { inputs: self.inputs, state, selection: &self.plan.selection } }

    fn settle(&self, target: Target, removed: Result<Settlement, DeploymentError>) -> Result<(), DeploymentError> {
        let settlement = removed.as_ref().map_or_else(Settlement::unavailable, Settlement::clone);
        let removed = removed.map(drop).map_err(|error| error.during(format!("remove {target}")));
        self.settled.lock().insert(target, settlement);
        removed
    }

    fn report(&self, outcomes: Vec<Outcome>, Executed { execution, ended }: Executed) -> Applied {
        let (Execution { completed, unfinished }, mut settled) = (execution, mem::take(&mut *self.settled.lock()));
        let unsettled = |target: &Target, step: &Address| match unfinished.get(step) {
            Some(Unfinished::Pending(failure) | Unfinished::Failed(failure)) => Settlement::unavailable(failure),
            Some(Unfinished::Withheld(needs)) if needs.is_empty() => Settlement::Unavailable("the run ended before it was done".to_owned()),
            Some(Unfinished::Withheld(needs)) => Settlement::Unavailable(waiting(needs).to_string()),
            None if completed.contains_key(step) => target.resource().and_then(|address| self.found.resources.get(address)).map_or(Settlement::Removed, Effect::settlement),
            None => Settlement::Absent,
        };
        let planned = self.plan.removals.steps().map(|(target, step)| {
            let settlement = settled.remove(&target).unwrap_or_else(|| unsettled(&target, &step));
            Outcome { target, settlement }
        });
        let planned = planned.collect::<Vec<_>>();
        let beside = settled.into_iter().map(|(target, settlement)| Outcome { target, settlement });
        let failures = unfinished.into_iter().filter_map(|(address, unfinished)| match unfinished {
            Unfinished::Pending(failure) | Unfinished::Failed(failure) => Some(failure.at(address)),
            Unfinished::Withheld(_) => None,
        });
        Applied { outcomes: chain!(outcomes, planned, beside).collect(), failures: failures.chain(ended).collect() }
    }

    // --- [CLOSING]

    async fn close_former_ports(&self) -> Vec<DeploymentError> {
        let (claimed, state) = (&self.claimed, self.claimed.state());
        let hosts = claimed.environment.machines.iter().filter(|machine| state.hosts.contains_key(&machine.id) && state.availability(machine).retains_work()).collect::<Vec<_>>();
        let former = state.firewalls.keys().filter(|process| claimed.claim.writes(&process.operation()) && !state.replicas.contains_key(*process));
        let closing = former.flat_map(|process| state.installed_rules(process).filter_map(|(on, _)| Some((process, *hosts.iter().find(|machine| machine.id == *on)?))).collect::<Vec<_>>());
        let closed = closing.map(async |(process, machine)| {
            claimed.rule(Rules::Copies(process), machine, &claimed.client(machine, &state).await?.into(), zirbana_firewall::Change::Set, &zirbana_firewall::Policy::NONE).await
        });
        join_all(closed).await.into_iter().filter_map(Result::err).collect()
    }

    async fn close_deserted_meshes(&self) -> Vec<DeploymentError> {
        let (claim, state) = (self.claimed.claim, self.claimed.state());
        let joined = state.membership_requests().map(|(_, mesh, _)| mesh).collect::<BTreeSet<_>>();
        let deserted = state.left_meshes(None).filter(|(mesh, _)| !joined.contains(mesh)).map(|(mesh, configuration)| (mesh, Address::from(Segment::Mesh(mesh)), configuration));
        let closed = deserted.filter(|(_, address, _)| claim.writes(address)).map(async |(mesh, address, configuration)| {
            if let MeshConfiguration::Account(declared) = configuration {
                let account = self.claimed.accounts.mesh(declared).await?;
                claim.admit().await?;
                state.mesh(mesh).admit(&account, declared, &BTreeMap::new()).await?;
            }
            let forgetting = claim.update(|draft| {
                drop(draft.records.remove(&address));
                Ok::<_, StateFailure>(())
            });
            Ok::<_, DeploymentError>(forgetting.await?)
        });
        join_all(closed).await.into_iter().filter_map(Result::err).collect()
    }
}

// --- [REPORTS]

impl Applied {
    pub fn is_partial(&self) -> bool { !self.failures.is_empty() || self.outcomes.iter().any(Outcome::is_unresolved) }

    pub fn unresolved(self) -> Vec<DeploymentError> { self.into_parts().1 }

    pub(crate) fn into_parts(self) -> (Vec<Outcome>, Vec<DeploymentError>) {
        let unexplained = (self.failures.is_empty() && self.is_partial()).then_some(DeploymentError::Unresolved("removals"));
        (self.outcomes, self.failures.into_iter().chain(unexplained).collect())
    }
}

impl<R: Resources> fmt::Display for Retirement<R> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Retirement plan for {}.{}", self.backend, self.environment)?;
        self.withdrawals.iter().try_for_each(|(object, users)| writeln!(out, "  Withdraw the offer of {object} to {}", users.iter().format(", ")))?;
        self.yielding.iter().try_for_each(|(object, users)| writeln!(out, "  {}", Note::YieldingUse { object: object.clone(), users: users.clone() }))?;
        self.removals.fmt(out)?;
        self.outcomes.iter().try_for_each(|item| writeln!(out, "  {item}"))?;
        writeln!(out, "Every other volume stays. State history stays in place.")
    }
}

impl fmt::Display for Applied {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.outcomes.iter().try_for_each(|item| writeln!(out, "  {item}")) }
}
