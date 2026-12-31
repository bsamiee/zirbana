use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Segment};
use zirbana_backup::Selection;
use zirbana_docker::ProjectClient;
use zirbana_managed_databases::servers::Point;
use zirbana_placement::placement::Intent;
use zirbana_postgres::pgbackrest::Target;
use zirbana_provisioning::errors::{ChangeError, Fault, StepError};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Change, Conflict};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Cause, Next, Stage, Undo, Until};
use zirbana_provisioning::record::{Record, Request, State};
use zirbana_provisioning::resources::Resource;
use zirbana_state::Scope;

use self::data::RestorePoint;
use super::writers::{self, Writers, writers_for};
use super::{Archives, lost_machine};
use crate::changes::execution::Executor;
use crate::operator::{Claimed, Operator, Review};
use crate::releases::Applied;
use crate::state::work::Infrastructure;
use crate::state::work::continuity::{CompletedRestore, Data, Database, FormerData, Pause, RecoveryStage, Restoration, RestoreOutcome, RestoreScope, RestoreStage, Selector, Write};
use crate::state::{Snapshot, claimed, environment_scope};
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

pub mod data;
mod exchange;
pub mod hosted;
pub(super) mod queues;
pub(super) mod server;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SELECTION]

#[derive(Debug, Clone)]
pub enum RestoreSelection {
    Pending,
    Data { data: Selector, point: RestorePoint },
    Server { instance: Name, target: Target },
    Backup { instance: Name, id: String },
}

// --- [PLANS]

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Restore {
    Data(Box<Restoration>),
    Hosted(Box<hosted::Restoration>),
}

impl Restore {
    const fn origin(&self) -> (&Name, &Name) {
        match self {
            Self::Data(plan) => (&plan.backend.0, &plan.environment.0),
            Self::Hosted(plan) => (&plan.backend, &plan.environment),
        }
    }

    pub const fn environment(&self) -> &Name { self.origin().1 }

    pub async fn apply(self, operator: &Operator<'_>) -> Result<Restored, DeploymentError> {
        let (backend, environment) = self.origin();
        operator.require_own(backend, environment)?;
        match self {
            Self::Data(plan) => {
                Archives::at(operator, &operator.state().await?, &plan.store)?;
                let restored = operator.carry_out(&plan, true).await?;
                operator.follow_recoverability().await;
                Ok(restored)
            }
            Self::Hosted(plan) => Box::pin(plan.apply(operator)).await,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "RestoreWithdrawal")]
pub struct Withdrawal {
    pub id: Uuid,
    pub backend: Name,
    pub environment: Name,
    pub remains: Remains,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Remains {
    Data { outcomes: Vec<DataOutcome> },
    Hosted { instance: Name, point: Point, source: String, replacements: BTreeSet<String> },
}

impl Withdrawal {
    pub async fn apply(self, operator: &Operator<'_>) -> Result<Restored, DeploymentError> {
        operator.require_own(&self.backend, &self.environment)?;
        match &self.remains {
            Remains::Data { .. } => operator.give_up(self.id).await,
            Remains::Hosted { instance, source, .. } => {
                operator.give_up_replacement(instance, &self).await?;
                Ok(Restored { result: RestoreResult::Withdrawn { instance: instance.clone(), server: source.clone() }, .. })
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FormerContents {
    pub id: Uuid,
    pub backend: Name,
    pub environment: Name,
    #[schemars(with = "String")]
    pub keep_until: Timestamp,
    pub retained: Vec<FormerData>,
}

impl FormerContents {
    pub async fn apply(self, operator: &Operator<'_>) -> Result<Forgotten, DeploymentError> {
        operator.require_own(&self.backend, &self.environment)?;
        let forgetting = operator.reviewed(environment_scope(), format!("backup forget {} {}", self.environment, self.id), async |review| {
            let state = review.state();
            let address = address(self.id);
            if state.record(&address).is_some_and(|record| record.removed().is_some()) {
                return Ok(());
            }
            let (_, work, result) = completed(&state).find(|(_, work, _)| work.id == self.id).ok_or_else(|| DeploymentError::refused(self.id, "has no retained former data"))?;
            (work.former(result) == self).ok_or_else(|| DeploymentError::refused(self.id, "the plan names other former data than the restore kept. Plan its removal again"))?;
            (Timestamp::now() >= self.keep_until).ok_or_else(|| DeploymentError::refused(self.id, format_args!("keeps its former data until {}", self.keep_until)))?;
            let claimed = review.accept().await?;
            work.forget(&claimed, &state, result).await?;
            let removing = claimed.claim.record(&address, |record| {
                record.intend(&address, Request::new(Action::Remove, work.clone()))?;
                record.complete(Outputs::default());
                Ok::<_, ChangeError<Address>>(())
            });
            Ok(removing.await??)
        });
        forgetting.await?;
        Ok(Forgotten { environment: self.environment, id: self.id, removed: self.retained })
    }
}

// --- [REPORTS]

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Restored {
    #[serde(flatten)]
    pub result: RestoreResult,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied: Option<Applied> = None,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unstarted: Vec<DeploymentError> = Vec::new(),
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RestoreResult {
    Data(Box<data::Restored>),
    Hosted(Box<hosted::Restored>),
    #[display("Gave up the restore of {instance}. It stays on {server}\n")]
    Withdrawn {
        instance: Name,
        server: String,
    },
}

impl Restored {
    pub fn into_failures(self) -> Vec<DeploymentError> { iter::chain(self.result.missed(), self.unsettled()).collect() }

    fn unsettled(self) -> impl Iterator<Item = DeploymentError> { self.applied.into_iter().flat_map(|applied| applied.outcome.into_errors()).chain(self.unstarted) }
}

impl RestoreResult {
    fn missed(&self) -> Vec<DeploymentError> { if let Self::Data(restored) = self { restored.missed().collect() } else { Vec::new() } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "WithdrawnData")]
pub struct DataOutcome {
    pub data: Data,
    pub on: ComputeTarget,
    pub owners: BTreeSet<Address>,
    pub outcome: RestoreOutcome,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Forgotten {
    pub environment: Name,
    pub id: Uuid,
    pub removed: Vec<FormerData>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Retention {
    #[display("keeps what a restore replaced until {_0}. `backup forget` removes it after that")]
    Former(#[schemars(with = "String")] Timestamp),
    #[display("is the source of an unfinished restore. Repeat its `backup restore` with the instance declared, or give it up with `--withdraw`")]
    Source,
    #[display("is part of an unfinished restore. Repeat its `backup restore`, or give it up with `--withdraw`")]
    Restoring,
    #[display("was lost with its machine or partly overwritten by a restore, and waits for its archive. Run `backup restore` first")]
    Lost,
}

// --- [PROCEDURE]

struct Advanced {
    ended: Option<CompletedRestore> = None,
    applied: Option<Applied> = None,
    failed: Option<DeploymentError> = None,
}

pub(super) struct Open<'state, Work: Resource<Infrastructure>> {
    pub(super) address: &'state Address,
    pub(super) request: &'state Request<Infrastructure>,
    pub(super) work: &'state Work,
    stage: Work::Receipt,
}

impl<'state, Work: Resource<Infrastructure, Receipt: RecoveryStage>> Open<'state, Work> {
    fn all(state: &'state Snapshot) -> impl Iterator<Item = Self> {
        state.records.iter().filter_map(|(address, record)| {
            let request = record.open()?;
            let (work, stage) = (request.work_of::<Work>()?, request.receipt_of::<Work>().cloned().unwrap_or(Work::Receipt::FIRST));
            let withdrawn = request.withdrawal().and_then(|withdrawal| stage.clone().withdrawn(withdrawal));
            Some(Self { address, request, work, stage: withdrawn.unwrap_or(stage) })
        })
    }

    pub(super) fn of(state: &'state Snapshot) -> Option<Self> { Self::all(state).next() }
}

impl<'state> Open<'state, Restoration> {
    fn on(machine: &Machine, state: &'state Snapshot) -> Option<Self> { Self::of(state).filter(|open| open.work.without(&open.stage, &machine.id, state).is_some()) }
}

// --- [CUTOVER]

struct Machines<'held> {
    claimed: Claimed<'held>,
    state: &'held Snapshot,
    engines: BTreeMap<&'held Name, OnceCell<ProjectClient>>,
}

impl<'held> Machines<'held> {
    fn new(claimed: Claimed<'held>, state: &'held Snapshot) -> Self {
        let machines = state.declared.as_deref().into_iter().chain([claimed.environment]).flat_map(|environment| &environment.machines);
        Self { claimed, state, engines: machines.map(|machine| (machine.id.name(), OnceCell::new())).collect() }
    }

    async fn docker(&self, machine: &Name) -> Result<&ProjectClient, DeploymentError> {
        let engine = self.engines.get(machine).ok_or_else(|| DeploymentError::refused(machine, "is neither declared nor recorded"))?;
        engine.get_or_try_init(async || self.claimed.docker_on(machine, self.state).await).await
    }
}

pub(super) struct Cutover<'held> {
    work: &'held Restoration,
    placement: &'held Intent,
    writers: Writers,
    machines: Machines<'held>,
    archives: OnceLock<Archives<'held>>,
    reviewed: OnceCell<()>,
    paused: OnceCell<Pause>,
}

impl<'held> Cutover<'held> {
    fn new(claimed: Claimed<'held>, state: &'held Snapshot, placement: &'held Intent, work: &'held Restoration) -> Self {
        let writers = Writers::for_data(state, &placement.dependencies, &work.owners(), work.duties());
        Self { work, placement, writers, machines: Machines::new(claimed, state), archives: OnceLock::new(), reviewed: OnceCell::new(), paused: OnceCell::new() }
    }

    fn archives(&self) -> &Archives<'held> { self.archives.get_or_init(|| Archives::resuming(&self.machines.claimed, self.machines.state, &self.work.store)) }

    async fn finished(&self) {
        let engines = self.machines.engines.values().filter_map(OnceCell::get).map(|docker| docker.finished());
        tokio::join!(OptionFuture::from(self.archives.get().map(Archives::finished)), join_all(engines));
    }

    // --- [PROGRAMS]

    async fn pause(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, pause: &Pause, stage: impl FnOnce(Pause) -> RestoreStage) -> Result<Pause, DeploymentError> {
        let pausing = async || {
            let writers = step.bounded(self.machines.claimed.observe_writers(&self.writers, pause.writers.clone())).await??;
            let paused = Pause { writers, deploys: self.deploys() };
            if paused != *pause {
                step.submit(stage(paused.clone())).await?;
            }
            step.bounded(self.machines.claimed.stop_writers(&paused.writers)).await??;
            Ok::<_, DeploymentError>(paused)
        };
        self.paused.get_or_try_init(pausing).await.cloned()
    }

    fn waiting(&self) -> BTreeSet<Address> { writers::waiting(&self.machines.claimed.state(), &self.placement.dependencies).into_keys().collect() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANS]

impl Operator<'_> {
    pub async fn restore(&self, selection: RestoreSelection, keep_until: Option<Timestamp>, unsent: BTreeSet<String>) -> Result<Restore, DeploymentError> {
        let state = &self.state().await?;
        let hosted = async |instance: Name, point: Point| {
            let plan = self.run.bounded(async || self.restore_hosted(state, &instance, point, unsent.clone()).await).await?;
            let unkept = || DeploymentError::refused(&instance, "runs at a supplier, which keeps the former server by itself. Leave out `--keep-until`");
            keep_until.is_none().ok_or_else(unkept).map(|()| Restore::Hosted(Box::new(plan)))
        };
        let (scope, point) = match selection {
            RestoreSelection::Pending if lost_machine::Awaited::of(state).is_empty() => (RestoreScope::Databases, RestorePoint::Archive(Selection::Latest)),
            RestoreSelection::Pending => (RestoreScope::MachineRecovery, RestorePoint::Archive(Selection::Latest)),
            RestoreSelection::Data { data, point } => (RestoreScope::Selected(data.stored(state)?), point),
            RestoreSelection::Backup { instance, id } => return hosted(instance, Point::Backup(id)).await,
            RestoreSelection::Server { instance, target } if !state.is_hosted(&instance) => (RestoreScope::Server(instance.into()), RestorePoint::Instant(target)),
            RestoreSelection::Server { instance, target: Target::Instant { at, timeline: None } } => return hosted(instance, Point::Time(at)).await,
            RestoreSelection::Server { instance, target } => {
                let reason = match target {
                    Target::Instant { .. } => "runs at a supplier, which follows one timeline. Leave out `--timeline`",
                    Target::Newest | Target::Position(_) => "runs at a supplier, which restores a server to a time or from one of its own backups. State one of them",
                };
                return Err(DeploymentError::refused(instance, reason));
            }
        };
        Box::pin(self.restore_data(state, scope, point, keep_until, unsent)).await.map(|plan| Restore::Data(Box::new(plan)))
    }

    pub async fn withdrawal(&self, instance: Option<&Name>) -> Result<Withdrawal, DeploymentError> {
        let state = self.state().await?;
        let open = Open::<Restoration>::of(&state).filter(|open| instance.is_none_or(|instance| open.work.scope == RestoreScope::Server(instance.clone().into())));
        let (id, remains) = match (open, instance) {
            (Some(open), _) => (open.work.id, open.remains(&state)),
            (None, Some(instance)) => hosted::remains(&state, instance)?,
            (None, None) => return Err(DeploymentError::refused(self.name(), "has no open restore of archives to give up. Name a hosted service to give up its restore")),
        };
        Ok(Withdrawal { id, backend: self.document.backend.clone(), environment: self.name().clone(), remains })
    }

    pub async fn former_data(&self, id: Uuid) -> Result<FormerContents, DeploymentError> {
        let state = self.state().await?;
        let former = former(&state).find(|former| former.id == id).ok_or_else(|| DeploymentError::refused(id, "has no retained former data"))?;
        (!former.retained.is_empty()).then_some(former).ok_or_else(|| DeploymentError::refused(id, "its former data is in archives, which expire on their own"))
    }
}

fn address(restore: Uuid) -> Address { Address::from(Segment::Backup).child(Segment::Order(restore)) }

fn backup_scope() -> Scope { Scope::write([Address::from(Segment::Backup)]) }

// --- [EXECUTION]

impl Operator<'_> {
    async fn carry_out(&self, work: &Restoration, is_requested: bool) -> Result<Restored, DeploymentError> {
        let restarted = OnceCell::new();
        let restart = async || {
            restarted.get_or_init(async || self.restart(work).await).await;
        };
        let (mut begins, mut failed, mut activated) = (is_requested, None::<DeploymentError>, None);
        let ended = loop {
            match Box::pin(self.turn(work, begins, &restart)).await {
                Ok(Advanced { ended: None, applied, failed: failure }) => (begins, failed, activated) = (false, failed.or(failure), activated.or(applied)),
                Ok(Advanced { ended: Some(CompletedRestore { writes, withdrawn: Some(reason), .. }), .. }) if is_requested && writes.is_empty() =>
                    break Err(failed.unwrap_or_else(|| DeploymentError::refused(work.title(), reason))),
                Ok(Advanced { ended: Some(completed), applied, .. }) => break Ok((RestoreResult::Data(Box::new(data::Restored::new(work, completed))), activated.or(applied))),
                Err(failure) => break Err(if let Some(first) = failed { first.cleanup(failure) } else { failure }),
            }
        };
        restart().await;
        let unstarted = restarted.into_inner().unwrap_or_default();
        match ended {
            Ok((result, applied)) => {
                let waiting = applied.iter().filter_map(|applied| applied.outcome.withheld().next()).map(|_| DeploymentError::unresolved("restored app activation"));
                let unstarted = iter::chain(unstarted, waiting).collect();
                Ok(Restored { result, applied, unstarted })
            }
            Err(failure) => DeploymentError::cleaned(Err(failure), DeploymentError::all(unstarted)),
        }
    }

    async fn turn(&self, work: &Restoration, begins: bool, restart: &impl AsyncFn()) -> Result<Advanced, DeploymentError> {
        let (state, address, command) = (self.state().await?, address(work.id), format!("backup restore {} {}", self.name(), work.id));
        let seen = state.record(&address);
        if let ended @ Some(_) = ended(work, seen, begins)? {
            return Ok(Advanced { ended, .. });
        }
        let stage = Open::<Restoration>::of(&state).filter(|open| open.work.id == work.id).map_or(RestoreStage::FIRST, |open| open.stage);
        let Some(server) = work.unclaimed(&stage, &state) else {
            return self.overlapping(self.scope(work, &stage, &state), command, async |review| Box::pin(self.advance(work, seen, review)).await).await;
        };
        if stage.finishes_alone() {
            restart().await;
        }
        let (next, failed) = match server.advance(self, &state, &stage).await {
            Err(failure) if failure.class() != FailureClass::Retry && !self.run.is_interrupted() => match stage.clone().undo(Cause::Failed(&failure)) {
                Undo::Stage(undoing) => (Next::Stage(undoing), Some(failure)),
                Undo::Nothing | Undo::Irreversible => return Err(failure),
            },
            next => (next?, None),
        };
        let entering = async |claimed: &Claimed<'_>| {
            let recording = claimed.claim.record(&address, |record| record.stage::<RestoreStage>().filter(|current| *current == stage).map_or_default(|_| enter(record, next)));
            Ok(recording.await?)
        };
        self.claimed(backup_scope(), command, entering).await.map(|()| Advanced { failed, .. })
    }

    async fn advance(&self, work: &Restoration, seen: Option<&Record<Infrastructure>>, review: Review<'_>) -> Result<Advanced, DeploymentError> {
        let (address, state) = (address(work.id), review.state());
        state.require_idle(self.name(), Some(&address))?;
        self.require_only(&state, Some(work.id))?;
        if state.record(&address) != seen {
            return Ok(Advanced { .. });
        }
        let open = Open::<Restoration>::of(&state);
        open.as_ref().is_none_or(|open| work.revises(open)).ok_or_else(|| DeploymentError::refused(work.title(), "went on with other changes than the plan. Preview it again"))?;
        let placement = state.intent(self)?;
        let claimed = Claimed::new(self, review.claim());
        let cutover = Cutover::new(claimed, &state, &placement, work);
        let is_due = |stage: &RestoreStage, state: &Snapshot| work.unclaimed(stage, state).is_none() && self.scope(work, stage, state).excess(claimed.claim.scope()).is_none();
        let advancing = async {
            if open.is_none() {
                self.run.bounded(async || cutover.review().await).await?;
            }
            review.accept().await?;
            let change = Change { conflict: Conflict::Amend, within: None, ..state.change(address.clone(), Action::Run, work.clone().into()) };
            let performing = Executor { claimed: claimed.context(), .. }.perform(change, async |step| {
                let command = async |step: &mut Step<'_, Infrastructure, DeploymentError>, stage: RestoreStage| {
                    if is_due(&stage, &claimed.state()) {
                        return Box::pin(cutover.perform(step, stage)).await;
                    }
                    Ok(Next::Wait { stage, until: Until::NextRun, reason: "its next part needs another claim, or none".to_owned() })
                };
                Ok(Outputs::of::<Restoration>(step.proceed(RestoreStage::FIRST, command, RecoveryStage::undo).await?))
            });
            let performed = performing.await;
            match (Open::<Restoration>::of(&claimed.state()).map(|open| open.stage), performed) {
                (None, performed) => Ok(Advanced { failed: performed.err(), .. }),
                (Some(RestoreStage::Activating { owners, completed }), _) => {
                    let applied = Box::pin(claimed.recover(&owners)).await?;
                    if applied.as_ref().is_some_and(|applied| !applied.outcome.is_complete()) {
                        return Ok(Advanced { ended: Some(completed), applied, .. });
                    }
                    claimed.claim.record(&address, |record| enter(record, work.conclusion(BTreeSet::new(), completed))).await?;
                    Ok(Advanced { applied, .. })
                }
                (Some(_), Err(failure)) if failure.awaited().is_none() || self.run.is_interrupted() => Err(failure),
                (Some(_), _) => Ok(Advanced { .. }),
            }
        };
        self.run.settling(Box::pin(advancing), cutover.finished()).await
    }

    async fn restart(&self, work: &Restoration) -> Vec<DeploymentError> {
        let restarting = async || {
            let state = self.state().await?;
            let Some(record) = state.record(&address(work.id)) else { return Ok(Vec::new()) };
            let dependencies = state.intent(self)?.dependencies;
            let deploying = if let Some(RestoreStage::Activating { owners, .. }) = record.stage() { owners } else { BTreeSet::new() };
            let owners = writers_for(&state, &dependencies, &work.owners()).into_keys().filter(|owner| !deploying.contains(owner)).collect();
            self.settle_apps(&owners).await
        };
        let restarted = OptionFuture::from((!self.run.is_interrupted()).then(|| Box::pin(restarting()))).await;
        restarted.map_or_default(|started| started.unwrap_or_else(|failure| vec![failure]))
    }

    // --- [CLAIMS]

    fn scope(&self, work: &Restoration, stage: &RestoreStage, state: &Snapshot) -> Scope {
        if !stage.has_paused() && !matches!(stage, RestoreStage::Activating { .. }) {
            return backup_scope().reading(work.reads(state).iter().map(claimed));
        }
        let operated = work.operates(stage, state);
        if operated.is_empty() {
            return environment_scope();
        }
        let machines = self.environment.machines.iter().map(|machine| &machine.id).chain(state.hosts.keys()).chain(state.conditions.keys()).map(Address::from);
        let apps = self.document.apps.iter().map(|app| Address::from(&app.id)).chain(state.replicas.keys().map(Address::owner));
        let servers = state.services.instances.keys().map(|instance| state.services.address(instance));
        Scope::everything().except(machines.chain(apps).chain(servers).filter(|address| !operated.contains(address)).map(|other| other.operation()))
    }

    fn require_only(&self, state: &Snapshot, own: Option<Uuid>) -> Result<(), DeploymentError> {
        let next = format_args!("is unfinished. Repeat its `backup restore` command, apply its saved plan, or give it up with `backup restore {} --withdraw`", self.name());
        Open::<Restoration>::all(state).find(|open| Some(open.work.id) != own).map_or(Ok(()), |other| Err(DeploymentError::refused(other.work.title(), next)))
    }
}

fn ended(work: &Restoration, record: Option<&Record<Infrastructure>>, begins: bool) -> Result<Option<CompletedRestore>, DeploymentError> {
    let refuse = |reason: &str| Err(DeploymentError::refused(work.title(), reason));
    let latest = record.and_then(|record| record.latest.as_ref()).map(|latest| &latest.state);
    match (record.and_then(|record| record.current.as_ref()), latest) {
        (_, Some(State::Open(_))) => Ok(None),
        (_, Some(State::Completed { .. })) => refuse("its former data was already removed"),
        (Some(done), _) if !begins || done.work_of::<Restoration>() == Some(work) => Ok(done.outputs_of::<Restoration>().cloned()),
        (Some(_), _) => refuse("a different restore already completed under this ID"),
        (None, Some(State::Rejected { reason, .. })) if !begins => Ok(Some(CompletedRestore { withdrawn: Some(reason.clone()), .. })),
        (None, Some(State::Rejected { .. })) if work.entries.iter().any(|entry| !entry.former_archives.is_empty()) => refuse("writers resumed after the restore was rejected. Plan the restore again"),
        (None, _) if begins => Ok(None),
        (None, _) => refuse("is no longer open"),
    }
}

// --- [ENDING]

impl Operator<'_> {
    async fn give_up(&self, id: Uuid) -> Result<Restored, DeploymentError> {
        let state = self.state().await?;
        let open = Open::<Restoration>::of(&state)
            .filter(|open| open.work.id == id)
            .ok_or_else(|| DeploymentError::refused(self.name(), format_args!("restore {id} is no longer open. Preview giving it up again")))?;
        if open.stage.finishes_alone()
            && open.work.unclaimed(&open.stage, &state).is_none()
            && let Err(failure) = Box::pin(self.turn(open.work, false, &async || ())).await
        {
            tracing::warn!(error = %failure, "the restore cannot end on its own, so what fails is left out now");
        }
        if Open::<Restoration>::of(&self.state().await?).is_some_and(|open| open.work.id == id) {
            self.withdraw_restore(id, "an operator gave it up".to_owned()).await?;
        }
        Box::pin(self.carry_out(open.work, false)).await
    }

    async fn withdraw_restore(&self, id: Uuid, reason: String) -> Result<(), DeploymentError> {
        let withdrawing = async |claimed: &Claimed<'_>| claimed.record_withdrawal::<Restoration>(&address(id), reason).await;
        self.claimed(backup_scope(), format!("backup restore {} --withdraw", self.name()), withdrawing).await
    }

    async fn finish_restore(&self, is_due: impl Fn(&RestoreStage) -> bool) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let Some(open) = Open::<Restoration>::of(&state).filter(|open| open.stage.finishes_alone() && is_due(&open.stage)) else { return Ok(()) };
        let restored = match Box::pin(self.carry_out(open.work, false)).await {
            Ok(restored) => restored,
            Err(failure) if self.run.is_interrupted() => return Err(failure),
            Err(failure) => {
                let is_held = Open::<Restoration>::of(&self.state().await?).is_some_and(|open| is_due(&open.stage));
                (!is_held).ok_or_else(|| failure.clone())?;
                tracing::warn!(error = %failure, "a restore lets its programs run again, and the next run removes what it left on its machines");
                return Ok(());
            }
        };
        restored.result.missed().into_iter().for_each(|missed| tracing::warn!(error = %missed, "a restore ended without all of its data"));
        DeploymentError::all(restored.unsettled())
    }

    pub(crate) async fn continue_restores(&self) -> Result<(), DeploymentError> {
        let ended = [self.finish_restore(|_| true).await, self.finish_copy().await, self.finish_hosted_restores().await];
        DeploymentError::collected(ended)
    }

    pub(crate) async fn finish_restores(&self) -> Result<(), DeploymentError> { self.finish_restore(RestoreStage::has_paused).await }

    // --- [DEPARTURE]

    pub(crate) async fn withdraw_restores(&self, machine: &Machine) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let Some(open) = Open::on(machine, &state) else { return Ok(()) };
        let leaving = (!state.target(machine).accepts_work()).then(|| {
            self.claimed(backup_scope(), format!("end the restore on {}", machine.id), async |claimed| {
                let state = claimed.state();
                let Some(open) = Open::on(machine, &state).filter(|_| !state.target(machine).accepts_work()) else { return Ok(()) };
                if !open.stage.finishes_alone() {
                    return claimed.record_withdrawal::<Restoration>(open.address, format!("{} leaves service, and it holds data of the restore", machine.id)).await;
                }
                let without = |stage: RestoreStage| Ok::<_, Fault>(open.work.without(&stage, &machine.id, &state).unwrap_or(stage));
                let revised = claimed.claim.record(open.address, |record| record.revise(without)).await?;
                revised.map_err(|fault| DeploymentError::refused(open.address, format_args!("cannot go on without {}, as {fault}", machine.id)))
            })
        });
        OptionFuture::from(leaving).await.transpose()?;
        Err(DeploymentError::waiting(format_args!("{} on it ends first", open.work.title())))
    }
}

impl Claimed<'_> {
    async fn record_withdrawal<Work>(&self, address: &Address, reason: String) -> Result<(), DeploymentError>
    where Work: Resource<Infrastructure, Receipt: Stage<Infrastructure> + RecoveryStage> {
        let is_open = Open::<Work>::all(&self.state()).any(|open| open.address == address);
        is_open.ok_or_else(|| DeploymentError::refused(address, "has ended meanwhile, so there is nothing left to give up"))?;
        let withdrawn = self.claim.record(address, |record| record.withdraw(reason, <Work::Receipt as RecoveryStage>::undo::<DeploymentError>)).await?;
        withdrawn.map_err(|fault| DeploymentError::refused(address, format_args!("cannot be given up, as {fault}")))
    }
}

pub(crate) fn activated(state: &mut Snapshot, is_left: impl Fn(&Address) -> bool) {
    let activating = state.records.values_mut().filter_map(|record| {
        let Some(RestoreStage::Activating { owners, completed }) = record.stage() else { return None };
        let work = record.open()?.work_of::<Restoration>()?;
        let is_over = work.with(&completed.writes, RestoreOutcome::Lost).next().is_none() && !owners.iter().any(&is_left);
        let next = is_over.then(|| work.conclusion(BTreeSet::new(), completed))?;
        Some((record, next))
    });
    activating.for_each(|(record, next)| enter(record, next));
}

fn enter(record: &mut Record<Infrastructure>, next: Next<RestoreStage, CompletedRestore>) {
    match next {
        Next::Stage(stage) | Next::Wait { stage, .. } => record.revise(|_: RestoreStage| Ok::<_, Fault>(stage)).unwrap_or_default(),
        Next::Complete(completed) => record.complete(Outputs::of::<Restoration>(completed)),
        Next::Undone { reason } => record.reject(reason),
    }
}

// --- [QUESTIONS]

fn completed(state: &Snapshot) -> impl Iterator<Item = (Timestamp, &Restoration, &CompletedRestore)> {
    state.records.values().filter_map(|record| {
        let request = record.current.as_ref()?;
        Some((request.ended()?, request.work_of::<Restoration>()?, request.outputs_of::<Restoration>()?))
    })
}

fn former(state: &Snapshot) -> impl Iterator<Item = FormerContents> { completed(state).map(|(_, work, completed)| work.former(completed)) }

pub(crate) fn is_open(state: &Snapshot, restore: Uuid) -> bool { state.open(&address(restore)).is_some() }

pub(super) fn require_settled(state: &Snapshot, data: &Data) -> Result<(), DeploymentError> {
    let is_unsettled = |(work, left): &(&Restoration, BTreeMap<usize, Write>)| work.with(left, RestoreOutcome::Unreached).any(|(_, entry)| entry.data == *data);
    let unsettled = data.machine(state).ok().and_then(|machine| exchange::unsettled(state, state, machine).find(is_unsettled));
    unsettled.map_or(Ok(()), |(Restoration { id, .. }, _)| {
        Err(DeploymentError::refused(data, format_args!("was out of reach when restore {id} ended. Archive it once its machine is back in service, which settles the contents it has")))
    })
}

pub(crate) fn paused(state: &Snapshot) -> BTreeSet<Address> { Open::<Restoration>::of(state).filter(|open| open.stage.has_paused()).map_or_default(|open| open.work.owners()) }

pub(crate) fn unrelayed(state: &Snapshot) -> BTreeSet<Database> {
    let left = completed(state).flat_map(|(ended, _, completed)| completed.unrelayed.iter().filter(move |database| !data::is_restored_since(state, ended, |data| data.holds(database))));
    left.cloned().chain(lost_machine::Awaited::of(state).databases(state)).collect()
}

pub(crate) fn retaining(state: &Snapshot) -> BTreeMap<Address, Retention> {
    let (now, awaited) = (Timestamp::now(), lost_machine::Awaited::of(state));
    let former = former(state).filter(|former| former.keep_until > now);
    let former = former.flat_map(|former| former.retained.into_iter().filter_map(move |data| Some((data.data.instance()?.clone(), Retention::Former(former.keep_until)))));
    let restoring = Open::<Restoration>::of(state).into_iter().flat_map(|open| &open.work.entries).collect::<Vec<_>>();
    let open = restoring.iter().filter_map(|entry| Some((entry.data.instance()?.clone(), Retention::Restoring)));
    let servers = former.chain(open).flat_map(|(instance, retention)| {
        let storage = state.service_volumes(&instance).flat_map(|volume| iter::once(volume.owner()).chain(volume.filesystem()));
        iter::once(state.services.address(&instance)).chain(storage).map(move |address| (address, retention)).collect::<Vec<_>>()
    });
    let owned = restoring.iter().filter_map(|entry| entry.data.owner()).map(|owner| (owner.clone(), Retention::Restoring));
    let sources = hosted::sources(state).into_iter().map(|server| (server, Retention::Source));
    let lost = awaited.owners().map(|owner| (owner.clone(), Retention::Lost));
    servers.chain(owned).chain(sources).chain(lost).into_grouping_map().max().into_iter().collect()
}

// --- [TEXT]

impl fmt::Display for Withdrawal {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { id, environment, remains, .. } = self;
        match remains {
            Remains::Data { outcomes } => {
                writeln!(out, "Give up restore {id} in {environment}. Afterwards:")?;
                outcomes.iter().try_for_each(|entry| entry.fmt(out))
            }
            Remains::Hosted { instance, point, source, replacements } => {
                writeln!(out, "Give up the restore of {instance} of {environment} to {point}\n  {source} goes on serving {instance}")?;
                if replacements.is_empty() {
                    writeln!(out, "  Delete the replacement, if its supplier made one")
                } else {
                    writeln!(out, "  Delete {} at its supplier", replacements.iter().format(", "))
                }
            }
        }
    }
}

impl fmt::Display for DataOutcome {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { writeln!(out, "  {} on {} {}", self.data, self.on, self.outcome) }
}

impl fmt::Display for Restored {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.result)?;
        self.applied.iter().try_for_each(|applied| write!(out, "{applied}"))?;
        self.unstarted.iter().try_for_each(|failure| writeln!(out, "  Does not run again yet: {failure}"))
    }
}

impl fmt::Display for FormerContents {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Former data from {} in {} can be removed after {}", self.id, self.environment, self.keep_until)?;
        self.retained.iter().try_for_each(|former| writeln!(out, "  {} at {}", former.data, former.location))
    }
}

impl fmt::Display for Forgotten {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Removed former data of restore {} in {}", self.id, self.environment)?;
        self.removed.iter().try_for_each(|former| writeln!(out, "  {} at {}", former.data, former.location))
    }
}
