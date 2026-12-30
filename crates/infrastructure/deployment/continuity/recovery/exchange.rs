use core::ops::ControlFlow;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::PathBuf;

use futures::future::OptionFuture;
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use itertools::{EitherOrBoth, Itertools};
use jiff::Timestamp;
use tempfile::NamedTempFile;
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::daemon::HostDuty;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_backup::{Archive, Capture, Expiry, Extent, Subject};
use zirbana_jobs::postgres::restoration::{Conflict, Participant, conflicts};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::Share;
use zirbana_postgres::docker;
use zirbana_provisioning::errors::Fault;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Until};
use zirbana_provisioning::record::Record;
use zirbana_service_manager::ServiceId;
use zirbana_state::{Scope, StateFailure};

use super::{Open, Restored, SelectedData, Withdrawal, is_gone, select, withdraw};
use crate::DeploymentError;
use crate::application::copies::Waiting;
use crate::changes::change;
use crate::changes::execution::Executor;
use crate::continuity::data::Contents;
use crate::continuity::loading::{Destination, Relays};
use crate::continuity::replacement::{self, Machines, Writers, end_copies, observe, resume, settle_copies, stop};
use crate::continuity::{Archives, archiving, check_lock, databases, lock_end, lost_machine, refused, release, reserve};
use crate::definition::target::{environment, placement};
use crate::host::progress::{Phase, Progress};
use crate::host::{Host, Run};
use crate::machines::daemons::service_prefix;
use crate::operator::Operator;
use crate::services::ServiceTarget;
use crate::services::hosted::Opened;
use crate::services::postgres::queues::{exchange::homes, session};
use crate::state::availability::Condition;
use crate::state::generations::login_roles;
use crate::state::record::Engine;
use crate::state::work::continuity::{CompletedRestore, Data, DataChange, Database, Exchange, Pause, Restoration, RestoreOutcome, RestoreScope, RestoreSource, RestoreStage, RestoredData, Write};
use crate::state::work::rotation::Client;
use crate::state::work::workloads::Generation;
use crate::state::work::{Infrastructure, Resource, Work};
use crate::state::{Claim, Review, Snapshot, claimed, environment_scope};

// --- [VALUES] --------------------------------------------------------------------------

const RECHECK: Duration = Duration::from_secs(2);

// --- [TYPES] ---------------------------------------------------------------------------

struct Restoring<'held> {
    run: &'held Run,
    archives: &'held Archives<'held>,
    work: &'held Restoration,
    placement: &'held Intent,
    writers: Writers,
    machines: Machines<'held>,
    reviewed: OnceCell<()>,
    held: OnceCell<Pause>,
}

impl<'held> Restoring<'held> {
    fn new(run: &'held Run, archives: &'held Archives<'held>, work: &'held Restoration, placement: &'held Intent, machines: Machines<'held>) -> Self {
        let writers = Writers::for_data(machines.state, &placement.dependencies, &work.owners(), work.machines());
        Self { run, archives, work, placement, writers, machines, reviewed: OnceCell::new(), held: OnceCell::new() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [EXECUTION]

impl Exchange {
    fn outcomes(&self, work: &Restoration, state: &Snapshot) -> BTreeMap<usize, RestoreOutcome> {
        let outcomes = work.entries().map(|(index, entry)| {
            let outcome = match (self.writes.get(&index), entry.change.is_staged()) {
                (Some(Write::Begun), false) => RestoreOutcome::Lost,
                (Some(Write::Completed), false) => RestoreOutcome::Restored,
                (Some(Write::Unreached) | None, _) | (Some(Write::Begun | Write::Completed), true) if is_gone(state, entry) => RestoreOutcome::Unreached,
                (Some(Write::Completed), true) if entry.machines().any(|machine| Some(machine.name()) == entry.holder(state)) => RestoreOutcome::Restored,
                (Some(Write::Begun | Write::Completed | Write::Unreached), true) => RestoreOutcome::Undecided,
                (Some(Write::Unreached), false) | (None, _) => RestoreOutcome::Undone,
            };
            (index, outcome)
        });
        outcomes.collect()
    }
}

impl RestoreStage {
    pub(super) fn outcomes(&self, work: &Restoration, state: &Snapshot) -> BTreeMap<usize, RestoreOutcome> {
        if let Self::Activating { completed, .. } = self { completed.outcomes.clone() } else { self.exchange().unwrap_or(&Exchange::default()).outcomes(work, state) }
    }

    fn settled<'state>(&self, work: &'state Restoration, state: &'state Snapshot) -> BTreeSet<&'state Id<{ Kind::Machine }>> {
        let outcomes = self.outcomes(work, state);
        let entries = work.entries().filter_map(|(index, entry)| Some((entry, *outcomes.get(&index)?)));
        let machines = entries.flat_map(|(entry, outcome)| {
            let is_kept = matches!(outcome, RestoreOutcome::Restored | RestoreOutcome::Undecided);
            let is_awaited = move |condition: &Condition| is_kept && condition.awaiting.get(&entry.data).is_some_and(|awaited| entry.recovery == Some(awaited.reservation));
            let awaiting = state.conditions.iter().filter(move |(_, condition)| is_awaited(condition)).map(|(machine, _)| machine);
            entry.machines().filter(move |_| outcome == RestoreOutcome::Lost).chain(awaiting)
        });
        machines.collect()
    }

    fn scope(&self, is_withdrawn: bool, work: &Restoration, (document, named): (&Document, &Environment), state: &Snapshot) -> Scope {
        match self {
            Self::Exchanging { .. } if !is_withdrawn => environment_scope(),
            Self::Exchanging { .. } | Self::Resuming { .. } | Self::Activating { .. } | Self::Abandoning { .. } => {
                let settled = self.settled(work, state);
                if settled.is_empty() {
                    return environment_scope();
                }
                let machines = named.machines.iter().map(|machine| &machine.id).chain(state.hosts.keys()).chain(state.conditions.keys());
                let machines = machines.filter(|machine| !settled.contains(machine)).map(Address::from);
                let apps = document.apps.iter().map(|app| Address::from(&app.id)).chain(state.replicas.keys().map(|process| process.root().clone().into()));
                let others = machines.chain(apps).chain(state.services.instances.keys().map(|instance| state.services.address(instance)));
                Scope::everything().except(others.map(|other| other.operation()))
            }
            Self::Pausing(_) | Self::Sealing(_) | Self::Preserving(_) | Self::Undoing { pause: Some(_), .. } => environment_scope(),
            Self::Reserving | Self::Loading { .. } | Self::Undoing { pause: None, .. } => {
                let data = work.entries.iter().filter_map(|entry| entry.data.server(state).or_else(|| entry.data.owner().cloned()));
                Scope::write([Address::from(Segment::Backup)]).reading(data.map(|data| claimed(&data)))
            }
        }
    }
}

impl Restoration {
    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Restored, DeploymentError> {
        (*self.backend == document.backend).ok_or_else(|| refused(&self.environment, format_args!("the plan is for backend {}, and this definition declares {}", self.backend, document.backend)))?;
        let archives = Archives::at(run, document, &self.environment, host, &self.store).await?;
        let ended = self.converge(run, &archives).await;
        self.restarted(run, &archives.operator, ended).await
    }

    async fn resume(&self, run: &Run, operator: &Operator<'_>) -> Result<Restored, DeploymentError> {
        self.converge(run, &Archives::resuming(run, operator.document, &self.environment, operator.host, &self.store).await?).await
    }

    fn scope(&self, address: &Address, archives: &Archives<'_>, state: &Snapshot) -> Scope {
        let definition = (archives.operator.document, archives.named);
        let open = Open::of(state).filter(|open| open.address == address);
        open.map_or_else(|| RestoreStage::Reserving.scope(false, self, definition, state), |open| open.stage.scope(open.is_withdrawn, open.work, definition, state))
    }

    async fn converge(&self, run: &Run, archives: &Archives<'_>) -> Result<Restored, DeploymentError> {
        let (address, command) = (self.address()?, format!("backup restore {} {}", self.environment, self.id));
        let restoring = async {
            loop {
                let state = run.bounded(async || archives.operator.state().await).await?;
                let scope = self.scope(&address, archives, &state);
                let advancing = archives.operator.overlapping(run, scope, &command, async |review| Box::pin(self.advance(run, archives, review)).await);
                if let ControlFlow::Break(restored) = advancing.await? {
                    break Ok(restored);
                }
            }
        };
        run.settling(Box::pin(restoring), archives.finished()).await
    }

    async fn advance(&self, run: &Run, archives: &Archives<'_>, review: Review<'_>) -> Result<ControlFlow<Restored>, DeploymentError> {
        let (address, state) = (self.address()?, review.state());
        state.require_idle(&self.environment, Some(&address))?;
        super::server::Open::of(&state).map_or(Ok(()), |other| Err(other.unfinished()))?;
        let record = state.record(&address);
        if let Some(completed) = self.completed(record)? {
            return Ok(ControlFlow::Break(Restored::new(self, completed.clone(), None)));
        }
        let open = Open::of(&state);
        let work = match &open {
            Some(open) if *open.address == address => {
                open.stage.clone().revised(open.work, self)?;
                open.work
            }
            Some(other) => return Err(other.unfinished()),
            None => self,
        };
        let placement = placement(archives.operator.document, archives.named, &state.native())?;
        let claim = review.claim;
        let restoring = Restoring::new(run, archives, work, &placement, Machines::new(&archives.operator, &state, claim, run.parallel));
        if open.is_none() {
            archives.require_awaited(&state)?;
            run.bounded(async || restoring.review(work).await).await?;
        }
        review.accept().await?;
        if let Some(open) = &open {
            let next = open.stage.clone().revised(work, self)?;
            let revising = claim.record(&address, |record| record.revise(|_: RestoreStage| Ok::<_, Fault>(next)));
            revising.await?.map_err(|_| open.unfinished())?;
        }
        let restore = Change { within: None, ..change(&state, address.clone(), Action::Run, work.clone().into()) };
        let executed = Executor { run, claim, .. }.execute(Graph::new([restore], [])?, async |step| Box::pin(restoring.proceed(step)).await).await;
        let ended = claim.state();
        match (ended.record(&address).and_then(Record::stage::<RestoreStage>), executed.completed()) {
            (Some(RestoreStage::Activating { owners, completed }), _) => {
                let Operator { document, host, .. } = archives.operator;
                let applied = Box::pin(crate::releases::recover(run, document, &self.environment, host, claim, &owners)).await?;
                if applied.as_ref().is_none_or(|applied| applied.outcome.is_complete()) {
                    claim.record(&address, |record| record.complete(Self::complete(completed.clone(), ()))).await?;
                }
                Ok(ControlFlow::Break(Restored::new(work, completed, applied)))
            }
            (Some(_), Err(failure)) => {
                let is_claimed = self.scope(&address, archives, &ended).excess(claim.scope()).is_none();
                if is_claimed || !failure.is_unfinished() || run.interrupted().now_or_never().is_some() { Err(failure) } else { Ok(ControlFlow::Continue(())) }
            }
            (None, Err(failure)) => Err(failure),
            (_, Ok(_)) => {
                let completed = ended.outputs::<Self>(&address).cloned().ok_or_else(|| refused(self.id, "recorded no result"))?;
                Ok(ControlFlow::Break(Restored::new(work, completed, None)))
            }
        }
    }

    fn completed<'record>(&self, record: Option<&'record Record<Infrastructure>>) -> Result<Option<&'record CompletedRestore>, DeploymentError> {
        let Some(record) = record.filter(|record| record.open().is_none()) else { return Ok(None) };
        let saves_former_contents = self.entries.iter().any(|entry| !entry.former_archives.is_empty());
        match (&record.current, record.removed(), &record.latest) {
            (_, Some(_), _) => Err(refused(self.id, "its former data was already removed")),
            (Some(done), ..) if matches!(&done.work, Work::Restoration(work) if work == self) => Ok(done.outputs().and_then(|outputs| Self::outputs(&outputs.values))),
            (Some(_), ..) => Err(refused(self.id, "a different restore already completed under this ID")),
            (None, None, Some(_)) if saves_former_contents => Err(refused(self.id, "writers resumed after the restore was rejected. Plan the restore again")),
            (None, None, _) => Ok(None),
        }
    }
}

impl Withdrawal {
    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Restored, DeploymentError> {
        let operator = Operator::connecting(run, document, Some(environment(document, &self.environment)?), host);
        let outdated = || refused(&self.environment, format_args!("restore {} is no longer open. Preview giving it up again", self.id));
        let state = run.bounded(async || operator.state().await).await?;
        let ending = Open::of(&state).filter(|open| open.work.id == self.id && open.finishes_alone()).map(|open| open.work.progressed(open.stage.exchange()).finish(run, &operator));
        match OptionFuture::from(ending.map(Box::pin)).await {
            Some(Ok(restored)) => return Ok(restored),
            Some(Err(failure)) => tracing::warn!(error = %Report::new(failure), "the restore cannot end on its own, so what fails is left out now"),
            None => (),
        }
        let withdrawing = async |claim: &Claim| {
            let state = claim.state();
            let open = Open::of(&state).filter(|open| open.work.id == self.id).ok_or_else(outdated)?;
            withdraw(claim, open.address, "an operator gave it up".to_owned()).await?.map_err(|_| open.unfinished())?;
            Ok(open.work.progressed(open.stage.exchange()))
        };
        let withdrawn = operator.claimed(run, Scope::write([Address::from(Segment::Backup)]), format_args!("backup restore {} --withdraw", self.environment), withdrawing).await?;
        withdrawn.finish(run, &operator).await
    }
}

impl Restoration {
    pub(super) async fn finish(self, run: &Run, operator: &Operator<'_>) -> Result<Restored, DeploymentError> {
        let address = self.address()?;
        let state = || run.bounded(async || operator.state().await);
        let is_open = Open::of(&state().await?).is_some_and(|open| *open.address == address);
        let ended = OptionFuture::from(is_open.then(|| Box::pin(self.resume(run, operator)))).await;
        let state = state().await?;
        let rejected = state.record(&address).and_then(|record| record.latest.as_ref()?.outcome.as_ref()?.result.as_ref().err());
        let ended = match (ended, rejected) {
            (Some(Ok(restored)), _) => Ok(restored),
            (_, Some(reason)) => {
                let outcomes = self.entries().map(|(index, _)| (index, RestoreOutcome::Undone)).collect();
                Ok(Restored::new(&self, CompletedRestore { outcomes, withdrawn: Some(reason.clone()), ..CompletedRestore::default() }, None))
            }
            (Some(Err(failure)), None) => Err(failure),
            (None, None) => Err(refused(&self.environment, format_args!("restore {} is no longer open", self.id))),
        };
        self.restarted(run, operator, ended).await
    }

    async fn restarted(&self, run: &Run, operator: &Operator<'_>, ended: Result<Restored, DeploymentError>) -> Result<Restored, DeploymentError> {
        let restarting = run.interrupted().now_or_never().is_none().then(|| Box::pin(self.restart(run, operator)));
        let unstarted = OptionFuture::from(restarting).await.map_or_default(|started| started.unwrap_or_else(|failure| vec![failure]));
        match ended {
            Ok(restored) => Ok(Restored { unstarted, ..restored }),
            Err(failure) => DeploymentError::cleaned(Err(failure), DeploymentError::all(unstarted)),
        }
    }

    async fn restart(&self, run: &Run, operator: &Operator<'_>) -> Result<Vec<DeploymentError>, DeploymentError> {
        let state = run.bounded(async || operator.state().await).await?;
        let Some((record, named)) = state.record(&self.address()?).zip(operator.environment) else { return Ok(Vec::new()) };
        let deployed = if let Some(RestoreStage::Activating { owners, .. }) = record.stage() { owners } else { BTreeSet::new() };
        let dependencies = placement(operator.document, named, &state.native())?.dependencies;
        let owners = &replacement::writers_for(&state, &dependencies, &self.owners()).into_keys().collect::<BTreeSet<_>>() - &deployed;
        settle_copies(run, operator, &state, &owners, |waiting| matches!(waiting, Waiting::Claimed(_) | Waiting::Unavailable { .. } | Waiting::Outdated { .. })).await
    }
}

// --- [STAGES]

impl Restoring<'_> {
    async fn proceed(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let completed = step.proceed(RestoreStage::Reserving, async |step, stage| self.perform(step, stage).await, RestoreStage::undo).await?;
        Ok(Restoration::complete(completed, ()))
    }

    async fn perform(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, stage: RestoreStage) -> Result<Next<RestoreStage, CompletedRestore>, DeploymentError> {
        let widened = |stage: RestoreStage| {
            let Machines { operator, claim, .. } = &self.machines;
            let needed = stage.scope(false, self.work, (operator.document, self.archives.named), &claim.state());
            if needed.excess(claim.scope()).is_none() {
                Next::Stage(stage)
            } else {
                Next::Wait { stage, until: Until::NextRun, reason: "the restore needs a claim on the environment to go on".to_owned() }
            }
        };
        match stage {
            RestoreStage::Reserving => {
                let (repository, claim) = (self.archives.repository().await?, self.machines.claim);
                step.bounded(reserve(self.work.archives(), claim, repository, step.request.id, self.run.parallel)).await??;
                Ok(Next::Stage(RestoreStage::Loading { loaded: BTreeSet::new() }))
            }
            RestoreStage::Loading { loaded } => match self.work.entries().find(|(index, entry)| entry.change.is_staged() && !loaded.contains(index)) {
                None => Ok(widened(RestoreStage::Pausing(Pause::default()))),
                Some((index, entry)) => {
                    step.admit().await?;
                    let staging = async || {
                        let destination = self.destination(entry).await?;
                        match (&entry.source, &destination) {
                            (RestoreSource::Continuous { recovery, .. }, Destination::Postgres { target, restoration, .. }) =>
                                archiving::stage(self.run, self.machines.operator, self.archives.named, (*target, *restoration), recovery).await,
                            (RestoreSource::Archive { .. } | RestoreSource::Continuous { .. }, _) => destination.stage(async || self.read(entry).await).await,
                        }
                    };
                    step.bounded(staging()).await??;
                    Ok(Next::Stage(RestoreStage::Loading { loaded: loaded.into_iter().chain([index]).collect() }))
                }
            },
            RestoreStage::Pausing(pause) => {
                self.reviewed.get_or_try_init(async || step.bounded(self.review(self.work)).await?).await?;
                if let Some(reason) = step.bounded(end_copies(self.run, self.machines.operator, self.machines.claim, &self.writers)).await?? {
                    return Ok(Next::Wait { stage: RestoreStage::Pausing(pause), until: Until::After(RECHECK), reason });
                }
                let pause = self.hold(step, &pause, RestoreStage::Pausing).await?;
                Ok(Next::Stage(RestoreStage::Sealing(pause)))
            }
            RestoreStage::Sealing(pause) => {
                let pause = self.hold(step, &pause, RestoreStage::Sealing).await?;
                step.bounded(self.each(self.staged(), async |_, destination| destination.close().await)).await??;
                let conflicts = step.bounded(self.conflicts(&self.work.entries().map(|(index, _)| index).collect(), false)).await??;
                DeploymentError::all(conflicts.into_iter().map(|(database, conflict)| refused(database, conflict)))?;
                Ok(Next::Stage(RestoreStage::Preserving(pause)))
            }
            RestoreStage::Preserving(pause) => {
                let pause = self.hold(step, &pause, RestoreStage::Preserving).await?;
                for entry in &self.work.entries {
                    self.preserve(step, entry).await?;
                }
                step.bounded(self.require_room()).await??;
                Ok(Next::Stage(RestoreStage::Exchanging { pause, exchange: Exchange::default() }))
            }
            RestoreStage::Exchanging { pause, exchange } => {
                let pause = self.hold(step, &pause, |pause| RestoreStage::Exchanging { pause, exchange: exchange.clone() }).await?;
                let written = |index: usize, write: Write| Exchange { writes: exchange.writes.iter().map(|(&index, &write)| (index, write)).chain([(index, write)]).collect(), ..exchange.clone() };
                let work = self.work.progressed(Some(&exchange));
                let is_due = |(index, entry): &(usize, &RestoredData)| match exchange.writes.get(index) {
                    Some(Write::Completed | Write::Unreached) => false,
                    Some(Write::Begun) => entry.change.is_staged() || !self.machines.has_lost(entry),
                    None => true,
                };
                let due = work.entries().find(is_due);
                match due {
                    None => Ok(widened(RestoreStage::Resuming { pause, exchange })),
                    Some((index, entry)) if self.machines.has_lost(entry) => Ok(Next::Stage(RestoreStage::Exchanging { pause, exchange: written(index, Write::Unreached) })),
                    Some((index, entry)) => {
                        self.preserve(step, entry).await?;
                        match exchange.writes.get(&index) {
                            Some(_) => {
                                let installed = self.exchange(step, entry).await?.map(|installed| (index, installed));
                                let written = written(index, Write::Completed);
                                Ok(Next::Stage(RestoreStage::Exchanging { pause, exchange: Exchange { databases: written.databases.into_iter().chain(installed).collect(), ..written } }))
                            }
                            None => Ok(Next::Stage(RestoreStage::Exchanging { pause, exchange: written(index, Write::Begun) })),
                        }
                    }
                }
            }
            RestoreStage::Resuming { pause, exchange } => {
                let completed = step.bounded(self.decided(exchange.outcomes(self.work, &self.machines.claim.state()), &exchange.databases)).await??;
                let completed = step.bounded(self.settle(step.request.id, &pause, &exchange, completed)).await??;
                Ok(ended(pause, completed))
            }
            stage @ RestoreStage::Activating { .. } => Ok(Next::Wait { stage, until: Until::NextRun, reason: "programs of the replaced machine wait for their release".to_owned() }),
            RestoreStage::Undoing { pause: Some(pause), reason } => {
                let reopened = step.bounded(self.each(self.staged(), async |_, destination| destination.return_former().await)).await?;
                reopened.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "could not open every database again before its programs start"));
                let waiting = self.waiting();
                step.bounded(resume(&self.machines, &pause.writers, |_, _, owner| waiting.contains(owner))).await??;
                Ok(Next::Stage(RestoreStage::Undoing { pause: None, reason }))
            }
            RestoreStage::Undoing { pause: None, reason } => {
                step.bounded(self.each(self.staged(), async |_, destination| destination.undo().await)).await??;
                let releasing = async || release(self.work.archives(), self.machines.claim, self.archives.repository().await?, step.request.id, self.run.parallel).await;
                step.bounded(releasing()).await?.unwrap_or_else(unreleased);
                let outcomes = Exchange::default().outcomes(self.work, &self.machines.claim.state());
                let is_whole = outcomes.values().all(|outcome| *outcome != RestoreOutcome::Unreached);
                Ok(if is_whole { Next::Undone { reason } } else { Next::Complete(CompletedRestore { outcomes, withdrawn: Some(reason), ..CompletedRestore::default() }) })
            }
            RestoreStage::Abandoning { pause, exchange, reason } => {
                let decided = step.bounded(self.decided(exchange.outcomes(self.work, &self.machines.claim.state()), &exchange.databases)).await??;
                let restored = decided.outcomes.iter().filter(|(_, outcome)| **outcome == RestoreOutcome::Restored).map(|(&index, _)| index).collect();
                let unrelayed = step.bounded(self.conflicts(&restored, true)).await??.into_iter().map(|(database, _)| database).collect();
                let completed = CompletedRestore { unrelayed, withdrawn: Some(reason), ..decided };
                let completed = step.bounded(self.settle(step.request.id, &pause, &exchange, completed)).await??;
                Ok(ended(pause, completed))
            }
        }
    }

    async fn hold(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, pause: &Pause, stage: impl FnOnce(Pause) -> RestoreStage) -> Result<Pause, DeploymentError> {
        let holding = async || {
            let writers = step.bounded(observe(self.run, &self.machines, &self.writers, pause.writers.clone())).await??;
            let held = Pause { writers, deploys: self.deploys() };
            if held != *pause {
                step.submit(stage(held.clone())).await?;
            }
            step.bounded(stop(&self.machines, &held.writers)).await??;
            Ok::<_, DeploymentError>(held)
        };
        self.held.get_or_try_init(holding).await.cloned()
    }

    fn deploys(&self) -> BTreeSet<Address> {
        let is_recovery = self.work.entries.iter().any(|entry| entry.recovery.is_some());
        let holders = if self.misses_machine() { self.holders(&self.machines.claim.state()) } else { BTreeSet::new() };
        let daemons = self.work.machines().into_iter().chain(self.writers.relays.clone()).map(|machine| Address::from(Segment::Machine(machine)).child(Segment::Daemons));
        if is_recovery { self.writers.owners.iter().cloned().chain(daemons).collect() } else { holders }
    }

    fn waiting(&self) -> BTreeSet<Address> { replacement::writers(&self.machines.claim.state(), &self.placement.dependencies).into_keys().collect() }
}

// --- [REVIEW]

impl Restoring<'_> {
    async fn review(&self, work: &Restoration) -> Result<(), DeploymentError> {
        let Machines { state, bound, .. } = &self.machines;
        let is_started = Open::of(state).is_some();
        (is_started || work.keep_until > Timestamp::now()).ok_or_else(|| refused(&work.environment, "the restore plan expired. Plan the restore again"))?;
        self.writers.require_unpaused(&self.machines).await?;
        let awaited = lost_machine::Awaited::of(state);
        let selected = select(self.placement, state, &awaited, work.scope, work.extent().as_ref())?;
        let planned = work.entries.iter().map(|entry| (&entry.data, entry)).collect::<BTreeMap<_, _>>();
        let changes = planned.into_iter().merge_join_by(&selected, |(planned, _), (data, _)| planned.cmp(data)).filter_map(|pair| match pair {
            EitherOrBoth::Left((data, _)) => Some(refused(data, "is in the plan and no longer part of this restore. Plan the restore again")),
            EitherOrBoth::Right((data, _)) => Some(refused(data, "is part of this restore and not in the plan. Plan the restore again")),
            EitherOrBoth::Both((_, entry), (_, selection)) => entry.require(selection).err(),
        });
        DeploymentError::all(changes)?;
        let reviewing = stream::iter(&work.entries).map(async |entry| {
            let subject = entry.data.subject(state);
            let pinned = awaited.archive(&entry.data).and_then(|awaited| awaited.source.archive()).filter(|_| work.scope == RestoreScope::MachineRecovery);
            OptionFuture::from(entry.source.archive().map(|archive| self.require_archive((&entry.data, &subject), archive, pinned))).await.transpose()?;
            if !is_started {
                entry.require_former_archives(self.archives, &subject).await?;
            }
            let destination = self.destination(entry).await?;
            if is_started { destination.admit_staged().await } else { destination.admit().await }?;
            self.require_bucket(entry).await
        });
        reviewing.buffered(bound.get()).try_collect().await
    }

    async fn require_archive(&self, (data, subject): (&Data, &Subject), archive: &Archive, pinned: Option<&Archive>) -> Result<(), DeploymentError> {
        (archive.subject == *subject).ok_or_else(|| refused(data, format_args!("the plan names an archive of {}, and its archives are those of {subject}", archive.subject)))?;
        let other = pinned.filter(|pinned| !pinned.same_capture(archive) || pinned.version != archive.version);
        other.map_or(Ok(()), |pinned| Err(refused(data, format_args!("the plan names archive {}, and {} waits for this data", archive.id, pinned.id))))?;
        Ok(self.archives.repository().await?.refresh(archive).await.map(drop)?)
    }

    async fn require_bucket(&self, entry: &RestoredData) -> Result<(), DeploymentError> {
        let DataChange::Bucket { .. } = &entry.change else { return Ok(()) };
        let (contents, file) = self.read(entry).await?;
        let current = self.machines.open(entry).await?.compare(&contents, &file).await?;
        (current == entry.change).ok_or_else(|| refused(&entry.data, "the bucket changed after review. Preview the restore again"))
    }

    async fn read(&self, entry: &RestoredData) -> Result<(Contents, NamedTempFile), DeploymentError> {
        let archive = entry.source.archive().ok_or_else(|| refused(&entry.data, "comes from a continuous archive, which holds no file of this data alone"))?;
        let archive = self.archives.repository().await?.refresh(archive).await?;
        self.archives.read(&entry.data, &archive).await
    }
}

impl RestoredData {
    fn require(&self, selection: &SelectedData) -> Result<(), DeploymentError> {
        let Self { data, source, owners, recovery, .. } = self;
        let planned = source.target();
        (planned == selection.on).ok_or_else(|| refused(data, format_args!("the plan restores it on {planned}, and it is on {}", selection.on)))?;
        let names = |owners: &BTreeSet<Address>| owners.iter().format(", ").to_string();
        (*owners == selection.owners).ok_or_else(|| refused(data, format_args!("it belonged to {} in the plan, and belongs to {}", names(owners), names(&selection.owners))))?;
        (*recovery == selection.recovery).ok_or_else(|| refused(data, "the recovery of its lost machine began or ended after the plan. Plan the restore again"))
    }

    async fn require_former_archives(&self, archives: &Archives<'_>, subject: &Subject) -> Result<(), DeploymentError> {
        let Some(former) = self.former_archives.last() else { return Ok(()) };
        let repository = archives.repository().await?;
        check_lock(repository, &archives.policy).await?;
        let taken = repository.find(subject, &former.id.into()).await?;
        taken.map_or(Ok(()), |taken| Err(refused(&self.data, format_args!("archive {} exists already, and the plan saves the former contents under that ID. Plan the restore again", taken.id))))
    }
}

// --- [DATA]

impl Restoring<'_> {
    async fn destination<'entry>(&'entry self, entry: &'entry RestoredData) -> Result<Destination<'entry>, DeploymentError> {
        self.machines.open(entry).await?.destination(self.work.id, &entry.change)
    }

    fn staged(&self) -> impl Iterator<Item = (usize, &RestoredData)> { self.work.entries().filter(|(_, entry)| entry.change.is_staged() && !self.machines.has_lost(entry)) }

    async fn each<'entry>(
        &'entry self,
        entries: impl Iterator<Item = (usize, &'entry RestoredData)>,
        work: impl AsyncFn(usize, Destination<'_>) -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let working = stream::iter(entries).then(async |(index, entry)| {
            self.machines.claim.admit().await?;
            work(index, self.destination(entry).await?).await
        });
        DeploymentError::all(working.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
    }

    async fn preserve(&self, step: &Step<'_, Infrastructure, DeploymentError>, entry: &RestoredData) -> Result<(), DeploymentError> {
        let Some(former) = entry.former_archives.last().filter(|_| !self.machines.has_lost(entry)) else { return Ok(()) };
        let repository = self.archives.repository().await?;
        let saving = async || {
            let archive = match repository.find(&entry.data.subject(self.machines.state), &former.id.into()).await? {
                Some(archive) => archive,
                None => self.save(entry, former.id, former.keep_until).await?,
            };
            self.machines.claim.admit().await?;
            Ok::<_, DeploymentError>(repository.reserve(&archive, step.request.id, Extent::Archive).await?)
        };
        step.bounded(saving()).await?
    }

    async fn require_room(&self) -> Result<(), DeploymentError> {
        let mut free = BTreeMap::<(Option<Name>, PathBuf), u64>::new();
        for entry in self.work.entries.iter().filter(|entry| !self.machines.has_lost(entry)) {
            let (DataChange::Volume { .. }, Some(archive)) = (&entry.change, entry.source.archive()) else { continue };
            let Some(room) = self.machines.open(entry).await?.replacing(&archive.read_description::<Contents>()?).await? else { continue };
            let place = (entry.holder(self.machines.state).cloned(), room.mount().to_owned());
            let left = free.get(&place).copied().unwrap_or_else(|| room.free());
            free.insert(place, room.left(&entry.data, left)?);
        }
        Ok(())
    }

    async fn save(&self, entry: &RestoredData, id: Uuid, keep_until: Timestamp) -> Result<Archive, DeploymentError> {
        self.destination(entry).await?.admit().await?;
        self.require_bucket(entry).await?;
        let captured = self.machines.open(entry).await?.capture(|_| false, drop).await?;
        self.machines.claim.admit().await?;
        let subject = entry.data.subject(self.machines.state);
        let capture = Capture {
            subject: &subject,
            id,
            captured: captured.at,
            expiry: Expiry::At(keep_until),
            description: &captured.contents,
            file: captured.file.path(),
            retain_until: self.archives.policy.lock.map(|period| lock_end(period).max(keep_until)),
            ..
        };
        Ok(self.archives.repository().await?.save(capture).await?)
    }

    async fn exchange(&self, step: &Step<'_, Infrastructure, DeploymentError>, entry: &RestoredData) -> Result<Option<docker::Restoration<docker::Installed>>, DeploymentError> {
        let address = entry.owners.first().cloned().or_else(|| entry.data.server(self.machines.state)).unwrap_or_else(|| Segment::Backup.into());
        self.run.progressed(Progress::Change { address: address.clone(), phase: Phase::Started { request: self.work.id, resumed: false } });
        step.admit().await?;
        let installing = async || self.destination(entry).await?.install(async || self.read(entry).await).await;
        let installed = step.bounded(installing()).await??;
        self.run.progressed(Progress::Change { address, phase: Phase::Completed });
        Ok(installed)
    }

    async fn decided(&self, outcomes: BTreeMap<usize, RestoreOutcome>, exchanged: &BTreeMap<usize, docker::Restoration<docker::Installed>>) -> Result<CompletedRestore, DeploymentError> {
        let deciding = stream::iter(outcomes).then(async |(index, outcome)| {
            let staged = self.work.entries.get(index).filter(|entry| entry.change.is_staged());
            let decided = match (outcome, staged) {
                (RestoreOutcome::Undone, Some(entry)) => self.destination(entry).await?.undo().await.map(|()| (outcome, None))?,
                (RestoreOutcome::Undecided, Some(entry)) => self.destination(entry).await?.decide().await?,
                (RestoreOutcome::Restored, _) => (outcome, exchanged.get(&index).cloned()),
                (RestoreOutcome::Undone | RestoreOutcome::Undecided, None) | (RestoreOutcome::Lost | RestoreOutcome::Unreached, _) => (outcome, None),
            };
            Ok::<_, DeploymentError>((index, decided))
        });
        let decided = DeploymentError::collected(deciding.collect::<Vec<_>>().await)?;
        let (outcomes, databases): (BTreeMap<_, _>, Vec<_>) = decided.into_iter().map(|(index, (outcome, installed))| ((index, outcome), installed.map(|installed| (index, installed)))).unzip();
        Ok(CompletedRestore { outcomes, databases: databases.into_iter().flatten().collect(), ..CompletedRestore::default() })
    }

    async fn serve(&self, databases: &BTreeMap<usize, docker::Restoration<docker::Installed>>) -> Result<(), DeploymentError> {
        let installed = databases.iter().filter_map(|(&index, installed)| Some((self.work.entries.get(index)?, installed)));
        stream::iter(installed).then(async |(entry, installed)| self.destination(entry).await?.serve(installed).await).try_collect().await
    }
}

// --- [LOGINS]

impl Restoring<'_> {
    fn misses_machine(&self) -> bool { self.machines.state.hosts.keys().any(|machine| self.machines.is_lost(machine.name())) }

    fn shares<'entry>(&'entry self, entries: impl Iterator<Item = &'entry RestoredData>) -> BTreeMap<&'entry Name, Vec<&'entry Share>> {
        let instances = &self.placement.resources.instances;
        let served = entries.filter_map(|entry| match &entry.data {
            Data::Database(Database { instance, name }) => Some((instance, Some(name.as_str()))),
            Data::KeyValue(instance) => Some((instance, None)),
            Data::Keys { .. } | Data::Bucket { .. } | Data::Volume(_) => None,
        });
        let shares = served.flat_map(|(instance, object)| {
            let placed = instances.iter().filter(move |placed| *placed.name() == **instance);
            placed.flat_map(move |placed| placed.shares.iter().filter(move |share| object.is_none_or(|object| share.object() == object)).map(move |share| (placed.name(), [share])))
        });
        grouped(shares)
    }

    fn holders(&self, state: &Snapshot) -> BTreeSet<Address> {
        let shares = self.shares(self.work.entries.iter());
        let is_renewed = |login: &Generation| shares.get(&*login.instance).into_iter().flatten().any(|share| login_roles(&share.native_name, true).any(|role| role == login.role));
        let holds = |owner: &&Address| owner.kind() != Kind::App && state.work(owner).and_then(Work::credentials).into_iter().flatten().any(is_renewed);
        self.writers.owners.iter().filter(holds).cloned().collect()
    }

    async fn renew_logins<'entry>(&'entry self, restore: Uuid, restored: impl Iterator<Item = &'entry RestoredData>, pause: &Pause) -> Result<(), DeploymentError> {
        let claim = self.machines.claim;
        if !self.misses_machine() || !self.holders(&claim.state()).is_subset(&pause.deploys) {
            return Ok(());
        }
        for (instance, shares) in self.shares(restored) {
            self.end_former_logins(instance, &shares).await?;
            let renewing = claim.update(|state| {
                state.services.instances.get_mut(instance).into_iter().for_each(|held| shares.iter().for_each(|share| held.renew(share, restore)));
                Ok::<_, StateFailure>(())
            });
            renewing.await?;
            self.end_former_logins(instance, &shares).await?;
        }
        Ok(())
    }

    async fn end_former_logins(&self, instance: &Name, shares: &[&Share]) -> Result<(), DeploymentError> {
        let Machines { operator, claim, bound, .. } = &self.machines;
        let state = claim.state();
        let stored = state.writer(instance)?;
        let machine = stored.machine.ok_or_else(|| refused(instance, "runs on no machine, so its logins cannot be replaced"))?;
        let target = ServiceTarget { docker: &self.machines.reach(machine.name()).await?.docker, project: &operator.project, stored, bound: *bound };
        let is_renewed = |client: &&Client| shares.iter().any(|share| login_roles(&share.native_name, true).any(|role| role == client.role));
        let passing = stored.instance.credentials.passing.values().filter(is_renewed).cloned().collect::<Vec<_>>();
        for client in &passing {
            claim.admit().await?;
            client.succeed((operator, &state), target).await?;
        }
        Ok(claim.end_former_logins(instance, &passing).await?)
    }
}

// --- [SETTLEMENT]

fn ended(Pause { deploys, .. }: Pause, completed: CompletedRestore) -> Next<RestoreStage, CompletedRestore> {
    if deploys.is_empty() {
        return Next::Complete(completed);
    }
    Next::Wait { stage: RestoreStage::Activating { owners: deploys, completed }, until: Until::NextRun, reason: "programs of the replaced machine wait for their release".to_owned() }
}

impl Restoration {
    pub(super) async fn settle(&self, run: &Run, operator: &Operator<'_>, (claim, holding): (&Claim, &Claim), result: &CompletedRestore, left: &BTreeSet<usize>) -> Result<(), DeploymentError> {
        let state = claim.state();
        let archives = Archives::resuming(run, operator.document, &self.environment, operator.host, &self.store).await?;
        let placement = placement(operator.document, archives.named, &state.native())?;
        let restoring = Restoring::new(run, &archives, self, &placement, Machines::new(&archives.operator, &state, claim, run.parallel));
        let settling = async {
            let undecided = |index: usize| Some((index, if self.entries.get(index)?.change.is_staged() { RestoreOutcome::Undecided } else { RestoreOutcome::Undone }));
            let CompletedRestore { outcomes, databases, .. } = restoring.decided(left.iter().filter_map(|&index| undecided(index)).collect(), &BTreeMap::new()).await?;
            let restored = outcomes.iter().filter(|(_, outcome)| **outcome == RestoreOutcome::Restored).map(|(&index, _)| index).collect();
            let unrelayed = restoring.conflicts(&restored, true).await?.into_iter().map(|(database, _)| database);
            restoring.serve(&databases).await?;
            let is_awaited = |data: &Data| state.conditions.iter().any(|(machine, condition)| condition.awaiting.contains_key(data) && claim.writes(&Address::from(machine).operation()));
            let awaited = restored.iter().filter_map(|&index| self.entries.get(index)).map(|entry| &entry.data).filter(|data| is_awaited(data)).collect::<BTreeSet<_>>();
            if !awaited.is_empty() {
                lost_machine::settle(claim, archives.repository().await?, &awaited, run.parallel).await?;
            }
            let settled = CompletedRestore {
                outcomes: result.outcomes.iter().map(|(&index, &outcome)| (index, outcome)).chain(outcomes).collect(),
                databases: result.databases.iter().filter(|(index, _)| !left.contains(index)).map(|(&index, installed)| (index, installed.clone())).chain(databases).collect(),
                unrelayed: result.unrelayed.iter().cloned().chain(unrelayed).collect(),
                ..result.clone()
            };
            let address = self.address()?;
            let recording = holding.record(&address, |record| {
                if let Some(outputs) = record.outputs_mut() {
                    outputs.values = Self::into_outputs(settled);
                }
            });
            Ok(recording.await?)
        };
        run.settling(Box::pin(settling), archives.finished()).await
    }
}

fn unreleased(error: DeploymentError) {
    tracing::warn!(error = %Report::new(error), "could not release the archives of a restore that is given up. The next `backup prune` does it");
}

impl Restoring<'_> {
    async fn settle(&self, request: Uuid, pause: &Pause, exchange: &Exchange, completed: CompletedRestore) -> Result<CompletedRestore, DeploymentError> {
        let Machines { state, claim, bound, operator, .. } = &self.machines;
        let work = self.work.progressed(Some(exchange));
        let with =
            |outcome: RestoreOutcome| completed.outcomes.iter().filter(move |(_, found)| **found == outcome).filter_map(|(&index, _)| Some((index, work.entries.get(index)?))).collect::<Vec<_>>();
        let (restored, lost) = (with(RestoreOutcome::Restored), with(RestoreOutcome::Lost));
        self.serve(&completed.databases).await?;
        self.renew_logins(request, restored.iter().map(|(_, entry)| *entry), pause).await?;
        let releasing = async || {
            let repository = self.archives.repository().await?;
            let ended = work.entries().filter(|(index, _)| lost.iter().all(|(lost, _)| lost != index)).filter_map(|(_, entry)| entry.source.archive());
            release(ended, claim, repository, request, *bound).await?;
            lost_machine::settle(claim, repository, &restored.iter().map(|(_, entry)| &entry.data).collect(), *bound).await
        };
        match (releasing().await, &completed.withdrawn) {
            (Err(error), Some(_)) => unreleased(error),
            (released, _) => released?,
        }
        let lost = lost.iter().flat_map(|(_, entry)| &entry.owners).cloned().collect::<BTreeSet<_>>();
        let stays = replacement::writers_for(state, &self.placement.dependencies, &lost).into_keys().chain(self.waiting()).chain(pause.deploys.iter().cloned()).collect::<BTreeSet<_>>();
        let unrelayed = completed.unrelayed.iter().flat_map(|database| {
            let writer = state.writer(&database.instance).ok().and_then(|server| server.machine);
            writer.into_iter().chain(state.relays_to(&state.services.address(&database.instance)).collect_vec()).map(Id::name)
        });
        let unrelayed = unrelayed.collect::<BTreeSet<_>>();
        let relay = format!("{}{}", service_prefix(&operator.project), HostDuty::OutboxRelay);
        let is_held = |machine: &Name, service: Option<&ServiceId>, owner: &Address| {
            let is_held_relay = service.is_some_and(|service| service.name == relay) && unrelayed.contains(machine);
            stays.contains(owner) || is_held_relay
        };
        resume(&self.machines, &pause.writers, is_held).await?;
        let former_archives = exchange.buckets.iter().map(|(&index, revised)| (index, revised.former_archives.clone())).collect();
        Ok(CompletedRestore { former_archives, ..completed })
    }

    async fn conflicts(&self, copies: &BTreeSet<usize>, are_installed: bool) -> Result<Vec<(Database, String)>, DeploymentError> {
        let entries = copies.iter().filter_map(|&index| self.work.entries.get(index)).filter(|entry| !self.machines.has_lost(entry));
        let entries = entries.filter_map(|entry| Some((entry.data.database()?.clone(), entry)));
        let reading = stream::iter(entries).then(async |(database, entry)| Ok::<_, DeploymentError>(self.destination(entry).await?.relays(are_installed).await?.map(|relays| (database, relays))));
        let restored = reading.try_filter_map(async |read| Ok(read)).try_collect::<BTreeMap<_, _>>().await?;
        let has_messages = restored.values().any(|Relays { former, copy }| former.is_some() || copy.is_some());
        let others = has_messages.then(|| self.databases()).into_iter().flatten().filter(|database| !restored.contains_key(database)).collect();
        let serving = self.serving(others).await?;
        let exchanged = restored.iter().map(|(database, Relays { former, copy })| (database.clone(), Participant::Restored { former: former.clone(), copy: copy.as_ref() }));
        let participants = exchanged.chain(serving).collect::<BTreeMap<_, _>>();
        let homes = homes(&self.placement.resources.instances).into_iter().map(|(queue, home)| (queue.to_owned(), home)).collect();
        let found = conflicts(&participants, &homes).into_iter().filter_map(|(database, conflict)| match conflict {
            Conflict::Unsent { queue, .. } if self.work.unsent.contains(queue) => None,
            Conflict::Unsent { queue, .. } => Some((database.clone(), format!("{conflict}. Their jobs would go on without the rows they were sent with. State `--unsent {queue}` to accept that"))),
            Conflict::Elsewhere { .. } | Conflict::Missing { .. } | Conflict::Lost { .. } | Conflict::Unrecognized { .. } | Conflict::UnreadReceiver { .. } | Conflict::UnreadSender { .. } =>
                Some((database.clone(), conflict.to_string())),
        });
        Ok(found.collect())
    }

    fn databases(&self) -> BTreeSet<Database> {
        let Machines { state, .. } = &self.machines;
        let recorded =
            state.services.instances.iter().filter_map(|(name, instance)| Some((name, instance.ownership.as_ref()?))).filter(|(_, ownership)| matches!(ownership.engine, Engine::Postgres(_)));
        let recorded = recorded.flat_map(|(instance, ownership)| ownership.shares.keys().map(|name| Database { instance: instance.clone(), name: name.clone() }));
        databases(&self.placement.resources.instances).chain(recorded).collect()
    }

    async fn serving(&self, databases: BTreeSet<Database>) -> Result<Vec<(Database, Participant<'static>)>, DeploymentError> {
        let Machines { operator, state, bound, .. } = &self.machines;
        let reached = databases.into_iter().filter(|database| state.writer(&database.instance).ok().and_then(|server| server.machine).is_none_or(|machine| !self.machines.is_lost(machine.name())));
        let reading = stream::iter(reached).map(async |database| {
            let (schema, runtime) = (Schema::default(), state.services.address(&database.instance).child(Segment::Runtime));
            let asking = async |server: &zirbana_postgres::Server<'_>| session(server, &database.name, None, async |connection| schema.relay_progress(connection, None).await).await;
            let progress = match Opened::of(operator, state, &runtime, state.object(&runtime)).await? {
                Some(opened) => Box::pin(opened.administer(state, *bound, None, async |server, _| asking(&server).await)).await?,
                None => {
                    let stored = state.writer(&database.instance)?;
                    let machine = stored.machine.ok_or_else(|| database.unmanaged())?.name();
                    let docker = &self.machines.reach(machine).await?.docker;
                    asking(&*ServiceTarget { docker, project: &operator.project, stored, bound: *bound }.postgres()?).await?
                }
            };
            Ok::<_, DeploymentError>(progress.map(|progress| (database, Participant::Serving(progress))))
        });
        reading.buffered(bound.get()).try_filter_map(async |read| Ok(read)).try_collect().await
    }
}
