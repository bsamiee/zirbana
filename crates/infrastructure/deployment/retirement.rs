use core::{convert::identity, fmt, iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use futures::future::OptionFuture;
use itertools::{Either, EitherOrBoth, Itertools, chain};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, Segment};
use zirbana_provisioning::execution::{Execution, Step, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Conflict, Graph, waiting};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::Scope;
use zirbana_state::records::Fingerprint;

use self::report::{Effect, Forgotten, Outcome, Reason, Removal, Settlement, Target};
use self::selection::{Discovery, Inputs, Survey};
use self::workloads::Runtime;
use crate::changes::execution::{Executed, Executor};
use crate::errors::refused;
use crate::grants::borrowers;
use crate::network::ingress::dns;
use crate::operator::{Claimed, Operator};
use crate::plan::notes::Note;
use crate::state::volumes::{VolumeEntry, Volumes};
use crate::state::work::steps::StepKind;
use crate::state::work::{Infrastructure, Work};
use crate::state::{Basis, Snapshot, claimed, environment_address, is_released};
use crate::{DeploymentError, FailureClass, RemovalSelection, SuggestedCall, SuggestedRemoval, during};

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

impl RemovalSelection {
    const fn data(&self) -> Option<&BTreeSet<Address>> { if let Self::Obsolete { delete } = self { Some(delete) } else { None } }

    const fn is_whole(&self) -> bool { self.data().is_none() }

    fn filter_map(self, named: impl Fn(Address) -> Option<Address>) -> Self {
        match self {
            Self::Obsolete { delete } => Self::Obsolete { delete: delete.into_iter().filter_map(named).collect() },
            Self::Workloads => Self::Workloads,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Retirement {
    backend: Name,
    pub(crate) environment: Name,
    selection: RemovalSelection,
    basis: Basis,
    engines: BTreeMap<Name, String>,
    #[schemars(description = "What goes, in the order in which it goes")]
    pub removals: Vec<Removal>,
    pub withdrawals: BTreeMap<Address, BTreeSet<EnvironmentAddress>>,
    pub yielding: BTreeMap<Address, BTreeSet<EnvironmentAddress>>,
    pub outcomes: Vec<Outcome>,
}

struct Planned {
    plan: Retirement,
    graph: Graph<Infrastructure>,
    machines: BTreeMap<Name, Runtime>,
}

#[derive(Debug, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Applied {
    pub outcomes: Vec<Outcome>,
    pub failures: Vec<DeploymentError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Phase {
    Traffic,
    Names,
    Programs,
    Zones,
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
    is_blocked: bool,
    settled: Mutex<BTreeMap<Target, Settlement>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REFUSALS]

fn refusal(reason: impl fmt::Display) -> DeploymentError { DeploymentError::reported(FailureClass::Refused, reason.to_string()) }

fn in_use() -> DeploymentError { refusal("cannot retire a service while another workload could still be using it") }

// --- [ORDER]

impl Survey<'_> {
    fn ordered(&self, steps: &BTreeSet<Address>, leaving: &BTreeMap<Address, Vec<(Target, Effect)>>) -> Result<Graph<Infrastructure>, DeploymentError> {
        let servers = steps.iter().filter(|step| step.order().is_none()).filter_map(|step| Some((step.clone(), self.server(step)?.address))).collect::<BTreeMap<_, _>>();
        let phase = |step: &Address| {
            let subject = step.order().map_or_else(|| step.clone(), |(owner, _)| owner);
            if servers.contains_key(&subject) { Phase::Contents } else { Phase::of(&subject) }
        };
        let phases = grouped::<_, _, BTreeSet<_>>(steps.iter().chain(servers.values()).map(|step| (phase(step), [step])));
        let changes = phases.iter().flat_map(|(phase, steps)| steps.iter().map(move |step| (phase, *step))).map(|(phase, step)| {
            let needed = phase.needs().iter().filter_map(|earlier| phases.get(earlier)).flatten().map(|step| (*step).clone());
            let behind = self.behind(step).map(|machine| Address::from(&machine.id)).filter(|machine| steps.contains(machine));
            let earlier = phases.range(..phase).filter(|(earlier, _)| !phase.needs().contains(earlier)).flat_map(|(_, steps)| steps).map(|step| (*step).clone());
            let clients = self.state.earlier_clients(step).into_iter().filter(|machine| *phase == Phase::Machines && steps.contains(machine));
            let work = self.retiring.get(step).map_or(Work::None, |request| Work::Retirement((*request).clone()));
            let action = if matches!(StepKind::of(step), Some(StepKind::Server(_))) { Action::Run } else { Action::Remove };
            let is_certificate = step.kind() == Kind::Certificate;
            let removal = self.state.change(step.clone(), action, work);
            Change::<Infrastructure> {
                dependencies: needed.chain(behind).map(|address| (address, BTreeSet::new())).collect(),
                after: earlier.chain(clients).collect(),
                part_of: servers.get(step).cloned(),
                recorded: leaving.get(step).is_some_and(|parts| parts.iter().any(|(_, effect)| effect.is_recorded(step))),
                action: if is_certificate { Action::Remove } else { removal.action },
                conflict: if is_certificate { Conflict::Supersede } else { removal.conflict },
                ..removal
            }
        });
        let changes = changes.collect::<Vec<_>>();
        let records = changes.iter().filter(|change| change.action != Action::Run).filter_map(|Change { address, .. }| {
            let record = match address.order() {
                Some((owner, order)) => {
                    let request = objects::failed(self.state, &owner, order)?;
                    let dependencies = request.dependencies.iter().cloned().chain(owner.ancestors()).collect();
                    Record::<Infrastructure> { current: Some(Request { dependencies, protected: false, ..request.clone() }), ..Record::default() }
                }
                None => {
                    let mut record = Record::<Infrastructure> { abandoned: Vec::new(), ..self.state.record(address)?.clone() };
                    record.protect(self.protection(address).is_some());
                    record
                }
            };
            let record = record.map(|mut request| {
                request.dependencies.retain(|dependency| request.action != Action::Remove && !(matches!(address.root(), Segment::Disk(_)) && dependency.kind() == Kind::Machine));
                request
            });
            Some((address.clone(), record))
        });
        let records = records.collect::<BTreeMap<_, _>>();
        Ok(Graph::new(changes, &records)?)
    }

    fn planned(&self, Discovery { machines, removals, outcomes }: Discovery) -> Result<Planned, DeploymentError> {
        let (state, is_whole) = (self.state, self.selection.is_whole());
        let mut leaving = grouped::<_, _, Vec<_>>(removals.into_iter().map(|(target, effect)| (target.step(&effect), [(target, effect)])));
        let cleared = machines.keys().flat_map(|machine| {
            let proxy = is_whole.then(|| StepKind::Proxy(machine).into());
            proxy.into_iter().chain(self.clears(machine).then(|| StepKind::MachineRelease(machine).into()))
        });
        let steps = leaving.keys().cloned().chain(cleared).collect::<BTreeSet<_>>();
        let graph = self.ordered(&steps, &leaving)?;
        let removals = graph.iter().flat_map(|change| {
            let after = change.needs().into_iter().chain(&change.after).cloned().collect::<BTreeSet<_>>();
            let parts = leaving.remove(&change.address).unwrap_or_default();
            parts.into_iter().map(move |(target, effect)| Removal { target, effect, step: change.address.clone(), after: after.clone() })
        });
        let removals = removals.collect::<Vec<_>>();

        let basis = Basis::of(state, self.scope(&removals, &graph))?;
        let ends = |object: &Address| removals.iter().any(|removal| removal.effect.owner() == Some(object));
        let yielding = self.yielding.iter().filter(|(object, _)| ends(object)).map(|(object, users)| (object.clone(), users.clone())).collect();
        let withdrawals = withdrawals(state, &removals);
        let plan = Retirement {
            backend: self.operator.document.backend.clone(),
            environment: self.operator.name().clone(),
            selection: self.selection.clone(),
            basis,
            engines: machines.iter().map(|(machine, runtime)| (machine.clone(), runtime.engine.clone())).collect(),
            removals,
            withdrawals,
            yielding,
            outcomes,
        };
        Ok(Planned { plan, graph, machines })
    }

    fn scope(&self, removals: &[Removal], graph: &Graph<Infrastructure>) -> Scope {
        let state = self.state;
        let leaving = removals.iter().flat_map(|Removal { effect, step, .. }| {
            let owner = effect.owner().cloned().or_else(|| step.order().map(|(owner, _)| owner));
            let subject = claimed(owner.as_ref().unwrap_or(step));
            let beside: Vec<Address> = match StepKind::of(step) {
                Some(StepKind::ClusterRelease(_)) => step.parent().into_iter().collect(),
                Some(StepKind::Machine(machine)) => {
                    let meshes = state.membership_requests().filter(|(member, ..)| *member == machine).map(|(_, mesh, _)| StepKind::Mesh(&mesh).into());
                    chain!(state.volumes.on(machine).map(|volume| claimed(&volume.owner())), state.files_on(machine).map(claimed), meshes, state.services.pooled_on(machine)).collect()
                }
                Some(StepKind::Route(host)) => {
                    let zone = state.name(host).map(|known| known.declared.id()).filter(|zone| state.zone_move(zone).is_some());
                    zone.map(|zone| Address::from(zone).operation()).into_iter().collect()
                }
                Some(StepKind::Cluster(_)) =>
                    Id::<{ Kind::Cluster }>::try_from(step).into_iter().flat_map(|cluster| state.recorded_in(&cluster)).flat_map(|held| [claimed(&held), held.operation()]).collect(),
                _ => Vec::new(),
            };
            [subject.operation(), subject].into_iter().chain(beside)
        });

        let storage = removals.iter().filter_map(|removal| if let Effect::Storage { deleted, forgotten, data, .. } = &removal.effect { Some((deleted, forgotten, data)) } else { None });
        let affected = storage.clone().flat_map(|(.., data)| data.iter().map(claimed));
        let servers = graph.iter().filter_map(|change| change.part_of.clone()).collect::<BTreeSet<_>>();
        let services = servers.iter().filter_map(|address| state.services.server(address)).flat_map(|(name, _)| state.service_volumes(name)).collect::<Vec<_>>();
        let selected = storage.clone().flat_map(|(deleted, forgotten, _)| deleted.values().chain([forgotten])).flat_map(Volumes::iter).chain(services.iter().copied());
        let hosts = storage.flat_map(|(deleted, ..)| deleted.keys()).chain(services.iter().copied().flat_map(VolumeEntry::machines)).map(|on| StepKind::Machine(on).into());
        let mounts = selected.flat_map(|volume| iter::once(volume.owner()).chain(volume.filesystem())).chain(hosts).collect::<BTreeSet<_>>();

        let whole = self.selection.is_whole().then(|| {
            let released = state.records.keys().filter(|address| is_released(address)).map(claimed);
            let deserted = state.connected_meshes().map(|(mesh, _)| Segment::Mesh(mesh).into());
            let unfinished = state.releases.unfinished().map(|(holder, _)| holder.clone());
            chain!(released, deserted, unfinished, [environment_address(), Segment::Operation.into()]).collect::<Vec<_>>()
        });
        let written = chain!(leaving, affected, servers, whole.into_iter().flatten(), self.kept.yielding.keys().cloned());
        Scope::write(written).reading(mounts).reading([environment_address(), Segment::Backup.into()]).reading(state.moving.values())
    }
}

// --- [REVIEW]

impl Operator<'_> {
    pub async fn retirement(&self, selection: RemovalSelection) -> Result<Retirement, DeploymentError> {
        let inputs = Inputs::read(self, &selection).await?;
        let selection = inputs.selected(selection);
        let survey = Survey { inputs: &inputs, state: &inputs.state, selection: &selection };
        let found = self.run.observing(async || survey.discover().await).await?;
        let planned = survey.planned(found)?.plan;
        planned.require_settled(&inputs.state)?;
        Ok(planned)
    }
}

fn withdrawals(state: &Snapshot, removals: &[Removal]) -> BTreeMap<Address, BTreeSet<EnvironmentAddress>> {
    let resources = removals.iter().filter_map(|Removal { target, effect, .. }| Some((target.resource().filter(|address| address.order().is_none())?, effect)));
    let leaving = resources.flat_map(|(owner, effect)| {
        let shares = if let Effect::Storage { data, .. } = effect { Some(data) } else { None };
        iter::once(owner).chain(shares.into_iter().flatten())
    });
    let leaving = leaving.collect::<BTreeSet<_>>();
    let lent = state.grants.iter().filter(|(object, _)| leaving.iter().any(|above| above.contains(object)));
    lent.map(|(object, grant)| (object.clone(), grant.leases().map(|(consumer, ..)| consumer.clone()).collect())).collect()
}

impl Retirement {
    pub fn is_partial(&self) -> bool { self.outcomes.iter().any(Outcome::is_unresolved) }

    fn stale(&self, reason: impl fmt::Display) -> DeploymentError {
        let repeated = SuggestedRemoval { environment: self.environment.clone(), selection: self.selection.clone(), place: None };
        DeploymentError::stale(&self.environment, reason).suggesting(&SuggestedCall::Destroy(repeated))
    }

    fn changed(&self, target: impl fmt::Display) -> DeploymentError { self.stale(format_args!("{target} changed after the review")) }

    fn require_settled(&self, state: &Snapshot) -> Result<(), DeploymentError> {
        let gives_up = !self.removals.is_empty() && self.removals.iter().all(|removal| matches!(removal.effect, Effect::Forgotten(Forgotten::Machine(_))));
        let pending = state.releases.unsettled(&self.basis.scope).filter(|_| !(self.selection.is_whole() || gives_up));
        let next = SuggestedCall::StateInspect(self.environment.clone().into());
        pending.map_or(Ok(()), |pending| Err(refusal(format!("the environment has unfinished deployment {}", pending.revision)).suggesting(&next)))
    }

    fn require_reviewed(&self, state: &Snapshot, approval: Fingerprint) -> Result<(), DeploymentError> {
        let current = Basis::of(state, self.basis.scope.clone())?;
        let is_ours = |part: &Address| !current.parts.contains_key(part) || state.changed_by(part) == Some(approval);
        let changed = state.unreviewed_move(&self.basis.moves).or_else(|| self.basis.changed(&current).find(|part| !is_ours(part)));
        changed.map_or(Ok(()), |part| Err(self.changed(part)))
    }

    fn confirm(&self, survey: &Survey<'_>, Discovery { mut machines, removals, outcomes }: Discovery) -> Result<Discovery, DeploymentError> {
        machines.retain(|machine, _| self.engines.contains_key(machine));
        let replaced = machines.iter().find(|(machine, runtime)| self.engines.get(*machine) != Some(&runtime.engine));
        replaced.map_or(Ok(()), |(machine, runtime)| Err(self.stale(format_args!("the Docker engine of machine:{machine} is now {}", runtime.engine))))?;

        let told = outcomes.iter().map(|outcome| &outcome.target).collect::<BTreeSet<_>>();
        let is_silent = |place: &Address| outcomes.iter().find(|outcome| outcome.target.resource() == Some(place) && outcome.blocks_retirement());
        let reviewed = self.removals.iter().map(|removal| (&removal.target, &removal.effect)).collect::<BTreeMap<_, _>>();
        let compared = reviewed.into_iter().merge_join_by(removals, |(target, _), (current, _)| (*target).cmp(current)).map(|pair| match pair {
            EitherOrBoth::Both((_, effect), (target, current)) if effect.is_confirmed(&current) => Ok(Some(Either::Left((target, current)))),
            EitherOrBoth::Both((_, Effect::Storage { identities, .. }), (_, Effect::Storage { identities: current, .. })) if !current.is_subset(identities) =>
                Err(self.stale(format_args!("somebody made {} again", current.difference(identities).map(|(name, _)| name).format(", ")))),
            EitherOrBoth::Both(_, (target, _)) => Err(self.changed(target)),
            EitherOrBoth::Right((target, _)) => Ok(Some(Either::Right((target, Settlement::Unavailable("it was found after the review. Plan the removal again to include it".to_owned()))))),
            EitherOrBoth::Left((target, _)) if told.contains(target) => Ok(None),
            EitherOrBoth::Left((target, effect)) => {
                let settlement = match (target.place().as_ref().and_then(is_silent), target.resource()) {
                    (Some(Outcome { settlement, .. }), _) => settlement.clone(),
                    (None, Some(address)) if survey.holds(address) => return Err(self.changed(target)),
                    (None, Some(_)) if *effect == Effect::Units => Settlement::Unavailable("it stays while something else on its machine does".to_owned()),
                    (None, _) => Settlement::Absent,
                };
                Ok(Some(Either::Right((target.clone(), settlement))))
            }
        });
        let compared = compared.collect::<Result<Vec<_>, _>>()?;
        let (removals, others): (BTreeMap<_, _>, Vec<_>) = compared.into_iter().flatten().partition_map(identity);
        let others = others.into_iter().map(|(target, settlement)| Outcome { target, settlement }).collect::<Vec<_>>();
        let unmatched = others.iter().chain(outcomes.iter().filter(|outcome| outcome.is_unresolved())).next().filter(|_| survey.state.renaming());
        unmatched.map_or(Ok(()), |outcome| Err(self.changed(&outcome.target)))?;
        Ok(Discovery { machines, removals, outcomes: outcomes.into_iter().chain(others).collect() })
    }
}

// --- [REMOVAL]

impl Retirement {
    pub async fn apply(&self, operator: &Operator<'_>) -> Result<Applied, DeploymentError> {
        operator.require_own(&self.backend, &self.environment)?;
        operator.settle_server_copies().await?;
        let (inputs, approval) = (Inputs::read(operator, &self.selection).await?, Fingerprint::of(self)?);
        let scope = self.basis.scope.clone().writing(self.basis.parts.keys());
        let removing = operator.reviewed(scope.clone(), format!("destroy {}", self.environment), async |review| {
            let state = review.state();
            self.require_reviewed(&state, approval)?;
            self.require_settled(&state)?;
            let replaced = state.replaced().map(|machine| {
                let next = format!("Give that back with `zirbana machine return {} {machine}`, or let the replacement end first", self.environment);
                refused(&machine, format!("gets a new server. {next}"))
            });
            DeploymentError::all(replaced)?;
            let reviewed = Survey { inputs: &inputs, state: &state, selection: &self.selection };
            let left = self.selection.clone().filter_map(|address| reviewed.holds(&address).then_some(address));
            let survey = Survey { selection: &left, ..reviewed };
            let found = operator.run.observing(async || survey.discover().await).await?;
            let planned = survey.planned(self.confirm(&survey, found)?)?;
            let is_offered = |object: &Address, users: &BTreeSet<EnvironmentAddress>| self.withdrawals.get(object).is_some_and(|known| users.is_subset(known));
            let lent = planned.plan.withdrawals.iter().find(|(object, users)| !is_offered(object, users));
            lent.map_or(Ok(()), |(object, _)| Err(self.changed(object)))?;
            planned.plan.basis.scope.excess(&scope).map_or(Ok(()), |address| Err(self.stale(format_args!("{address} now falls outside the reviewed scope"))))?;
            let claimed = review.accept().await?;
            claimed.claim.approve(approval);
            let retiring = async || Box::pin(planned.execute(&inputs, claimed)).await;
            if self.selection.is_whole() { Box::pin(operator.withdraw_workloads(&state, None, |address| survey.protection(address).is_some(), retiring)).await } else { retiring().await }
        });
        removing.await
    }
}

impl Planned {
    async fn execute(self, inputs: &Inputs<'_>, claimed: Claimed<'_>) -> Result<Applied, DeploymentError> {
        let Self { plan, graph, machines } = self;
        let claim = claimed.claim;
        let is_leaving = |object: &Address| plan.withdrawals.keys().any(|above| above.contains(object));
        if !plan.withdrawals.is_empty() {
            let grants = claimed.grants(Some(&claim.state())).await;
            let remaining = grants.unchanged(&claim.state(), claim.scope().clone()).without(is_leaving);
            grants.settle(&claimed, &remaining, |_| false).await?;
            let used = borrowers(&claim.state().grants).into_iter().find(|(object, _)| is_leaving(object));
            used.map_or(Ok(()), |(object, users)| Err(Reason::Granted { object: Box::new(object), users }))?;
            grants.settle(&claimed, &remaining, |_| true).await?;
        }
        let recorded = claimed.with_environment(&inputs.recorded);
        let removing = Removing {
            plan: &plan,
            inputs,
            claimed: Claimed::new(&recorded, claim),
            machines: machines.into_iter().map(|(name, runtime)| (name, runtime.fenced(claim))).collect(),
            is_blocked: plan.outcomes.iter().any(|outcome| outcome.blocks_provider(&inputs.retiring)),
            settled: Mutex::default(),
        };
        let executed = Executor { claimed: claimed.context(), .. }.execute(graph, async |step| removing.perform(step).await).await;
        let mut applied = removing.report(executed);
        let is_finished = plan.selection.is_whole() && !applied.is_partial();
        let left = claim.state();
        let survey = removing.survey(&left);
        let concluding = claim.update(|draft| {
            if is_finished {
                draft.abandon_release();
                draft.records.retain(|address, _| !is_released(address) || survey.protection(address).is_some());
            }
            draft.waiting.retain(|app, _| !claim.writes(app) || !is_finished && inputs.declares(app));
            draft.keep(&inputs.kept, |owner| claim.writes(owner));
            draft.forget_replicas(|address| claim.writes(address));
            draft.forget_names(|address| claim.writes(address));
            draft.draining.retain(|address, until| *until > Timestamp::now() || !claim.writes(&address.operation()));
        });
        applied.failures.extend(concluding.await.err().map(DeploymentError::from));
        applied.failures.extend(claim.forget_writers().await.err());
        applied.failures.extend(removing.claimed.settle_copies(Snapshot::left_ports).await);
        applied.failures.extend(removing.claimed.close_deserted_meshes().await);
        let grants = claimed.grants(Some(&claim.state())).await;
        let remaining = grants.unchanged(&claim.state(), claim.scope().clone()).without(is_leaving);
        applied.failures.extend(grants.settle(&claimed, &remaining, |_| true).await.err());
        let forgetting = (is_finished && applied.failures.is_empty()).then(|| claim.update(Snapshot::forget_operations));
        applied.failures.extend(OptionFuture::from(forgetting).await.and_then(Result::err).map(DeploymentError::from));
        Ok(applied)
    }
}

// --- [STEPS]

impl Removing<'_> {
    async fn perform(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = &step.change.address;
        if address.order().is_none() && address.on_machine().0.is_some_and(|machine| self.inputs.empties(machine)) {
            dns::await_expiry(step, &self.claimed.state(), |_| true).await?;
        }
        let own = self.plan.removals.iter().find(|removal| removal.target.resource() == Some(address)).map(|removal| &removal.effect);
        let performed = match (StepKind::of(address), own) {
            _ if step.change.part_of.is_some() => Err(refusal("its server still holds what nobody named")),
            (_, Some(effect @ Effect::Release(_))) => Box::pin(self.order(step, effect)).await,
            (_, Some(effect)) if address.order().is_some() => Box::pin(self.order(step, effect)).await,
            (_, Some(Effect::Units)) => self.stop(step).await,
            (_, Some(effect @ (Effect::Host { .. } | Effect::Forgotten(Forgotten::Machine(_))))) => Box::pin(self.empty(step, effect)).await,
            (_, Some(Effect::Storage { deleted, .. })) => Box::pin(self.delete_volumes(step, deleted)).await,
            (_, Some(Effect::Claim { cluster, name, uid })) => Box::pin(self.delete_claim(step, cluster, name, uid)).await,
            (_, Some(effect @ (Effect::Server(_) | Effect::Records(_) | Effect::Object(_) | Effect::Forgotten(_)))) => return Box::pin(self.supply(step, effect)).await,
            (Some(StepKind::Proxy(_)), None) => self.close(address).await,
            (Some(StepKind::ClusterRelease(_)), None) => Box::pin(self.end_programs(step)).await,
            (Some(StepKind::MachineRelease(_) | StepKind::Services(_) | StepKind::Runtime(_)), None) => Box::pin(self.discard(step)).await,
            (Some(StepKind::Server(_)), None) => Box::pin(self.clear(step)).await,
            (_, Some(Effect::Container { .. } | Effect::Network(_) | Effect::Volume | Effect::Program { .. }) | None) => Err(self.plan.changed(address)),
        };
        performed.map(|()| Outputs::default())
    }

    fn leaving(&self, step: &Address) -> impl Iterator<Item = &Removal> { self.plan.removals.iter().filter(move |removal| removal.step == *step) }

    fn runtime(&self, machine: &Name) -> Result<&Runtime, DeploymentError> { self.machines.get(machine).ok_or_else(|| self.plan.changed(Address::from(StepKind::Machine(machine)))) }

    fn host<'step>(&self, step: &'step Address) -> Result<(&'step Name, &Runtime), DeploymentError> {
        let machine = step.on_machine().0.ok_or_else(|| self.plan.changed(step))?;
        Ok((machine, self.runtime(machine)?))
    }

    const fn survey<'state>(&'state self, state: &'state Snapshot) -> Survey<'state> { Survey { inputs: self.inputs, state, selection: &self.plan.selection } }

    fn settle(&self, target: &Target, removed: Result<Settlement, DeploymentError>) -> Result<(), DeploymentError> {
        let settlement = removed.as_ref().map_or_else(Settlement::unavailable, Settlement::clone);
        let removed = removed.map(drop).map_err(during(format_args!("remove {target}")));
        self.settled.lock().insert(target.clone(), settlement);
        removed
    }

    fn report(&self, Executed { execution, ended }: Executed) -> Applied {
        let (Execution { unfinished, .. }, mut settled) = (execution, mem::take(&mut *self.settled.lock()));
        let removed = self.plan.removals.iter().map(|Removal { target, effect, step, .. }| {
            let settlement = settled.remove(target).unwrap_or_else(|| match unfinished.get(step) {
                Some(Unfinished::Failed(failure)) => Settlement::unavailable(failure),
                Some(Unfinished::Withheld(needs)) if needs.is_empty() => Settlement::Unavailable("the run ended before it was done".to_owned()),
                Some(Unfinished::Withheld(needs)) => Settlement::Unavailable(waiting(needs).to_string()),
                None => effect.settlement(),
            });
            Outcome { target: target.clone(), settlement }
        });
        let removed = removed.collect::<Vec<_>>();
        let beside = settled.into_iter().map(|(target, settlement)| Outcome { target, settlement });
        let failures = unfinished.into_iter().filter_map(|(address, unfinished)| Some(unfinished.try_as_failed()?.at(address)));
        Applied { outcomes: chain!(self.plan.outcomes.iter().cloned(), removed, beside).collect(), failures: failures.chain(ended).collect() }
    }
}

// --- [REPORTS]

impl Applied {
    pub fn is_partial(&self) -> bool { !self.failures.is_empty() || self.outcomes.iter().any(Outcome::is_unresolved) }

    pub fn into_parts(self) -> (Vec<Outcome>, Vec<DeploymentError>) {
        let unexplained = (self.failures.is_empty() && self.is_partial()).then_some(DeploymentError::unresolved("removals"));
        (self.outcomes, self.failures.into_iter().chain(unexplained).collect())
    }
}

impl fmt::Display for Retirement {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Retirement plan for {}.{}", self.backend, self.environment)?;
        self.withdrawals.iter().try_for_each(|(object, users)| writeln!(out, "  Withdraw the offer of {object} to {}", users.iter().format(", ")))?;
        self.yielding.iter().try_for_each(|(object, users)| writeln!(out, "  {}", Note::YieldingUse { object: object.clone(), users: users.clone() }))?;
        self.removals.iter().try_for_each(|removal| writeln!(out, "  {removal}"))?;
        self.outcomes.iter().try_for_each(|item| writeln!(out, "  {item}"))?;
        writeln!(out, "Every other volume stays. State history stays in place.")
    }
}

impl fmt::Display for Applied {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.outcomes.iter().try_for_each(|item| writeln!(out, "  {item}")) }
}
