use core::ops::ControlFlow;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::OnceLock;

use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::daemon::HostDuty;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_backup::Selection;
use zirbana_docker::ProjectClient;
use zirbana_managed_databases::servers::Point;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::ServicePlacement;
use zirbana_postgres::pgbackrest::Target;
use zirbana_provisioning::errors::{ChangeError, Fault};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Change};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Stage, Until};
use zirbana_provisioning::record::{Record, Request};
use zirbana_provisioning::resources::Resource;
use zirbana_state::Scope;

use self::data::RestorePoint;
use super::writers::{self, Writers, writers_for};
use super::{Archives, lost_machine, refused};
use crate::changes::execution::Executor;
use crate::definition::disclosure::Withheld;
use crate::definition::target::placement;
use crate::operator::{Claimed, Operator, Review};
use crate::releases::Applied;
use crate::state::availability::Vacancy;
use crate::state::work::Infrastructure;
use crate::state::work::continuity::{Data, Database, FormerData, Pause, RecoveryStage, Restoration, RestoreOutcome, RestorePhase, RestoreScope, RestoreStage, Selector};
use crate::state::work::recovery::ServerReturn;
use crate::state::{Snapshot, claimed, environment_scope};
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

pub mod data;
mod exchange;
pub mod hosted;
pub mod server;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SELECTION]

#[derive(Debug, Clone)]
pub enum RestoreSelection {
    Pending,
    Archive { data: Selector, archive: Selection },
    Instant { data: Selector, target: Target },
    Server { instance: Name, target: Target },
    Backup { instance: Name, id: String },
}

// --- [PLANS]

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Restore {
    Data(Box<Restoration>),
    Server(Box<ServerReturn>),
    Hosted(Box<hosted::Restoration>),
}

impl Restore {
    pub const fn environment(&self) -> &Name {
        match self {
            Self::Data(plan) => &plan.environment.0,
            Self::Server(plan) => &plan.environment.0,
            Self::Hosted(plan) => &plan.environment,
        }
    }

    const fn backend(&self) -> &Name {
        match self {
            Self::Data(plan) => &plan.backend.0,
            Self::Server(plan) => &plan.backend.0,
            Self::Hosted(plan) => &plan.backend,
        }
    }

    pub async fn apply(self, operator: &Operator<'_>) -> Result<Restored, DeploymentError> {
        operator.require_own(self.backend(), self.environment())?;
        match self {
            Self::Data(plan) => {
                Archives::at(operator, &operator.state().await?, &plan.store)?;
                operator.carry_out(plan.as_ref(), true).await
            }
            Self::Server(plan) => {
                let returned = operator.carry_out(plan.as_ref(), true).await?;
                operator.follow_recoverability().await;
                Ok(returned)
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
    Server { instance: Name, machine: Name, keeps_recovered: bool },
    Hosted { instance: Name, point: Point, source: String, replacements: BTreeSet<String> },
}

impl Withdrawal {
    pub async fn apply(self, operator: &Operator<'_>) -> Result<Restored, DeploymentError> {
        operator.require_own(&self.backend, &self.environment)?;
        match &self.remains {
            Remains::Data { .. } => operator.give_up::<Restoration>(self.id).await,
            Remains::Server { .. } => operator.give_up::<ServerReturn>(self.id).await,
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
            let is_removed = state.record(&address(self.id)?).is_some_and(|record| record.removed().is_some());
            match completed::<Restoration>(&state).find(|(_, work, _)| work.id == self.id) {
                _ if is_removed => Ok(()),
                Some(_) => self.forget::<Restoration>(review).await,
                None => self.forget::<ServerReturn>(review).await,
            }
        });
        forgetting.await?;
        Ok(Forgotten { environment: self.environment, id: self.id, removed: self.retained })
    }

    async fn forget<Work: Procedure>(&self, review: Review<'_>) -> Result<(), DeploymentError> {
        let state = review.state();
        let (_, work, outputs) = completed::<Work>(&state).find(|(_, work, _)| work.id() == self.id).ok_or_else(|| refused(self.id, "has no retained former data"))?;
        (work.former(outputs, &state) == *self).ok_or_else(|| refused(self.id, "the plan names other former data than the restore kept. Plan its removal again"))?;
        (Timestamp::now() >= self.keep_until).ok_or_else(|| refused(self.id, format_args!("keeps its former data until {}", self.keep_until)))?;
        let claimed = review.accept().await?;
        work.forget(&claimed, &state, outputs).await?;
        let address = address(self.id)?;
        let removing = claimed.claim.record(&address, |record| {
            record.intend(&address, Request::new(Action::Remove, work.clone()))?;
            record.complete(Outputs::default());
            Ok::<_, ChangeError<Address>>(())
        });
        Ok(removing.await??)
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
    Server(Box<server::Returned>),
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
    fn missed(&self) -> Vec<DeploymentError> {
        match self {
            Self::Data(restored) => restored.missed().collect(),
            Self::Server(returned) => returned.missed().into_iter().collect(),
            Self::Hosted(_) | Self::Withdrawn { .. } => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "WithdrawnData")]
pub struct DataOutcome {
    pub data: Data,
    pub machines: BTreeSet<Name>,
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

pub(super) trait Procedure: Resource<Infrastructure, Receipt: Stage<Infrastructure> + RecoveryStage, Outputs: Clone> + Clone + PartialEq {
    // --- [REQUEST]

    fn id(&self) -> Uuid;

    fn title(&self) -> String;

    fn owners(&self) -> BTreeSet<Address>;

    fn duties(&self) -> Vec<(Name, HostDuty)>;

    fn reads(&self, state: &Snapshot) -> BTreeSet<Address>;

    fn is_repeatable(&self) -> bool { true }

    fn revises(&self, open: &Open<'_, Self>) -> bool { self == open.work }

    // --- [STAGES]

    fn operates(&self, stage: &Self::Receipt, state: &Snapshot) -> BTreeSet<Address>;

    fn without(&self, stage: &Self::Receipt, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Option<Self::Receipt>;

    fn deploying(_: &Self::Receipt) -> Option<(&BTreeSet<Address>, &Self::Outputs)> { None }

    // --- [EXECUTION]

    async fn begin_unclaimed(&self, _: &Operator<'_>, _: &Snapshot, _: &Self::Receipt) -> Result<(), DeploymentError> { Ok(()) }

    async fn review(&self, cutover: &Cutover<'_>) -> Result<(), DeploymentError>;

    async fn perform(&self, cutover: &Cutover<'_>, step: &mut Step<'_, Infrastructure, DeploymentError>, stage: Self::Receipt) -> Result<Next<Self::Receipt, Self::Outputs>, DeploymentError>;

    fn report(&self, result: Result<Self::Outputs, String>) -> RestoreResult;

    // --- [FORMER_DATA]

    fn former(&self, outputs: &Self::Outputs, state: &Snapshot) -> FormerContents;

    async fn forget(&self, claimed: &Claimed<'_>, state: &Snapshot, outputs: &Self::Outputs) -> Result<(), DeploymentError>;
}

#[expect(unevaluated_default_field_value, reason = "the default is the same for every kind of restore")]
struct Ended<Outputs> {
    result: Result<Outputs, String>,
    applied: Option<Applied> = None,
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
            let withdrawn = request.withdrawal.as_ref().and_then(|withdrawal| stage.clone().withdrawn(withdrawal));
            Some(Self { address, request, work, stage: withdrawn.unwrap_or(stage) })
        })
    }

    pub(super) fn of(state: &'state Snapshot) -> Option<Self> { Self::all(state).next() }
}

impl<'state, Work: Procedure> Open<'state, Work> {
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
        let engine = self.engines.get(machine).ok_or_else(|| refused(machine, "is neither declared nor recorded"))?;
        engine.get_or_try_init(async || self.claimed.docker_on(machine, self.state).await.map(|(_, docker)| docker)).await
    }
}

pub(super) struct Cutover<'held> {
    placement: &'held Intent,
    writers: Writers,
    machines: Machines<'held>,
    is_begun: bool,
    archives: OnceLock<Archives<'held>>,
    reviewed: OnceCell<()>,
    paused: OnceCell<Pause>,
}

impl<'held> Cutover<'held> {
    fn new(claimed: Claimed<'held>, state: &'held Snapshot, placement: &'held Intent, work: &impl Procedure, is_begun: bool) -> Self {
        let writers = Writers::for_data(state, &placement.dependencies, &work.owners(), work.duties());
        Self { placement, writers, machines: Machines::new(claimed, state), is_begun, archives: OnceLock::new(), reviewed: OnceCell::new(), paused: OnceCell::new() }
    }

    fn archives(&self, store: &Withheld<Store>) -> &Archives<'held> { self.archives.get_or_init(|| Archives::resuming(&self.machines.claimed, self.machines.state, store)) }

    async fn finished(&self) {
        if let Some(archives) = self.archives.get() {
            archives.finished().await;
        }
    }

    // --- [PROGRAMS]

    async fn pause<Receipt: Stage<Infrastructure>>(
        &self,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
        pause: &Pause,
        deploys: impl FnOnce() -> BTreeSet<Address>,
        stage: impl FnOnce(Pause) -> Receipt,
    ) -> Result<Pause, DeploymentError> {
        let pausing = async || {
            let writers = step.bounded(self.machines.claimed.observe_writers(&self.writers, pause.writers.clone())).await??;
            let paused = Pause { writers, deploys: deploys() };
            if paused != *pause {
                step.submit(stage(paused.clone())).await?;
            }
            step.bounded(self.machines.claimed.stop_writers(&paused.writers)).await??;
            Ok::<_, DeploymentError>(paused)
        };
        self.paused.get_or_try_init(pausing).await.cloned()
    }

    async fn resume(&self, pause: &Pause) -> Result<(), DeploymentError> {
        let waiting = self.waiting();
        self.machines.claimed.resume_writers(&pause.writers, |_, _, owner| waiting.contains(owner)).await
    }

    fn waiting(&self) -> BTreeSet<Address> { writers::waiting(&self.machines.claimed.state(), &self.placement.dependencies).into_keys().collect() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANS]

impl Operator<'_> {
    pub async fn restore(&self, selection: RestoreSelection, keep_until: Option<Timestamp>, unsent: BTreeSet<String>) -> Result<Restore, DeploymentError> {
        let state = &self.state().await?;
        let hosted = async |instance: Name, point: Point| {
            let planning = self.run.bounded(async || self.restore_hosted(state, &instance, point, unsent.clone()).await);
            planning.await.map(|plan| Restore::Hosted(Box::new(plan)))
        };
        let (scope, point) = match selection {
            RestoreSelection::Pending if lost_machine::Awaited::of(state).is_empty() => (RestoreScope::Databases, RestorePoint::Archive(Selection::Latest)),
            RestoreSelection::Pending => (RestoreScope::MachineRecovery, RestorePoint::Archive(Selection::Latest)),
            RestoreSelection::Archive { data, archive } => (RestoreScope::Selected(data), RestorePoint::Archive(archive)),
            RestoreSelection::Instant { data, target } => (RestoreScope::Selected(data), RestorePoint::Instant(target)),
            RestoreSelection::Backup { instance, id } => return hosted(instance, Point::Backup(id)).await,
            RestoreSelection::Server { instance, target } => {
                let instances = placement(self.document, self.environment, &state.native())?.resources.instances;
                let is_self_hosted = instances.iter().any(|placed| *placed.name() == instance && placed.hosting.engine() == Some(ServiceEngine::Postgres));
                let has_standbys = state.services.members(&instance).any(|server| server.member.slot.is_some());
                match target {
                    _ if Open::<ServerReturn>::of(state).is_some() || is_self_hosted && !has_standbys =>
                        return Box::pin(self.return_server(state, &instance, target, keep_until, unsent)).await.map(|plan| Restore::Server(Box::new(plan))),
                    _ if is_self_hosted => (RestoreScope::Server(instance.into()), RestorePoint::Instant(target)),
                    Target::Instant { at, timeline: None } if keep_until.is_none() => return hosted(instance, Point::Time(at)).await,
                    Target::Instant { .. } => return Err(refused(&instance, "runs at a supplier, which keeps the former server and follows one timeline. Leave out `--timeline` and `--keep-until`")),
                    Target::Newest | Target::Position(_) => return Err(refused(&instance, "runs at a supplier, which restores a server to a time or from one of its own backups. State one of them")),
                }
            }
        };
        Box::pin(self.restore_data(state, scope, point, keep_until, unsent)).await.map(|plan| Restore::Data(Box::new(plan)))
    }

    pub async fn withdrawal(&self, instance: Option<&Name>) -> Result<Withdrawal, DeploymentError> {
        let state = self.state().await?;
        let returning = Open::<ServerReturn>::of(&state).filter(|open| instance.is_none_or(|instance| *open.work.instance == *instance));
        let (id, remains) = match (returning, Open::<Restoration>::of(&state), instance) {
            (Some(open), ..) => (open.work.id, open.remains()?),
            (None, Some(open), None) => (open.work.id, open.remains(&state)),
            (None, None, None) => return Err(refused(self.name(), "has no open restore of archives to give up. Name a hosted service to give up its restore")),
            (None, _, Some(instance)) => hosted::remains(&state, instance)?,
        };
        Ok(Withdrawal { id, backend: self.document.backend.clone(), environment: self.name().clone(), remains })
    }

    pub async fn former_data(&self, id: Uuid) -> Result<FormerContents, DeploymentError> {
        let state = self.state().await?;
        let former = former::<Restoration>(&state).chain(former::<ServerReturn>(&state)).find(|former| former.id == id).ok_or_else(|| refused(id, "has no retained former data"))?;
        (!former.retained.is_empty()).then_some(former).ok_or_else(|| refused(id, "its former data is in archives, which expire on their own"))
    }
}

fn address(restore: Uuid) -> Result<Address, DeploymentError> { Ok(Address::from(Segment::Backup).child(Segment::Snapshot(Name::try_new(format!("restore-{restore}"))?))) }

fn backup_scope() -> Scope { Scope::write([Address::from(Segment::Backup)]) }

// --- [EXECUTION]

impl Operator<'_> {
    async fn carry_out<Work: Procedure>(&self, work: &Work, is_requested: bool) -> Result<Restored, DeploymentError> {
        let restarted = OnceCell::new();
        let restart = async || {
            restarted.get_or_init(async || self.restart(work).await).await;
        };
        let (mut begins, mut failed) = (is_requested, None::<DeploymentError>);
        let ended = loop {
            match Box::pin(self.turn(work, begins, &restart)).await {
                Ok(ControlFlow::Continue(failure)) => (begins, failed) = (false, failed.or(failure)),
                Ok(ControlFlow::Break(Ended { result: Err(reason), .. })) if is_requested => break Err(failed.unwrap_or_else(|| refused(work.title(), reason))),
                Ok(ControlFlow::Break(ended)) => break Ok(ended),
                Err(failure) => break Err(if let Some(first) = failed { first.cleanup(failure) } else { failure }),
            }
        };
        restart().await;
        let unstarted = restarted.into_inner().unwrap_or_default();
        match ended {
            Ok(Ended { result, applied }) => {
                let waiting = applied.iter().filter_map(|applied| applied.outcome.withheld().next()).map(|_| DeploymentError::Unresolved("restored app activation"));
                let unstarted = iter::chain(unstarted, waiting).collect();
                Ok(Restored { result: work.report(result), applied, unstarted })
            }
            Err(failure) => DeploymentError::cleaned(Err(failure), DeploymentError::all(unstarted)),
        }
    }

    async fn turn<Work: Procedure>(&self, work: &Work, begins: bool, restart: &impl AsyncFn()) -> Result<ControlFlow<Ended<Work::Outputs>, Option<DeploymentError>>, DeploymentError> {
        let state = self.state().await?;
        if let Some(ended) = ended(work, state.record(&address(work.id())?), begins)? {
            return Ok(ControlFlow::Break(ended));
        }
        let open = Open::<Work>::of(&state).filter(|open| open.work.id() == work.id());
        let (is_open, stage) = (open.is_some(), open.map_or(Work::Receipt::FIRST, |open| open.stage));
        let phase = stage.phase();
        let begun = (is_open && phase.begins_unclaimed).then_some(&stage);
        if begun.is_some() && phase.finishes_alone {
            restart().await;
        }
        match OptionFuture::from(begun.map(|stage| work.begin_unclaimed(self, &state, stage))).await.transpose() {
            Err(failure) if !phase.finishes_alone && failure.class() != FailureClass::Retry && !self.run.is_interrupted() => {
                let withdrawing = self.withdraw_restore::<Work>(work.id(), Report::new(&failure).to_string());
                match withdrawing.await {
                    Ok(()) => Ok(ControlFlow::Continue(Some(failure))),
                    Err(unrecorded) => Err(failure.cleanup(unrecorded)),
                }
            }
            Err(failure) => Err(failure),
            Ok(_) => {
                let command = format!("backup restore {} {}", self.name(), work.id());
                self.overlapping(self.scope(work, &stage, &state), command, async |review| Box::pin(self.advance(work, begins, begun, review)).await).await
            }
        }
    }

    async fn advance<Work: Procedure>(
        &self,
        work: &Work,
        begins: bool,
        begun: Option<&Work::Receipt>,
        review: Review<'_>,
    ) -> Result<ControlFlow<Ended<Work::Outputs>, Option<DeploymentError>>, DeploymentError> {
        let (address, state) = (address(work.id())?, review.state());
        state.require_idle(self.name(), Some(&address))?;
        self.require_only(&state, Some(work.id()))?;
        if let Some(ended) = ended(work, state.record(&address), begins)? {
            return Ok(ControlFlow::Break(ended));
        }
        let open = Open::<Work>::of(&state);
        open.as_ref().is_none_or(|open| work.revises(open)).ok_or_else(|| refused(work.title(), "went on with other changes than the plan. Preview it again"))?;
        let placement = placement(self.document, self.environment, &state.native())?;
        let claimed = Claimed::new(self, review.claim());
        let cutover = Cutover::new(claimed, &state, &placement, work, open.is_some());
        let is_due = |stage: &Work::Receipt| {
            let is_covered = self.scope(work, stage, &claimed.state()).excess(claimed.claim.scope()).is_none();
            is_covered && (!stage.phase().begins_unclaimed || begun == Some(stage))
        };
        let advancing = async {
            if open.is_none() {
                self.run.bounded(async || work.review(&cutover).await).await?;
            }
            review.accept().await?;
            let change = if open.is_some() {
                let amending = claimed.claim.record(&address, |record| record.amend(work.clone()).map(|open| open.resumed(address.clone())));
                amending.await?.map_err(|fault| refused(work.title(), format_args!("cannot go on, as {fault}")))?
            } else {
                state.change(address.clone(), Action::Run, work.clone().into())
            };
            let performing = Executor { claimed: claimed.context(), .. }.perform(Change { within: None, ..change }, async |step| {
                let command = async |step: &mut Step<'_, Infrastructure, DeploymentError>, stage: Work::Receipt| {
                    let next = if is_due(&stage) { Box::pin(work.perform(&cutover, step, stage)).await? } else { Next::Stage(stage) };
                    Ok::<_, DeploymentError>(match next {
                        Next::Stage(stage) if !is_due(&stage) => Next::Wait { stage, until: Until::NextRun, reason: "its next part needs another claim, or none".to_owned() },
                        next => next,
                    })
                };
                Ok(Outputs::of::<Work>(step.proceed(Work::Receipt::FIRST, command, RecoveryStage::undo).await?))
            });
            let failure = match performing.await {
                Ok(outputs) => {
                    let outputs = outputs.values_of::<Work>().cloned().ok_or_else(|| refused(work.title(), "recorded no result"))?;
                    return Ok(ControlFlow::Break(Ended { result: Ok(outputs), .. }));
                }
                Err(failure) => failure,
            };
            let state = claimed.state();
            match &Open::<Work>::of(&state) {
                None => Ok(ControlFlow::Continue(Some(failure))),
                Some(open) if let Some((owners, outputs)) = Work::deploying(&open.stage) => {
                    let applied = Box::pin(claimed.recover(owners)).await?;
                    if applied.as_ref().is_none_or(|applied| applied.outcome.is_complete()) {
                        claimed.claim.record(&address, |record| record.complete(Outputs::of::<Work>(outputs.clone()))).await?;
                    }
                    Ok(ControlFlow::Break(Ended { result: Ok(outputs.clone()), applied }))
                }
                Some(_) if failure.is_awaited() && !self.run.is_interrupted() => Ok(ControlFlow::Continue(None)),
                Some(_) => Err(failure),
            }
        };
        self.run.settling(Box::pin(advancing), cutover.finished()).await
    }

    async fn restart<Work: Procedure>(&self, work: &Work) -> Vec<DeploymentError> {
        let restarting = async || {
            let state = self.state().await?;
            let Some(record) = state.record(&address(work.id())?) else { return Ok(Vec::new()) };
            let dependencies = placement(self.document, self.environment, &state.native())?.dependencies;
            let deploying = record.open().and_then(|open| Work::deploying(open.receipt_of::<Work>()?)).map(|(owners, _)| owners);
            let owners = writers_for(&state, &dependencies, &work.owners()).into_keys().filter(|owner| deploying.is_none_or(|deploying| !deploying.contains(owner))).collect();
            self.settle_apps(&owners).await
        };
        let restarted = OptionFuture::from((!self.run.is_interrupted()).then(|| Box::pin(restarting()))).await;
        restarted.map_or_default(|started| started.unwrap_or_else(|failure| vec![failure]))
    }

    // --- [CLAIMS]

    fn scope<Work: Procedure>(&self, work: &Work, stage: &Work::Receipt, state: &Snapshot) -> Scope {
        if !stage.phase().has_paused && Work::deploying(stage).is_none() {
            return backup_scope().reading(work.reads(state).iter().map(claimed));
        }
        let operated = work.operates(stage, state);
        if operated.is_empty() {
            return environment_scope();
        }
        let machines = self.environment.machines.iter().map(|machine| &machine.id).chain(state.hosts.keys()).chain(state.conditions.keys()).map(Address::from);
        let apps = self.document.apps.iter().map(|app| Address::from(&app.id)).chain(state.replicas.keys().map(|process| process.root().clone().into()));
        let servers = state.services.instances.keys().map(|instance| state.services.address(instance));
        Scope::everything().except(machines.chain(apps).chain(servers).filter(|address| !operated.contains(address)).map(|other| other.operation()))
    }

    fn require_only(&self, state: &Snapshot, own: Option<Uuid>) -> Result<(), DeploymentError> {
        fn titles<Work: Procedure>(state: &Snapshot) -> impl Iterator<Item = (Uuid, String)> { Open::<Work>::all(state).map(|open| (open.work.id(), open.work.title())) }
        let other = titles::<Restoration>(state).chain(titles::<ServerReturn>(state)).find(|(id, _)| Some(*id) != own);
        let next = format_args!("is unfinished. Repeat its `backup restore` command, apply its saved plan, or give it up with `backup restore {} --withdraw`", self.name());
        other.map_or(Ok(()), |(_, title)| Err(refused(title, next)))
    }
}

fn ended<Work: Procedure>(work: &Work, record: Option<&Record<Infrastructure>>, begins: bool) -> Result<Option<Ended<Work::Outputs>>, DeploymentError> {
    let refuse = |reason: &str| Err(refused(work.title(), reason));
    let latest = record.and_then(|record| record.latest.as_ref()).map(|latest| latest.outcome.as_ref().map(|outcome| &outcome.result));
    match (record.and_then(|record| record.current.as_ref()), latest) {
        (_, Some(None)) => Ok(None),
        (_, Some(Some(Ok(_)))) => refuse("its former data was already removed"),
        (Some(done), _) if !begins || done.work_of::<Work>() == Some(work) => Ok(done.outputs_of::<Work>().map(|outputs| Ended { result: Ok(outputs.clone()), .. })),
        (Some(_), _) => refuse("a different restore already completed under this ID"),
        (None, Some(Some(Err(reason)))) if !begins => Ok(Some(Ended { result: Err(reason.clone()), .. })),
        (None, Some(Some(Err(_)))) if !work.is_repeatable() => refuse("writers resumed after the restore was rejected. Plan the restore again"),
        (None, _) if begins => Ok(None),
        (None, _) => refuse("is no longer open"),
    }
}

// --- [ENDING]

impl Operator<'_> {
    async fn give_up<Work: Procedure>(&self, id: Uuid) -> Result<Restored, DeploymentError> {
        let state = self.state().await?;
        let open = Open::<Work>::of(&state).filter(|open| open.work.id() == id).ok_or_else(|| refused(self.name(), format_args!("restore {id} is no longer open. Preview giving it up again")))?;
        let phase = open.stage.phase();
        if phase.finishes_alone
            && !phase.begins_unclaimed
            && let Err(failure) = Box::pin(self.turn(open.work, false, &async || ())).await
        {
            tracing::warn!(error = %Report::new(failure), "the restore cannot end on its own, so what fails is left out now");
        }
        if Open::<Work>::of(&self.state().await?).is_some_and(|open| open.work.id() == id) {
            self.withdraw_restore::<Work>(id, "an operator gave it up".to_owned()).await?;
        }
        Box::pin(self.carry_out(open.work, false)).await
    }

    async fn withdraw_restore<Work: Procedure>(&self, id: Uuid, reason: String) -> Result<(), DeploymentError> {
        let address = address(id)?;
        let withdrawing = self.claimed(backup_scope(), format!("backup restore {} --withdraw", self.name()), async |claimed| claimed.record_withdrawal::<Work>(&address, reason).await);
        withdrawing.await
    }

    async fn finish_due<Work: Procedure>(&self, is_due: impl Fn(RestorePhase) -> bool) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let Some(open) = Open::<Work>::of(&state).filter(|open| open.stage.phase().finishes_alone && is_due(open.stage.phase())) else { return Ok(()) };
        let restored = Box::pin(self.carry_out(open.work, false)).await?;
        restored.result.missed().into_iter().for_each(|missed| tracing::warn!(error = %Report::new(missed), "a restore ended without all of its data"));
        DeploymentError::all(restored.unsettled())
    }

    pub(crate) async fn continue_restores(&self) -> Result<(), DeploymentError> {
        let restored = self.finish_due::<Restoration>(|_| true).await;
        let returned = self.finish_due::<ServerReturn>(|_| true).await;
        let copied = self.finish_copy().await;
        DeploymentError::all([restored, returned, copied, self.finish_hosted_restores().await].into_iter().filter_map(Result::err))
    }

    pub(crate) async fn finish_restores(&self) -> Result<(), DeploymentError> {
        self.finish_due::<ServerReturn>(|phase| phase.has_paused).await?;
        self.finish_due::<Restoration>(|phase| phase.has_paused).await
    }

    // --- [DEPARTURE]

    pub(crate) async fn withdraw_restores(&self, machine: &Machine) -> Result<Vacancy, DeploymentError> {
        Ok([self.leave_restore::<ServerReturn>(machine).await?, self.leave_restore::<Restoration>(machine).await?].into_iter().collect())
    }

    async fn leave_restore<Work: Procedure>(&self, machine: &Machine) -> Result<Vacancy, DeploymentError> {
        let state = self.state().await?;
        let Some(open) = Open::<Work>::on(machine, &state) else { return Ok(Vacancy::Ready) };
        let leaving = (!state.availability(machine).accepts_work()).then(|| {
            self.claimed(backup_scope(), format!("end the restore on {}", machine.id), async |claimed| {
                let state = claimed.state();
                let Some(open) = Open::<Work>::on(machine, &state).filter(|_| !state.availability(machine).accepts_work()) else { return Ok(()) };
                if !open.stage.phase().finishes_alone {
                    return claimed.record_withdrawal::<Work>(open.address, format!("{} leaves service, and it holds data of the restore", machine.id)).await;
                }
                let without = |stage: Work::Receipt| Ok::<_, Fault>(open.work.without(&stage, &machine.id, &state).unwrap_or(stage));
                let revised = claimed.claim.record(open.address, |record| record.revise(without)).await?;
                revised.map_err(|fault| refused(open.address, format_args!("cannot go on without {}, as {fault}", machine.id)))
            })
        });
        let left = OptionFuture::from(leaving).await.transpose();
        Vacancy::unless_held(left.map(|_| Vacancy::Waiting { reason: format!("{} on it ends first", open.work.title()) }))
    }
}

impl Claimed<'_> {
    async fn record_withdrawal<Work>(&self, address: &Address, reason: String) -> Result<(), DeploymentError>
    where Work: Resource<Infrastructure, Receipt: Stage<Infrastructure> + RecoveryStage> {
        let is_open = Open::<Work>::all(&self.state()).any(|open| open.address == address);
        is_open.ok_or_else(|| refused(address, "has ended meanwhile, so there is nothing left to give up"))?;
        let withdrawn = self.claim.record(address, |record| record.withdraw(reason, <Work::Receipt as RecoveryStage>::undo::<DeploymentError>)).await?;
        withdrawn.map_err(|fault| refused(address, format_args!("cannot be given up, as {fault}")))
    }
}

pub(crate) fn activated(state: &mut Snapshot, is_left: impl Fn(&Address) -> bool) {
    let activating = state.records.values_mut().filter_map(|record| {
        let Some(RestoreStage::Activating { owners, completed }) = record.stage() else { return None };
        (completed.outcomes.values().all(|outcome| *outcome != RestoreOutcome::Lost) && !owners.iter().any(&is_left)).then_some((record, completed))
    });
    activating.for_each(|(record, completed)| record.complete(Outputs::of::<Restoration>(completed)));
}

// --- [QUESTIONS]

fn completed<Work: Procedure>(state: &Snapshot) -> impl Iterator<Item = (Timestamp, &Work, &Work::Outputs)> {
    state.records.values().filter_map(|record| {
        let request = record.current.as_ref()?;
        Some((request.outcome.as_ref()?.at, request.work_of::<Work>()?, request.outputs_of::<Work>()?))
    })
}

fn former<Work: Procedure>(state: &Snapshot) -> impl Iterator<Item = FormerContents> { completed::<Work>(state).map(|(_, work, outputs)| work.former(outputs, state)) }

pub(crate) fn paused(state: &Snapshot) -> BTreeSet<Address> {
    fn owners<Work: Procedure>(state: &Snapshot) -> BTreeSet<Address> { Open::<Work>::of(state).filter(|open| open.stage.phase().has_paused).map_or_default(|open| open.work.owners()) }
    &owners::<Restoration>(state) | &owners::<ServerReturn>(state)
}

pub(crate) fn unrelayed(state: &Snapshot) -> BTreeSet<Database> {
    let left = completed::<Restoration>(state)
        .flat_map(|(ended, _, result)| result.unrelayed.iter().filter(move |database| !data::is_restored_since(state, ended, |data| data.database() == Some(*database))));
    left.cloned().chain(lost_machine::Awaited::of(state).databases(state)).collect()
}

pub(crate) fn retaining(state: &Snapshot) -> BTreeMap<Address, Retention> {
    let (now, awaited) = (Timestamp::now(), lost_machine::Awaited::of(state));
    let former = former::<Restoration>(state).chain(former::<ServerReturn>(state)).filter(|former| former.keep_until > now);
    let former = former.flat_map(|former| former.retained.into_iter().filter_map(move |data| Some((data.data.instance()?.clone(), Retention::Former(former.keep_until)))));
    let restoring = Open::<Restoration>::of(state).into_iter().flat_map(|open| &open.work.entries).collect::<Vec<_>>();
    let open =
        restoring.iter().filter_map(|entry| entry.data.instance()).chain(Open::<ServerReturn>::of(state).map(|open| &open.work.instance.0)).map(|instance| (instance.clone(), Retention::Restoring));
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
            Remains::Server { instance, machine, keeps_recovered } => {
                writeln!(out, "Give up the recovery of {instance} in {environment}")?;
                if *keeps_recovered {
                    writeln!(out, "  {instance} keeps its recovered data. Programs that do not start again are left to `apply`, and the next base backup to its timer")
                } else {
                    writeln!(out, "  {instance} goes on with its present data on machine:{machine}")
                }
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
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "  {}", self.data)?;
        iter::zip(&self.machines, iter::once(" on ").chain(iter::repeat(", "))).try_for_each(|(machine, lead)| write!(out, "{lead}{machine}"))?;
        writeln!(out, " {}", self.outcome)
    }
}

impl fmt::Display for Restored {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.result)?;
        self.applied.iter().try_for_each(|applied| write!(out, "{applied}"))?;
        self.unstarted.iter().try_for_each(|failure| writeln!(out, "  Does not run again yet: {}", Report::new(failure)))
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
