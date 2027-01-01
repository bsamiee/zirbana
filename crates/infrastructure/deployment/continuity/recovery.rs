use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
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
use zirbana_postgres::backup::VerifiedRestore;
use zirbana_postgres::docker::{RecoveredLogins, RecoveryEnd};
use zirbana_postgres::pgbackrest::Target;
use zirbana_provisioning::errors::{ChangeError, Fault, StepError};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Change, Conflict};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Cause, Next, Stage, Undo, Until};
use zirbana_provisioning::record::{Record, Request, State};
use zirbana_provisioning::resources::Resource;
use zirbana_state::Scope;

use self::data::{RestorePoint, Restored};
use self::hosted::Restorable;
use super::Archives;
use super::writers::{Writers, writers_for};
use crate::changes::execution::Executor;
use crate::errors::failure::report;
use crate::operator::{Claimed, Operator, Review};
use crate::releases::Applied;
use crate::state::work::Infrastructure;
use crate::state::work::continuity::{CompletedRestore, Data, Database, FormerData, Pause, Restoration, RestoreOutcome, RestoreScope, RestoreStage, Selector, Write};
use crate::state::{Snapshot, claimed, environment_scope};
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

pub mod data;
mod exchange;
pub mod hosted;
pub(super) mod queues;
mod server;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PLANS]

#[derive(Debug, Clone)]
pub enum RestoreSelection {
    Pending,
    Data { data: Selector, point: RestorePoint },
    Server { instance: Name, target: Target },
    Backup { instance: Name, id: String },
}

#[report(derive_more::Display)]
#[serde(tag = "kind", content = "value")]
#[schemars(rename = "RestoreReport")]
pub enum RestorePlan {
    Data(Box<Restoration>),
    Hosted(Box<hosted::Restoration>),
    Withdrawal(Withdrawal),
    HostedWithdrawal(hosted::Withdrawal),
    HostedBackups(Restorable),
}

#[report]
#[serde(deny_unknown_fields)]
#[schemars(rename = "RestoreWithdrawal")]
pub struct Withdrawal {
    pub id: Uuid,
    pub environment: Name,
    pub outcomes: Vec<DataOutcome>,
}

impl Withdrawal {
    pub async fn apply(self, operator: &Operator<'_>) -> Result<Restored, DeploymentError> {
        operator.require_planned(&self.environment)?;
        let (Self { id, environment, .. }, state) = (self, operator.state().await?);
        let order = &address(id);
        let open = Open::<Restoration>::at(&state, order).ok_or_else(|| DeploymentError::refused(&environment, format_args!("restore {id} is no longer open. Preview giving it up again")))?;
        if open.stage.finishes_alone()
            && open.work.unclaimed(&open.stage, &state).is_none()
            && let Err(failure) = Box::pin(operator.turn(open.work, false, &async || ())).await
        {
            tracing::warn!(error = %failure, "the restore cannot end on its own, so what fails is left out now");
        }
        if Open::<Restoration>::at(&operator.state().await?, order).is_some() {
            let withdrawing = async |claimed: &Claimed<'_>| claimed.record_withdrawal::<Restoration>(order, "an operator gave it up".to_owned()).await;
            operator.claimed(backup_scope(), format!("backup restore {environment} --withdraw"), withdrawing).await?;
        }
        Box::pin(operator.carry_out(open.work, false)).await
    }
}

impl fmt::Display for Withdrawal {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Give up restore {} in {}. Afterwards:", self.id, self.environment)?;
        self.outcomes.iter().try_for_each(|entry| entry.fmt(out))
    }
}

#[report(PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FormerContents {
    pub id: Uuid,
    pub environment: Name,
    #[schemars(with = "String")]
    pub keep_until: Timestamp,
    pub retained: Vec<FormerData>,
}

impl FormerContents {
    pub async fn apply(self, operator: &Operator<'_>) -> Result<Forgotten, DeploymentError> {
        operator.require_planned(&self.environment)?;
        let forgetting = operator.reviewed(environment_scope(), format!("backup forget {} {}", self.environment, self.id), async |review| {
            let state = review.state();
            let address = address(self.id);
            if state.record(&address).is_some_and(|record| record.removed().is_some()) {
                return Ok(());
            }
            let (_, work, result) = state.completed_restores().find(|(_, work, _)| work.id == self.id).ok_or_else(|| DeploymentError::refused(self.id, "has no retained former data"))?;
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

impl fmt::Display for FormerContents {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Former data from {} in {} can be removed after {}", self.id, self.environment, self.keep_until)?;
        self.retained.iter().try_for_each(|former| writeln!(out, "  {} at {}", former.data, former.location))
    }
}

// --- [REPORTS]

#[report]
#[serde(deny_unknown_fields)]
pub struct DataOutcome {
    pub data: Data,
    pub on: ComputeTarget,
    pub owners: BTreeSet<Address>,
    pub outcome: RestoreOutcome,
    pub verified: Option<VerifiedRestore> = None,
    pub reached: Option<RecoveryEnd> = None,
    pub logins: Option<RecoveredLogins> = None,
}

impl fmt::Display for DataOutcome {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { writeln!(out, "  {} on {} {}", self.data, self.on, self.outcome) }
}

#[report]
pub struct Forgotten {
    pub environment: Name,
    pub id: Uuid,
    pub removed: Vec<FormerData>,
}

impl fmt::Display for Forgotten {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Removed former data of restore {} in {}", self.id, self.environment)?;
        self.removed.iter().try_for_each(|former| writeln!(out, "  {} at {}", former.data, former.location))
    }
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

impl<'state, Work: Resource<Infrastructure, Receipt: Default + Stage<Infrastructure>>> Open<'state, Work> {
    pub(super) fn of(state: &'state Snapshot) -> Option<Self> { Self::all(state).next() }
    fn at(state: &'state Snapshot, address: &Address) -> Option<Self> { Self::all(state).find(|open| open.address == address) }

    fn all(state: &'state Snapshot) -> impl Iterator<Item = Self> {
        state.open_works::<Work>().map(|(address, request, work)| {
            let stage = request.receipt_of::<Work>().cloned().unwrap_or_default();
            let undoing = request.withdrawal().map(|withdrawal| stage.clone().undo(request, Cause::Withdrawn(withdrawal)));
            Self { address, request, work, stage: if let Some(Undo::Stage(undoing)) = undoing { undoing } else { stage } }
        })
    }
}

impl<'state> Open<'state, Restoration> {
    fn on(machine: &Machine, state: &'state Snapshot) -> Option<Self> { Self::of(state).filter(|open| open.work.without(&open.stage, &machine.id, state).is_some()) }
}

// --- [CUTOVER]

pub(super) struct Cutover<'held> {
    claimed: Claimed<'held>,
    state: &'held Snapshot,
    work: &'held Restoration,
    placement: &'held Intent,
    writers: Writers,
    archives: Archives<'held>,
    engines: BTreeMap<&'held Name, OnceCell<ProjectClient>>,
    reviewed: OnceCell<()>,
    paused: OnceCell<Pause>,
}

impl<'held> Cutover<'held> {
    fn new(claimed: Claimed<'held>, state: &'held Snapshot, placement: &'held Intent, work: &'held Restoration) -> Self {
        let writers = Writers::for_data(state, &placement.dependencies, &work.owners(), work.duties());
        let archives = Archives::resuming(&claimed, state, &work.store);
        let machines = state.declared.as_deref().into_iter().chain([claimed.environment]).flat_map(|environment| &environment.machines);
        let engines = machines.map(|machine| (machine.id.name(), OnceCell::new())).collect();
        Self { claimed, state, work, placement, writers, archives, engines, reviewed: OnceCell::new(), paused: OnceCell::new() }
    }

    async fn docker(&self, machine: &Name) -> Result<&ProjectClient, DeploymentError> {
        let engine = self.engines.get(machine).ok_or_else(|| DeploymentError::refused(machine, "is neither declared nor recorded"))?;
        engine.get_or_try_init(async || self.claimed.docker_on(machine, self.state).await).await
    }

    async fn pause(&self, step: &mut Step<'_, Infrastructure>, pause: &Pause, stage: impl FnOnce(Pause) -> RestoreStage) -> Result<Pause, DeploymentError> {
        let pausing = async || {
            let writers = step.bounded(self.claimed.observe_writers(&self.writers, pause.writers.clone())).await??;
            let paused = Pause { writers, deploys: self.deploys() };
            if paused != *pause {
                step.submit(stage(paused.clone())).await?;
            }
            step.bounded(self.claimed.stop_writers(&paused.writers)).await??;
            Ok::<_, DeploymentError>(paused)
        };
        self.paused.get_or_try_init(pausing).await.cloned()
    }

    async fn finished(&self) {
        let engines = self.engines.values().filter_map(OnceCell::get).map(|docker| docker.finished());
        tokio::join!(self.archives.finished(), join_all(engines));
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn address(restore: Uuid) -> Address { Address::from(Segment::Backup).child(Segment::Order(restore)) }
fn backup_scope() -> Scope { Scope::write([Address::from(Segment::Backup)]) }

// --- [PLANS]

impl Operator<'_> {
    pub async fn restore(&self, selection: RestoreSelection, keep_until: Option<Timestamp>, unsent: BTreeSet<String>) -> Result<RestorePlan, DeploymentError> {
        let state = &self.state().await?;
        let hosted = async |instance: Name, point: Point| {
            let plan = self.run.bounded(async || self.restore_hosted(state, &instance, point, unsent.clone()).await).await?;
            let unkept = || DeploymentError::refused(&instance, "runs at a supplier, which keeps the former server by itself. Leave out `--keep-until`");
            keep_until.is_none().ok_or_else(unkept).map(|()| RestorePlan::Hosted(Box::new(plan)))
        };
        let (scope, point) = match selection {
            RestoreSelection::Pending if !state.awaits_archives() => (RestoreScope::Databases, RestorePoint::Archive(Selection::Latest)),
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
        Box::pin(self.restore_data(state, scope, point, keep_until, unsent)).await.map(|plan| RestorePlan::Data(Box::new(plan)))
    }

    pub async fn withdrawal(&self, instance: Option<&Name>) -> Result<RestorePlan, DeploymentError> {
        let state = self.state().await?;
        let open = Open::<Restoration>::of(&state).filter(|open| instance.is_none_or(|instance| open.work.scope == RestoreScope::Server(instance.clone().into())));
        match (open, instance) {
            (Some(open), _) => Ok(RestorePlan::Withdrawal(Withdrawal { id: open.work.id, environment: self.name().clone(), outcomes: open.work.outcomes(&open.stage.writes(open.work, &state)) })),
            (None, Some(instance)) => self.hosted_withdrawal(&state, instance).map(RestorePlan::HostedWithdrawal),
            (None, None) => Err(DeploymentError::refused(self.name(), "has no open restore of archives to give up. Name a hosted service to give up its restore")),
        }
    }

    pub async fn former_data(&self, id: Uuid) -> Result<FormerContents, DeploymentError> {
        let state = self.state().await?;
        let former = state.completed_restores().find_map(|(_, work, completed)| (work.id == id).then(|| work.former(completed)));
        let former = former.ok_or_else(|| DeploymentError::refused(id, "has no retained former data"))?;
        (!former.retained.is_empty()).then_some(former).ok_or_else(|| DeploymentError::refused(id, "its former data is in archives, which expire on their own"))
    }
}

// --- [EXECUTION]

impl Restoration {
    pub async fn apply(self, operator: &Operator<'_>) -> Result<Restored, DeploymentError> {
        operator.require_planned(&self.environment)?;
        Archives::at(operator, &operator.state().await?, &self.store)?;
        let restored = operator.carry_out(&self, true).await?;
        operator.follow_recoverability().await;
        Ok(restored)
    }
}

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
                Ok(Advanced { ended: Some(completed), applied, .. }) => break Ok((completed, activated.or(applied))),
                Err(failure) => break Err(if let Some(first) = failed { first.cleanup(failure) } else { failure }),
            }
        };
        restart().await;
        let unstarted = restarted.into_inner().unwrap_or_default();
        match ended {
            Ok((completed, applied)) => {
                let waiting = applied.iter().filter_map(|applied| applied.outcome.withheld().next()).map(|_| DeploymentError::unresolved("restored app activation"));
                let unstarted = iter::chain(unstarted, waiting).collect();
                Ok(Restored { applied, unstarted, ..Restored::new(work, completed) })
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
        let open = Open::<Restoration>::at(&state, &address);
        let stage = open.as_ref().map_or_default(|open| open.stage.clone());
        let Some(server) = work.unclaimed(&stage, &state) else {
            return self.overlapping(self.scope(work, &stage, &state), command, async |review| Box::pin(self.advance(work, seen, review)).await).await;
        };
        if stage.finishes_alone() {
            restart().await;
        }
        let (next, failed) = match server.advance(self, &state, &stage).await {
            Err(failure) if failure.class() != FailureClass::Retry && !self.run.is_interrupted() => match open.map(|open| open.stage.undo(open.request, Cause::Failed(&failure))) {
                Some(Undo::Stage(undoing)) => (Next::Stage(undoing), Some(failure)),
                Some(Undo::Nothing | Undo::Irreversible) | None => return Err(failure),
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
                let command = async |step: &mut Step<'_, Infrastructure>, stage: RestoreStage| {
                    if is_due(&stage, &claimed.state()) {
                        return Box::pin(cutover.perform(step, stage)).await;
                    }
                    Ok(Next::Wait { stage, until: Until::NextRun, reason: "its next part needs another claim, or none".to_owned() })
                };
                Ok(Outputs::of::<Restoration>(step.proceed(RestoreStage::default(), command).await?))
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
            if self.run.is_interrupted() {
                return Ok(Vec::new());
            }
            let state = self.state().await?;
            let Some(record) = state.record(&address(work.id)) else { return Ok(Vec::new()) };
            let dependencies = state.intent(self)?.dependencies;
            let deploying = if let Some(RestoreStage::Activating { owners, .. }) = record.stage() { owners } else { BTreeSet::new() };
            let owners = writers_for(&state, &dependencies, &work.owners()).into_keys().filter(|owner| !deploying.contains(owner)).collect();
            self.settle_apps(&owners).await
        };
        Box::pin(restarting()).await.unwrap_or_else(|failure| vec![failure])
    }

    fn scope(&self, work: &Restoration, stage: &RestoreStage, state: &Snapshot) -> Scope {
        if !stage.has_paused() && !matches!(stage, RestoreStage::Activating { .. }) {
            let read = work.entries.iter().filter_map(|entry| entry.data.server(state).or_else(|| entry.data.owner().cloned()));
            return backup_scope().reading(read.map(|address| claimed(&address)));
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
    pub(crate) async fn continue_restores(&self) -> Result<(), DeploymentError> {
        let ended = [self.finish_restore(|_| true).await, self.finish_copy().await, self.finish_hosted_restores().await];
        DeploymentError::collected(ended)
    }

    pub(crate) async fn finish_restores(&self) -> Result<(), DeploymentError> { self.finish_restore(RestoreStage::has_paused).await }

    pub(crate) async fn withdraw_restores(&self, machine: &Machine) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let Some(open) = Open::on(machine, &state) else { return Ok(()) };
        let leaving = async |claimed: &Claimed<'_>| {
            let state = claimed.state();
            let Some(open) = Open::on(machine, &state).filter(|_| !state.target(machine).accepts_work()) else { return Ok(()) };
            if !open.stage.finishes_alone() {
                return claimed.record_withdrawal::<Restoration>(open.address, format!("{} leaves service, and it holds data of the restore", machine.id)).await;
            }
            let without = |stage: RestoreStage| Ok::<_, Fault>(open.work.without(&stage, &machine.id, &state).unwrap_or(stage));
            let revised = claimed.claim.record(open.address, |record| record.revise(without)).await?;
            revised.map_err(|fault| DeploymentError::refused(open.address, format_args!("cannot go on without {}, as {fault}", machine.id)))
        };
        if !state.target(machine).accepts_work() {
            self.claimed(backup_scope(), format!("end the restore on {}", machine.id), leaving).await?;
        }
        Err(DeploymentError::waiting(format_args!("{} on it ends first", open.work.title())))
    }

    async fn finish_restore(&self, is_due: impl Fn(&RestoreStage) -> bool) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let Some(open) = Open::<Restoration>::of(&state).filter(|open| open.stage.finishes_alone() && is_due(&open.stage)) else { return Ok(()) };
        let restored = match Box::pin(self.carry_out(open.work, false)).await {
            Ok(restored) => restored,
            Err(failure) if self.run.is_interrupted() || Open::<Restoration>::of(&self.state().await?).is_some_and(|open| is_due(&open.stage)) => return Err(failure),
            Err(failure) => {
                tracing::warn!(error = %failure, "a restore lets its programs run again, and the next run removes what it left on its machines");
                return Ok(());
            }
        };
        restored.missed().for_each(|missed| tracing::warn!(error = %missed, "a restore ended without all of its data"));
        DeploymentError::all(restored.unsettled())
    }
}

impl Claimed<'_> {
    async fn record_withdrawal<Work>(&self, address: &Address, reason: String) -> Result<(), DeploymentError>
    where Work: Resource<Infrastructure, Receipt: Default + Stage<Infrastructure>> {
        Open::<Work>::at(&self.state(), address).is_some().ok_or_else(|| DeploymentError::refused(address, "has ended meanwhile, so there is nothing left to give up"))?;
        let withdrawn = self.claim.record(address, |record| record.withdraw::<Work::Receipt>(reason)).await?;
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

impl Snapshot {
    pub(crate) fn paused_by_restore(&self) -> BTreeSet<Address> { Open::<Restoration>::of(self).filter(|open| open.stage.has_paused()).map_or_default(|open| open.work.owners()) }

    pub(crate) fn unrelayed(&self) -> BTreeSet<Database> {
        let left = self.completed_restores().flat_map(|(ended, _, completed)| completed.unrelayed.iter().filter(move |database| !self.is_restored_since(ended, |data| data.holds(database))));
        left.cloned().chain(self.awaited_databases()).collect()
    }

    pub(crate) fn retentions(&self) -> BTreeMap<Address, Retention> {
        let now = Timestamp::now();
        let former = self
            .completed_restores()
            .filter(|(_, work, _)| work.keep_until > now)
            .flat_map(|(_, work, completed)| work.replaced(completed).filter_map(move |entry| Some((entry.data.instance()?, Retention::Former(work.keep_until)))));
        let restoring = Open::<Restoration>::of(self).into_iter().flat_map(|open| &open.work.entries).collect::<Vec<_>>();
        let open = restoring.iter().filter_map(|entry| Some((entry.data.instance()?, Retention::Restoring)));
        let servers = former.chain(open).flat_map(|(instance, retention)| {
            let storage = self.service_volumes(instance).flat_map(|volume| iter::once(volume.owner()).chain(volume.filesystem()));
            iter::once(self.services.address(instance)).chain(storage).map(move |address| (address, retention))
        });
        let owned = restoring.iter().filter_map(|entry| entry.data.owner()).map(|owner| (owner.clone(), Retention::Restoring));
        let sources = hosted::sources(self).into_iter().map(|server| (server, Retention::Source));
        let lost = self.awaited_archives().flat_map(|(_, awaited)| &awaited.owners).map(|owner| (owner.clone(), Retention::Lost));
        servers.chain(owned).chain(sources).chain(lost).into_grouping_map().max().into_iter().collect()
    }

    pub(super) fn is_restored_since(&self, since: Timestamp, is_same: impl Fn(&Data) -> bool) -> bool {
        self.completed_restores().any(|(ended, work, completed)| ended > since && work.with(&completed.writes, RestoreOutcome::Restored).any(|(_, entry)| is_same(&entry.data)))
    }

    fn completed_restores(&self) -> impl Iterator<Item = (Timestamp, &Restoration, &CompletedRestore)> {
        self.records.values().filter_map(|record| Some((record.current.as_ref()?.ended()?, record.work_of::<Restoration>()?, record.outputs_of::<Restoration>()?)))
    }
}

impl Data {
    pub(super) fn require_settled(&self, state: &Snapshot) -> Result<(), DeploymentError> {
        let is_unsettled = |(work, left): &(&Restoration, BTreeMap<usize, Write>)| work.with(left, RestoreOutcome::Unreached).any(|(_, entry)| entry.data == *self);
        let unsettled = self.machine(state).ok().and_then(|machine| exchange::unsettled(state, state, machine).find(is_unsettled));
        unsettled.map_or(Ok(()), |(Restoration { id, .. }, _)| {
            Err(DeploymentError::refused(self, format_args!("was out of reach when restore {id} ended. Archive it once its machine is back in service, which settles the contents it has")))
        })
    }
}
