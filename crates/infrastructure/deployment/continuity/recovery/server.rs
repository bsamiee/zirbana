use core::fmt;
use core::ops::ControlFlow;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use bytesize::ByteSize;
use futures::future::OptionFuture;
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities;
use zirbana::reference::{Address, Segment};
use zirbana_jobs::postgres::restoration::{Conflict, Participant, RelayProgress, conflicts};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::ServicePlacement;
use zirbana_postgres::docker::{self, IsolatedServer, Ready, RecoveryEnd, Serving, Successor, SuccessorStage, UnarchivedWal};
use zirbana_postgres::pgbackrest::{Archiving, BaseBackup, Target};
use zirbana_provisioning::errors::ChangeError;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Until};
use zirbana_provisioning::record::Record;
use zirbana_state::records::Fingerprint;
use zirbana_state::{Scope, StateFailure};

use super::former::{Forgotten, Retention};
use crate::application::copies::Waiting;
use crate::changes::change;
use crate::changes::execution::Executor;
use crate::continuity::archiving::{self, Turn, taking_turns};
use crate::continuity::replacement::{self, Machines, Writers, end_copies, observe, resume, settle_copies, stop};
use crate::continuity::restoration::Withdrawn;
use crate::continuity::{databases, lock_end, recoverability, refused};
use crate::definition::target::{environment, placement};
use crate::errors::ErrorReport;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::releases::converge_machine;
use crate::services::postgres::queues::{exchange::homes, session};
use crate::services::{RecordSource, ServiceTarget};
use crate::state::availability::Vacancy;
use crate::state::record::{Engine, Location};
use crate::state::work::continuity::{Data, Database, FormerData, Pause};
use crate::state::work::recovery::{RecoveredServer, ReturnStage, ServerReturn};
use crate::state::work::workloads::Purpose;
use crate::state::work::{Infrastructure, Resource, Work};
use crate::state::{Review, Snapshot, claimed, environment_scope};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const RECHECK: Duration = Duration::from_secs(2);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OPEN_RECOVERIES]

pub(crate) struct Open<'state> {
    address: &'state Address,
    pub(crate) work: &'state ServerReturn,
    stage: &'state ReturnStage,
    is_withdrawn: bool,
}

impl<'state> Open<'state> {
    pub(crate) fn of(state: &'state Snapshot) -> Option<Self> {
        state.records.iter().find_map(|(address, record)| {
            let open = record.open()?;
            let stage = open.receipt.as_ref().map_or(Some(const { &ReturnStage::Staging }), ServerReturn::receipt)?;
            Some(Self { address, work: ServerReturn::work(&open.work)?, stage, is_withdrawn: open.withdrawal.is_some() })
        })
    }

    const fn finishes_alone(&self) -> bool { self.is_withdrawn || self.stage.finishes_alone() }

    const fn has_paused(&self) -> bool { self.stage.has_paused() }

    pub(super) fn unfinished(&self) -> DeploymentError {
        let ServerReturn { environment, instance, .. } = self.work;
        let reason =
            format_args!("returns {instance} to {} already. Repeat its command, apply its saved plan, or give it up with `backup restore {environment} {instance} --withdraw`", self.work.target());
        refused(environment, reason)
    }
}

// --- [WAYS]

pub(crate) enum Way {
    Successor(Box<ServerReturn>),
    Databases,
    Supplier,
}

// --- [REPORTS]

#[serde_as]
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "ReturnedServer")]
pub struct Returned {
    #[serde(flatten)]
    pub recovery: ServerReturn,
    pub end: Option<RecoveryEnd>,
    pub is_serving: bool,
    pub former_directory: String,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub ended_logins: BTreeSet<String>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub passwordless_logins: BTreeSet<String>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub withheld_logins: BTreeSet<String>,
    #[serde_as(serialize_as = "Vec<ErrorReport>")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<String>")]
    pub unstarted: Vec<DeploymentError>,
}

impl Returned {
    fn new(recovery: ServerReturn, server: &RecoveredServer, unstarted: Vec<DeploymentError>) -> Self {
        let logins = server.logins().cloned().unwrap_or_default();
        let former_directory = recovery.successor.former_directory().to_owned();
        Self {
            recovery,
            end: server.end(),
            is_serving: matches!(server.successor, SuccessorStage::Serving(_)),
            former_directory,
            ended_logins: logins.ended,
            passwordless_logins: logins.passwordless,
            withheld_logins: logins.withheld,
            unstarted,
        }
    }

    pub(crate) fn failures(self) -> impl Iterator<Item = DeploymentError> {
        let Self { recovery: ServerReturn { instance, machine, .. }, is_serving, unstarted, .. } = self;
        let unreached = (!is_serving).then(|| refused(instance, format_args!("was ready to serve its recovered data when {machine} was lost, and does so once that machine returns")));
        unreached.into_iter().chain(unstarted)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "ServerRecoveryWithdrawal")]
pub struct Withdrawal {
    id: Uuid,
    backend: Name,
    pub(crate) environment: Name,
    instance: Name,
    machine: Name,
    keeps_recovered: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "FormerServer")]
pub struct Former {
    pub(crate) recovery: ServerReturn,
    directory: String,
}

// --- [PROCEDURE]

struct Recovering<'held> {
    run: &'held Run,
    operator: &'held Operator<'held>,
    named: &'held Environment,
    work: &'held ServerReturn,
    placement: &'held Intent,
    writers: Writers,
    machines: Machines<'held>,
    is_begun: bool,
    held: OnceCell<Pause>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [QUEUES]

pub(crate) async fn relay_progress((run, operator): (&Run, &Operator<'_>), state: &Snapshot, database: &Database) -> Result<Option<RelayProgress>, DeploymentError> {
    let reading = operator.administer(run, RecordSource::Plan(state), &database.instance, async |server| {
        session(&server, &database.name, None, async |connection| Schema::default().relay_progress(connection, None).await).await
    });
    reading.await
}

pub(crate) fn partners(placement: &Intent, state: &Snapshot, instance: &Name) -> (Vec<Database>, BTreeSet<Database>) {
    let instances = &placement.resources.instances;
    let is_reached = |database: &Database| state.writer(&database.instance).is_ok() || state.is_hosted(&database.instance);
    let recorded = state.services.instances.iter().filter(|(_, held)| matches!(held.engine(), Some(Engine::Postgres(_))));
    let recorded = recorded.flat_map(|(server, held)| held.ownership.iter().flat_map(|held| held.shares.keys()).map(|name| Database { instance: server.clone(), name: name.clone() }));
    let (own, recorded): (Vec<_>, Vec<_>) = recorded.partition(|database| *database.instance == *instance);
    let others = databases(instances).chain(recorded).chain(homes(instances).into_values()).filter(|database| *database.instance != *instance && is_reached(database));
    (own, others.collect())
}

pub(crate) async fn disagreements(
    (run, operator): (&Run, &Operator<'_>),
    (placement, state): (&Intent, &Snapshot),
    instance: &Name,
    copies: &BTreeMap<String, RelayProgress>,
    unsent: &BTreeSet<String>,
) -> Result<Vec<DeploymentError>, DeploymentError> {
    let instances = &placement.resources.instances;
    let current = async |database: Database| {
        let progress = relay_progress((run, operator), state, &database).await?;
        Ok::<_, DeploymentError>((database, progress))
    };
    let (own, others) = partners(placement, state, instance);
    let formers = stream::iter(own).then(&current).try_collect::<BTreeMap<_, _>>().await?;
    if copies.is_empty() && formers.values().all(Option::is_none) {
        return Ok(Vec::new());
    }
    let others = stream::iter(others).then(&current).try_collect::<Vec<_>>().await?;
    let restored = formers.into_iter().map(|(database, former)| {
        let copy = copies.get(&database.name);
        (database, Participant::Restored { former, copy })
    });
    let serving = others.into_iter().filter_map(|(database, progress)| Some((database, Participant::Serving(progress?))));
    let participants = restored.chain(serving).collect::<BTreeMap<_, _>>();
    let homes = homes(instances).into_iter().map(|(queue, home)| (queue.to_owned(), home)).collect();
    let found = conflicts(&participants, &homes).into_iter().filter_map(|(database, conflict)| match conflict {
        Conflict::Unsent { queue, .. } if unsent.contains(queue) => None,
        Conflict::Unsent { queue, .. } => Some(refused(database, format_args!("{conflict}. Their jobs would go on without the rows they were sent with. State `--unsent {queue}` to accept that"))),
        Conflict::Elsewhere { .. } | Conflict::Missing { .. } | Conflict::Lost { .. } | Conflict::Unrecognized { .. } | Conflict::UnreadReceiver { .. } | Conflict::UnreadSender { .. } =>
            Some(refused(database, conflict)),
    });
    Ok(found.collect())
}

// --- [PLANS]

async fn opened<'project>(run: &Run, document: &'project Document, name: &Name, host: &'project Host) -> Result<(Operator<'project>, &'project Environment), DeploymentError> {
    let named = environment(document, name)?;
    Ok((Operator::connecting(run, document, Some(named), host).access(run).await?, named))
}

pub(crate) async fn plan(
    run: &Run,
    document: &Document,
    environment: &Name,
    host: &Host,
    (instance, target): (&Name, Target),
    keep_until: Option<Timestamp>,
    unsent: BTreeSet<String>,
) -> Result<Way, DeploymentError> {
    let (operator, named) = opened(run, document, environment, host).await?;
    let state = run.bounded(async || operator.state().await).await?;
    if let Some(open) = Open::of(&state) {
        let is_same = *open.work.instance == *instance && open.work.target() == target && unsent.is_subset(&open.work.unsent);
        return is_same.then(|| Way::Successor(Box::new(open.work.clone()))).ok_or_else(|| open.unfinished());
    }
    let placement = placement(document, named, &state.native())?;
    let mut servers = placement.resources.instances.iter().filter(|placed| placed.hosting.engine() == Some(ServiceEngine::Postgres));
    if !servers.any(|placed| placed.name() == instance) {
        return Ok(Way::Supplier);
    }
    if state.services.members(instance).any(|server| server.member.slot.is_some()) {
        return Ok(Way::Databases);
    }
    super::Open::of(&state).map_or(Ok(()), |open| Err(open.unfinished()))?;
    let stored = state.writer(instance)?;
    let machine = stored.machine.ok_or_else(|| refused(instance, "has no recorded machine. Run `apply` first"))?.clone();
    let owners = stored.ownership()?.shares.values().cloned().collect::<BTreeSet<_>>();
    let (_, recovery) = archiving::recovery(run, &operator, named, &state, instance, target).await?;
    let kept = named.backup.as_ref().and_then(|backup| backup.continuous.as_ref()).map(|continuous| lock_end(quantities::Duration::from(continuous.keep)));
    let keep_until = keep_until.or(kept).filter(|until| *until > Timestamp::now()).ok_or_else(|| refused(environment, "state a future time with `--keep-until`"))?;
    let choosing = operator.serve(run, RecordSource::Plan(&state), instance, async |target| Ok(Successor::of(&target.postgres()?, recovery).await?));
    let successor = choosing.await?;
    let (backend, environment, instance) = (document.backend.clone().into(), environment.clone().into(), instance.clone().into());
    Ok(Way::Successor(Box::new(ServerReturn { id: Uuid::now_v7(), backend, environment, instance, machine, owners, successor, keep_until, unsent })))
}

impl ServerReturn {
    const fn target(&self) -> Target { self.successor.recovery().target() }

    fn address(&self) -> Result<Address, DeploymentError> { Ok(Address::from(Segment::Backup).child(Segment::Snapshot(Name::try_new(format!("restore-{}", self.id))?))) }

    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Returned, DeploymentError> {
        (*self.backend == document.backend).ok_or_else(|| refused(&self.environment, format_args!("the plan is for backend {}, and this definition declares {}", self.backend, document.backend)))?;
        let (operator, named) = opened(run, document, &self.environment, host).await?;
        let (ended, unstarted) = Box::pin(self.converge(run, &operator, named)).await;
        match ended {
            Ok(server) => {
                recoverability::follow(run, document, named, host).await;
                Ok(Returned::new(self, &server, unstarted))
            }
            Err(failure) => DeploymentError::cleaned(Err(failure), DeploymentError::all(unstarted)),
        }
    }

    async fn finish(&self, run: &Run, operator: &Operator<'_>) -> Result<(), DeploymentError> {
        let (address, document) = (self.address()?, operator.document);
        let (operator, named) = opened(run, document, &self.environment, operator.host).await?;
        let (ended, unstarted) = Box::pin(self.converge(run, &operator, named)).await;
        let state = run.bounded(async || operator.state().await).await?;
        let is_open = state.record(&address).is_some_and(|record| record.open().is_some());
        let failed = ended.err().filter(|_| is_open);
        DeploymentError::all(failed.into_iter().chain(unstarted))
    }

    async fn restarted(&self, run: &Run, operator: &Operator<'_>, named: &Environment) -> Vec<DeploymentError> {
        let restarting = async || {
            let state = run.bounded(async || operator.state().await).await?;
            let dependencies = placement(operator.document, named, &state.native())?.dependencies;
            let owners = replacement::writers_for(&state, &dependencies, &self.owners).into_keys().collect();
            settle_copies(run, operator, &state, &owners, |waiting| matches!(waiting, Waiting::Claimed(_) | Waiting::Unavailable { .. } | Waiting::Outdated { .. })).await
        };
        let restarted = OptionFuture::from(run.interrupted().now_or_never().is_none().then(|| Box::pin(restarting()))).await;
        restarted.map_or_default(|started| started.unwrap_or_else(|failure| vec![failure]))
    }

    fn scope(&self, stage: &ReturnStage, document: &Document, named: &Environment, state: &Snapshot) -> Scope {
        let own = state.services.address(&self.instance);
        match stage {
            ReturnStage::Installing { .. } => {
                let machines = named.machines.iter().map(|machine| &machine.id).chain(state.hosts.keys()).chain(state.conditions.keys()).map(Address::from);
                let apps = document.apps.iter().map(|app| Address::from(&app.id)).chain(state.replicas.keys().map(|process| process.root().clone().into()));
                let servers = state.services.instances.keys().map(|instance| state.services.address(instance)).filter(|server| *server != own);
                Scope::everything().except(machines.chain(apps).chain(servers).map(|other| other.operation()))
            }
            ReturnStage::Pausing { .. } | ReturnStage::Sealing { .. } | ReturnStage::Resuming { .. } | ReturnStage::Undoing { pause: Some(_), .. } => environment_scope(),
            ReturnStage::Staging | ReturnStage::Archiving { .. } | ReturnStage::Ending { .. } | ReturnStage::Undoing { pause: None, .. } =>
                Scope::write([Address::from(Segment::Backup)]).reading([claimed(&own)]),
        }
    }

    async fn converge(&self, run: &Run, operator: &Operator<'_>, named: &Environment) -> (Result<RecoveredServer, DeploymentError>, Vec<DeploymentError>) {
        let mut started = None;
        let advancing = async {
            let (address, command) = (self.address()?, format!("backup restore {} {} {}", self.environment, self.instance, self.id));
            loop {
                let state = run.bounded(async || operator.state().await).await?;
                let open = Open::of(&state).filter(|open| *open.address == address);
                let stage = open.as_ref().map_or(const { &ReturnStage::Staging }, |open| open.stage);
                let is_due = open.as_ref().is_some_and(|open| !open.is_withdrawn) && state.retains_work(self.machine.name());
                let staging = OptionFuture::from((is_due && matches!(stage, ReturnStage::Staging)).then(|| self.stage(run, (operator, named), &state)));
                let failed = match staging.await.transpose() {
                    Ok(_) => None,
                    Err(failure) if failure.class() == FailureClass::Retry || run.interrupted().now_or_never().is_some() => return Err(failure),
                    Err(failure) => {
                        self.withdraw(run, operator, Report::new(&failure).to_string()).await?;
                        Some(failure)
                    }
                };
                if let ReturnStage::Archiving { serving } = stage {
                    if started.is_none() {
                        started = Some(self.restarted(run, operator, named).await);
                    }
                    OptionFuture::from(is_due.then(|| self.archive(run, (operator, named), &state, serving))).await.transpose()?;
                }
                let scope = self.scope(stage, operator.document, named, &state);
                let advancing = operator.overlapping(run, scope, &command, async |review| Box::pin(self.advance(run, (operator, named), review)).await);
                match (advancing.await, failed) {
                    (Ok(ControlFlow::Continue(())), _) => (),
                    (Ok(ControlFlow::Break(server)), _) => return Ok(server),
                    (Err(_), Some(failure)) | (Err(failure), None) => return Err::<_, DeploymentError>(failure),
                }
            }
        };
        let ended = advancing.await;
        match started {
            Some(unstarted) => (ended, unstarted),
            None => (ended, self.restarted(run, operator, named).await),
        }
    }

    async fn advance(&self, run: &Run, (operator, named): (&Operator<'_>, &Environment), review: Review<'_>) -> Result<ControlFlow<RecoveredServer>, DeploymentError> {
        let (address, state) = (self.address()?, review.state());
        state.require_idle(&self.environment, Some(&address))?;
        if let Some(server) = self.completed(state.record(&address))? {
            return Ok(ControlFlow::Break(server.clone()));
        }
        let open = Open::of(&state);
        open.as_ref().filter(|open| open.work != self).map_or(Ok(()), |other| Err(other.unfinished()))?;
        super::Open::of(&state).map_or(Ok(()), |other| Err(other.unfinished()))?;
        let placement = placement(operator.document, named, &state.native())?;
        let claim = review.claim;
        let writers = Writers::for_data(&state, &placement.dependencies, &self.owners, BTreeSet::from([self.machine.name().clone()]));
        let machines = Machines::new(operator, &state, claim, run.parallel);
        let is_begun = open.is_some();
        let recovering = Recovering { run, operator, named, work: self, placement: &placement, writers, machines, is_begun, held: OnceCell::new() };
        if !is_begun {
            run.bounded(async || recovering.review().await).await?;
        }
        review.accept().await?;
        let recover = Change { within: None, ..change(&state, address.clone(), Action::Run, self.clone().into()) };
        let executed = Executor { run, claim, .. }.execute(Graph::new([recover], [])?, async |step| Box::pin(recovering.proceed(step)).await).await;
        let ended = claim.state();
        match (ended.record(&address).and_then(Record::stage::<ReturnStage>), executed.completed()) {
            (Some(stage), Err(failure)) => {
                let needed = self.scope(&stage, operator.document, named, &ended);
                let is_claimed = is_begun && needed.excess(claim.scope()).is_none() && claim.scope().excess(&needed).is_none();
                if is_claimed || !failure.is_unfinished() || run.interrupted().now_or_never().is_some() { Err(failure) } else { Ok(ControlFlow::Continue(())) }
            }
            (None, Err(failure)) => Err(failure),
            (_, Ok(_)) => ended.outputs::<Self>(&address).cloned().map(ControlFlow::Break).ok_or_else(|| refused(self.id, "recorded no result")),
        }
    }

    fn completed<'record>(&self, record: Option<&'record Record<Infrastructure>>) -> Result<Option<&'record RecoveredServer>, DeploymentError> {
        let Some(record) = record.filter(|record| record.open().is_none()) else { return Ok(None) };
        match (&record.current, record.removed()) {
            (_, Some(_)) => Err(refused(self.id, "its former data was already removed")),
            (Some(done), None) if matches!(&done.work, Work::ServerRecovery(work) if work == self) => Ok(done.outputs().and_then(|outputs| Self::outputs(&outputs.values))),
            (Some(_), None) => Err(refused(self.id, "a different recovery already completed under this ID")),
            (None, None) => Ok(None),
        }
    }
}

// --- [STAGES]

impl Recovering<'_> {
    async fn proceed(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let server = step.proceed(ReturnStage::Staging, async |step, stage| self.perform(step, stage).await, ReturnStage::undo).await?;
        Ok(ServerReturn::complete(server, ()))
    }

    async fn perform(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, stage: ReturnStage) -> Result<Next<ReturnStage, RecoveredServer>, DeploymentError> {
        let is_lost = self.machines.is_lost(self.work.machine.name());
        let widened = |stage: ReturnStage| {
            let claim = self.machines.claim;
            let needed = self.work.scope(&stage, self.operator.document, self.named, &claim.state());
            if needed.excess(claim.scope()).is_none() { Next::Stage(stage) } else { Next::Wait { stage, until: Until::NextRun, reason: "the recovery needs another claim to go on".to_owned() } }
        };
        match stage {
            ReturnStage::Staging | ReturnStage::Pausing { .. } | ReturnStage::Sealing { .. } if is_lost =>
                Err(refused(&self.work.instance, format_args!("stands on {}, which is lost. Its replacement gets the newest instant of the archive", self.work.machine))),
            ReturnStage::Staging if !self.is_begun => Ok(Next::Wait { stage: ReturnStage::Staging, until: Until::NextRun, reason: "its log is replayed while other work goes on".to_owned() }),
            ReturnStage::Staging => {
                let recovered = step.bounded(self.work.stage(self.run, (self.operator, self.named), self.machines.state)).await??;
                self.require_unchanged()?;
                DeploymentError::all(step.bounded(self.conflicts(&recovered)).await??)?;
                Ok(widened(ReturnStage::Pausing { pause: Pause::default(), recovered }))
            }
            ReturnStage::Pausing { pause, recovered } => {
                if let Some(reason) = step.bounded(end_copies(self.run, self.operator, self.machines.claim, &self.writers)).await?? {
                    return Ok(Next::Wait { stage: ReturnStage::Pausing { pause, recovered }, until: Until::After(RECHECK), reason });
                }
                let pause = self.hold(step, &pause, |pause| ReturnStage::Pausing { pause, recovered: recovered.clone() }).await?;
                DeploymentError::all(step.bounded(self.conflicts(&recovered)).await??)?;
                Ok(Next::Stage(ReturnStage::Sealing { pause, recovered }))
            }
            ReturnStage::Sealing { pause, recovered } => {
                let pause = self.hold(step, &pause, |pause| ReturnStage::Sealing { pause, recovered: recovered.clone() }).await?;
                step.admit().await?;
                let ready = step.bounded(self.prepare(&recovered)).await??;
                Ok(widened(ReturnStage::Installing { pause, ready }))
            }
            ReturnStage::Installing { pause, ready } if is_lost => Ok(widened(ReturnStage::Resuming { pause, server: RecoveredServer { successor: SuccessorStage::Ready(ready) } })),
            ReturnStage::Installing { pause, ready } => {
                step.admit().await?;
                let serving = step.bounded(Box::pin(self.install(&ready))).await??;
                Ok(widened(ReturnStage::Resuming { pause, server: RecoveredServer { successor: SuccessorStage::Serving(serving) } }))
            }
            ReturnStage::Resuming { pause, server } => {
                step.bounded(self.resume(&pause)).await??;
                Ok(match server.successor {
                    SuccessorStage::Serving(serving) if !is_lost => Next::Wait {
                        stage: ReturnStage::Archiving { serving },
                        until: Until::NextRun,
                        reason: "programs run again, and the full base backup of the new timeline follows beside them".to_owned(),
                    },
                    successor => Next::Complete(RecoveredServer { successor }),
                })
            }
            ReturnStage::Archiving { serving } => Ok(Next::Complete(RecoveredServer { successor: SuccessorStage::Serving(serving) })),
            ReturnStage::Ending { server } => Ok(Next::Complete(server)),
            ReturnStage::Undoing { pause, reason } => {
                let undoing = OptionFuture::from((!is_lost).then(|| self.serving(async |server| Ok(self.work.successor.undo(&server).await?))));
                step.bounded(undoing).await?.transpose()?;
                match pause {
                    Some(pause) => {
                        step.bounded(self.resume(&pause)).await??;
                        Ok(Next::Stage(ReturnStage::Undoing { pause: None, reason }))
                    }
                    None => Ok(Next::Undone { reason }),
                }
            }
        }
    }

    async fn hold(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, pause: &Pause, stage: impl FnOnce(Pause) -> ReturnStage) -> Result<Pause, DeploymentError> {
        let holding = async || {
            let held = Pause { writers: step.bounded(observe(self.run, &self.machines, &self.writers, pause.writers.clone())).await??, ..Pause::default() };
            if held != *pause {
                step.submit(stage(held.clone())).await?;
            }
            step.bounded(stop(&self.machines, &held.writers)).await??;
            Ok::<_, DeploymentError>(held)
        };
        self.held.get_or_try_init(holding).await.cloned()
    }

    async fn resume(&self, pause: &Pause) -> Result<(), DeploymentError> {
        let waiting = replacement::writers(&self.machines.claim.state(), &self.placement.dependencies).into_keys().collect::<BTreeSet<_>>();
        resume(&self.machines, &pause.writers, |_, _, owner| waiting.contains(owner)).await
    }
}

// --- [REVIEW]

impl Recovering<'_> {
    async fn review(&self) -> Result<(), DeploymentError> {
        let ServerReturn { instance, keep_until, .. } = self.work;
        (*keep_until > Timestamp::now()).ok_or_else(|| refused(instance, "the plan expired. Plan the recovery again"))?;
        self.require_unchanged()?;
        self.writers.require_unpaused(&self.machines).await
    }

    fn require_unchanged(&self) -> Result<(), DeploymentError> {
        let (ServerReturn { instance, machine, owners, .. }, state) = (self.work, self.machines.state);
        let stored = state.writer(instance)?;
        let is_same = stored.machine == Some(machine) && stored.ownership()?.shares.values().all(|owner| owners.contains(owner)) && state.services.members(instance).count() == 1;
        is_same.ok_or_else(|| refused(instance, "has another machine, other databases or standbys since the plan. Plan the recovery again"))
    }

    async fn conflicts(&self, recovered: &Successor<docker::Recovered>) -> Result<Vec<DeploymentError>, DeploymentError> {
        let ServerReturn { instance, unsent, .. } = self.work;
        let (schema, state) = (&Schema::default(), self.machines.claim.state());
        let own = state.services.stored(instance)?.ownership()?.shares.keys().cloned().collect::<BTreeSet<_>>();
        let statement = schema.relay_progress_statement();
        let reading = async |isolated: IsolatedServer<'_>| {
            const PRESENT: &str = "SELECT to_jsonb(datname) FROM pg_catalog.pg_database WHERE datallowconn AND NOT datistemplate";
            const INSTALLED: &str = "SELECT to_jsonb(to_regclass('jobs.installation') IS NOT NULL)";
            let mut copies = BTreeMap::new();
            for database in isolated.read::<String>("postgres", PRESENT).await?.into_iter().filter(|database| own.contains(database)) {
                if isolated.read::<bool>(&database, INSTALLED).await?.contains(&true) {
                    let progress = isolated.read::<RelayProgress>(&database, &statement).await?.pop();
                    copies.extend(progress.map(|progress| (database, progress)));
                }
            }
            Ok(copies)
        };
        let copies = self.serving(async |server| Ok(recovered.with_recovered(&server, reading).await?)).await?;
        disagreements((self.run, self.operator), (self.placement, &state), instance, &copies, unsent).await
    }
}

// --- [SERVER]

impl ServerReturn {
    async fn serving<T>(
        &self,
        (run, operator): (&Run, &Operator<'_>),
        records: RecordSource<'_>,
        work: impl AsyncFnOnce(docker::Instance<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let reached = async |target: ServiceTarget<'_>| run.settling(work(target.postgres()?), target.docker.finished()).await;
        operator.serve(run, records, &self.instance, reached).await
    }

    async fn archived(&self, (operator, named): (&Operator<'_>, &Environment), placement: &Intent) -> Result<Archiving, DeploymentError> {
        let servers = archiving::servers(&operator.document.backend, named, &placement.resources.instances, &operator.accounts).await?;
        let own = servers.into_iter().find(|(name, _)| *name == *self.instance);
        own.map(|(_, archiving)| archiving).ok_or_else(|| refused(&self.instance, "has no continuous archive any more. State `continuous` in `backups(…)` again"))
    }

    async fn stage(&self, run: &Run, (operator, named): (&Operator<'_>, &Environment), state: &Snapshot) -> Result<Successor<docker::Recovered>, DeploymentError> {
        let (archiving, successor) = (&self.archived((operator, named), &placement(operator.document, named, &state.native())?).await?, &self.successor);
        let replaying = async |server: docker::Instance<'_>| {
            archiving::following(&server, archiving, successor.recovery(), async |recovery| Ok(successor.along(recovery.clone()).stage(&server, archiving).await?)).await
        };
        taking_turns(operator, named, &self.instance, async |_: Turn| self.serving((run, operator), RecordSource::Plan(state), replaying).await).await
    }

    async fn archive(&self, run: &Run, (operator, named): (&Operator<'_>, &Environment), state: &Snapshot, serving: &Successor<Serving>) -> Result<(), DeploymentError> {
        let archiving = &self.archived((operator, named), &placement(operator.document, named, &state.native())?).await?;
        let copying = async |turn: Turn| self.serving((run, operator), RecordSource::Plan(state), async |server| Ok(serving.archive(&server, archiving, &turn).await?)).await;
        taking_turns(operator, named, &self.instance, copying).await
    }
}

impl Recovering<'_> {
    async fn serving<T>(&self, work: impl AsyncFnOnce(docker::Instance<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.work.serving((self.run, self.operator), RecordSource::Claim(self.machines.claim), work).await
    }

    async fn archived(&self) -> Result<Archiving, DeploymentError> { self.work.archived((self.operator, self.named), self.placement).await }

    async fn prepare(&self, recovered: &Successor<docker::Recovered>) -> Result<Successor<Ready>, DeploymentError> {
        let (archiving, state) = (&self.archived().await?, self.machines.claim.state());
        let logins = &state.valid_logins(&self.work.instance)?;
        self.serving(async |server| Ok(recovered.prepare(&server, archiving, logins, UnarchivedWal::Refuse).await?)).await
    }

    async fn install(&self, ready: &Successor<Ready>) -> Result<Successor<Serving>, DeploymentError> {
        let Self { run, operator, named, work: ServerReturn { instance, machine, .. }, .. } = self;
        let claim = self.machines.claim;
        let declared: &Machine =
            named.machines.iter().find(|declared| declared.id == *machine).ok_or_else(|| refused(instance, format_args!("stands on {machine}, which the definition no longer declares")))?;
        let (address, returned) = (claim.state().services.address(instance), Fingerprint::of(&self.work.id)?);
        let directing = claim.update(|draft| {
            let member = draft.services.instances.get_mut(instance).and_then(|held| held.members.get_mut(&Location::from(Some(machine))));
            member.into_iter().for_each(|member| member.directory = Some(ready.directory()));
            draft.writers.get_mut(&address).into_iter().for_each(|replication| (replication.timeline, replication.quorum) = (ready.stage.end.timeline, None));
            let runs = draft.last_runs.iter_mut().filter(|(task, _)| self.writers.owners.iter().any(|owner| owner.contains(task)));
            runs.filter_map(|(_, run)| if let Purpose::Release { data, .. } = &mut run.purpose { Some(data) } else { None }).for_each(|data| *data = returned);
            Ok::<_, StateFailure>(())
        });
        directing.await?;
        let mut left = Vec::new();
        let starting = async |_: &docker::Instance<'_>| {
            left.extend(Box::pin(converge_machine(run, operator, claim, declared)).await?.into_errors());
            Ok::<_, DeploymentError>(())
        };
        let installed = self.serving(async |server| ready.install(&server, starting).await).await;
        match installed {
            Ok(serving) => {
                left.into_iter().for_each(|error| tracing::warn!(%machine, error = %Report::new(error), "something beside the recovered server does not run"));
                Ok(serving)
            }
            failed => DeploymentError::cleaned(failed, DeploymentError::all(left)),
        }
    }
}

// --- [CONTINUATION]

pub(super) async fn go_on(run: &Run, operator: &Operator<'_>, is_due: impl Fn(&ReturnStage) -> bool) -> Result<(), DeploymentError> {
    let state = run.bounded(async || operator.state().await).await?;
    let Some(open) = Open::of(&state).filter(|open| open.finishes_alone() && is_due(open.stage)) else { return Ok(()) };
    Box::pin(open.work.finish(run, operator)).await
}

pub(super) async fn withdraw_for(run: &Run, operator: &Operator<'_>, machine: &Machine) -> Result<Vacancy, DeploymentError> {
    let state = run.bounded(async || operator.state().await).await?;
    let Some(open) = Open::of(&state).filter(|open| open.work.machine == machine.id) else { return Ok(Vacancy::Ready) };
    let withdrawing =
        (!open.finishes_alone() && !state.availability(machine).accepts_work()).then(|| open.work.withdraw(run, operator, format!("{} leaves service, and the server stands on it", machine.id)));
    match OptionFuture::from(withdrawing).await.transpose() {
        Ok(_) => Ok(Vacancy::Waiting { reason: format!("the recovery of {} on it ends first", open.work.instance) }),
        Err(failure) => match failure.find() {
            Some(held @ StateFailure::Held { .. }) => Ok(Vacancy::Waiting { reason: held.to_string() }),
            _ => Err(failure),
        },
    }
}

// --- [WITHDRAWAL]

pub(crate) async fn withdrawal(run: &Run, document: &Document, environment: &Name, host: &Host, instance: Option<&Name>) -> Result<Option<Withdrawal>, DeploymentError> {
    let (operator, _) = opened(run, document, environment, host).await?;
    let state = run.bounded(async || operator.state().await).await?;
    let Some(open) = Open::of(&state).filter(|open| instance.is_none_or(|instance| *open.work.instance == *instance)) else { return Ok(None) };
    let ServerReturn { id, backend, environment, instance, machine, .. } = open.work.clone();
    match open.stage {
        ReturnStage::Installing { .. } =>
            Err(refused(&instance, format_args!("changes over to its recovered data already, and goes on by itself. To go back, return it to the instant before {}", open.work.target()))),
        ReturnStage::Staging
        | ReturnStage::Pausing { .. }
        | ReturnStage::Sealing { .. }
        | ReturnStage::Resuming { .. }
        | ReturnStage::Archiving { .. }
        | ReturnStage::Ending { .. }
        | ReturnStage::Undoing { .. } => {
            let keeps_recovered = matches!(open.stage, ReturnStage::Resuming { .. } | ReturnStage::Archiving { .. } | ReturnStage::Ending { .. });
            Ok(Some(Withdrawal { id, backend: backend.0, environment: environment.0, instance: instance.0, machine: machine.name().clone(), keeps_recovered }))
        }
    }
}

impl ServerReturn {
    async fn withdraw(&self, run: &Run, operator: &Operator<'_>, reason: String) -> Result<(), DeploymentError> {
        let address = self.address()?;
        let withdrawing = operator.claimed(run, Scope::write([Address::from(Segment::Backup)]), format!("backup restore {} {} --withdraw", self.environment, self.instance), async |claim| {
            let withdrawn = claim.record(&address, |record| match record.stage::<ReturnStage>() {
                Some(_) => record.withdraw(reason, ReturnStage::undo::<DeploymentError>),
                None => {
                    record.reject(reason);
                    Ok(())
                }
            });
            withdrawn.await?.map_err(|fault| refused(&self.instance, format_args!("cannot be left where it was, as {fault}")))
        });
        withdrawing.await
    }
}

impl Withdrawal {
    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Withdrawn, DeploymentError> {
        (self.backend == document.backend).ok_or_else(|| refused(&self.environment, "the plan is for another backend"))?;
        let (operator, _) = opened(run, document, &self.environment, host).await?;
        let state = run.bounded(async || operator.state().await).await?;
        let open = Open::of(&state).filter(|open| open.work.id == self.id).ok_or_else(|| refused(&self.instance, "its recovery is no longer open. Preview giving it up again"))?;
        open.work.withdraw(run, &operator, "an operator gave it up".to_owned()).await?;
        open.work.finish(run, &operator).await?;
        Ok(Withdrawn { instance: self.instance, server: format!("machine:{}", self.machine) })
    }
}

// --- [FORMER_DATA]

fn returned(state: &Snapshot) -> impl Iterator<Item = (&ServerReturn, &Successor<Serving>)> {
    state.records.values().filter_map(|record| {
        let request = record.current.as_ref()?;
        let server = ServerReturn::outputs(&request.outputs()?.values)?;
        if let SuccessorStage::Serving(serving) = &server.successor { Some((ServerReturn::work(&request.work)?, serving)) } else { None }
    })
}

pub(super) fn retaining(state: &Snapshot) -> impl Iterator<Item = (Name, Retention)> {
    let now = Timestamp::now();
    let former = returned(state).filter(move |(recovery, _)| recovery.keep_until > now).map(|(recovery, _)| (recovery.instance.0.clone(), Retention::Former(recovery.keep_until)));
    former.chain(Open::of(state).map(|open| (open.work.instance.0.clone(), Retention::Restoring)))
}

pub(super) fn paused(state: &Snapshot) -> BTreeSet<Address> { Open::of(state).filter(Open::has_paused).map_or_default(|open| open.work.owners.clone()) }

pub(crate) async fn former(run: &Run, document: &Document, environment: &Name, host: &Host, id: Uuid) -> Result<Option<Former>, DeploymentError> {
    let (operator, _) = opened(run, document, environment, host).await?;
    let state = run.bounded(async || operator.state().await).await?;
    Ok(returned(&state).find(|(recovery, _)| recovery.id == id).map(|(recovery, serving)| Former { recovery: recovery.clone(), directory: serving.former_directory().to_owned() }))
}

impl Former {
    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Forgotten, DeploymentError> {
        let Self { recovery: recovery @ ServerReturn { id, backend, environment, instance, keep_until, .. }, directory } = &self;
        (**backend == document.backend).ok_or_else(|| refused(id, format_args!("the plan is for backend {backend}, and this definition declares {}", document.backend)))?;
        let (operator, _) = opened(run, document, environment, host).await?;
        let address = recovery.address()?;
        let forgetting = operator.reviewed(run, environment_scope(), format!("backup forget {environment} {id}"), async |review| {
            let state = review.state();
            if state.record(&address).and_then(Record::removed).is_some_and(|removed| matches!(&removed.work, Work::ServerRecovery(work) if work == recovery)) {
                return Ok(());
            }
            let (_, serving) = returned(&state).find(|(current, _)| *current == recovery).ok_or_else(|| refused(id, "has no retained former data"))?;
            (Timestamp::now() >= *keep_until).ok_or_else(|| refused(id, format_args!("keeps its former data until {keep_until}")))?;
            let claim = review.accept().await?;
            operator.serve(run, RecordSource::Claim(claim), instance, async |target| Ok(serving.forget(&target.postgres()?).await?)).await?;
            let removing = claim.record(&address, |record| {
                record.intend(&address, Action::Remove, recovery.clone().into(), None, None)?;
                record.complete(Outputs::default());
                Ok::<_, ChangeError<Address>>(())
            });
            Ok(removing.await??)
        });
        forgetting.await?;
        let state = run.bounded(async || operator.state().await).await?;
        let named = |name: &String| Data::Database(Database { instance: instance.clone(), name: name.clone() });
        let databases = state.services.stored(instance)?.ownership()?.shares.keys().map(named);
        Ok(Forgotten { environment: environment.0.clone(), id: *id, removed: databases.map(|data| FormerData { data, location: directory.clone() }).collect() })
    }
}

// --- [TEXT]

impl fmt::Display for ServerReturn {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, instance, machine, owners, successor, keep_until, unsent, .. } = self;
        let recovery = successor.recovery();
        let BaseBackup { label, completed, bytes, .. } = recovery.backup();
        writeln!(out, "Return the whole server {instance} of {environment} on {machine} to {}, on timeline {}", recovery.target(), recovery.timeline())?;
        writeln!(out, "  Starts from base backup {label} of {completed} and replays at most {} of its log", ByteSize(recovery.replayed_bytes()))?;
        writeln!(out, "  Needs up to {} beside the present data. {instance} serves until its successor is ready", ByteSize(*bytes))?;
        writeln!(out, "  All its databases return, and what was written since is gone for {}", owners.iter().format(", "))?;
        writeln!(out, "  Their programs stop only while the servers change. A full base backup of the new timeline follows while they run")?;
        unsent.iter().try_for_each(|queue| writeln!(out, "  Jobs of {queue} that the archive never sent go on without the rows they were sent with"))?;
        writeln!(out, "  The present data stays in {} until {keep_until}, when `backup forget {environment} {}` removes it", successor.former_directory(), self.id)
    }
}

impl fmt::Display for Returned {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { recovery: ServerReturn { id, environment, instance, keep_until, .. }, end, is_serving, former_directory, ended_logins, passwordless_logins, withheld_logins, unstarted } = self;
        match (is_serving, end) {
            (true, Some(end)) => writeln!(out, "{instance} of {environment} serves what it held at {end}")?,
            _ => writeln!(out, "{instance} of {environment} serves its recovered data once its machine returns")?,
        }
        let logins = [
            (ended_logins, "ended, as they are valid no longer"),
            (passwordless_logins, "have no password until you set one"),
            (withheld_logins, "wait for the next `apply`, as they need roles made since"),
        ];
        logins.iter().filter(|(logins, _)| !logins.is_empty()).try_for_each(|(logins, state)| writeln!(out, "  Logins that {state}: {}", logins.iter().format(", ")))?;
        writeln!(out, "  Its former data stays in {former_directory} until {keep_until}. `backup forget {environment} {id}` removes it after that")?;
        unstarted.iter().try_for_each(|failure| writeln!(out, "  Does not run again yet: {}", Report::new(failure)))
    }
}

impl fmt::Display for Withdrawal {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, instance, machine, keeps_recovered, .. } = self;
        writeln!(out, "Give up the recovery of {instance} in {environment}")?;
        if *keeps_recovered {
            writeln!(out, "  {instance} keeps its recovered data. Programs that do not start again are left to `apply`, and the next base backup to its timer")
        } else {
            writeln!(out, "  {instance} goes on with its present data on machine:{machine}")
        }
    }
}

impl fmt::Display for Former {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { recovery: ServerReturn { environment, instance, keep_until, .. }, directory } = self;
        writeln!(out, "The former data of {instance} in {environment} at {directory} can be removed after {keep_until}")
    }
}
