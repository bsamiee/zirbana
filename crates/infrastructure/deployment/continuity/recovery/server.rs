use core::time::Duration;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use bytesize::ByteSize;
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::daemon::HostDuty;
use zirbana::names::Name;
use zirbana::quantities;
use zirbana::reference::{Address, Id, Kind};
use zirbana_jobs::postgres::restoration::{Conflict, Participant, RelayProgress, conflicts};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_placement::placement::Intent;
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::{self, IsolatedServer, OfflineServer, Ready, RecoveredLogins, RecoveryEnd, Serving, Successor, UnarchivedWal};
use zirbana_postgres::pgbackrest::{Archiving, BaseBackup, Recovery, Target};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::procedure::{Next, Until, Withdrawal};
use zirbana_state::StateFailure;
use zirbana_state::records::Fingerprint;

use super::{Cutover, FormerContents, Open, Procedure, Remains, RestoreResult, completed};
use crate::DeploymentError;
use crate::continuity::archiving::{self, Turn};
use crate::continuity::loading::Relays;
use crate::continuity::writers::CONTENT_DUTIES;
use crate::continuity::{databases, lock_end, refused};
use crate::definition::target::placement;
use crate::operator::{Claimed, Operator};
use crate::services::postgres::queues::{exchange::homes, session};
use crate::services::{RecordSource, ServiceTarget};
use crate::state::Snapshot;
use crate::state::record::{Engine, Location};
use crate::state::work::Infrastructure;
use crate::state::work::continuity::{Data, Database, FormerData, Pause, RecoveryStage};
use crate::state::work::recovery::{RecoveredServer, ReturnStage, ServerReturn};
use crate::state::work::workloads::Purpose;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "ReturnedServer")]
pub struct Returned {
    #[serde(flatten)]
    pub recovery: ServerReturn,
    pub end: RecoveryEnd,
    pub is_serving: bool,
    pub former_directory: String,
    pub logins: RecoveredLogins,
}

impl Returned {
    fn new(recovery: ServerReturn, server: &RecoveredServer) -> Self {
        let (end, logins) = server.result();
        let former_directory = recovery.successor.former_directory().to_owned();
        Self { recovery, end, is_serving: matches!(server, RecoveredServer::Serving(_)), former_directory, logins: logins.clone() }
    }

    pub(super) fn missed(&self) -> Option<DeploymentError> {
        let ServerReturn { instance, machine, .. } = &self.recovery;
        (!self.is_serving).then(|| refused(instance, format_args!("was ready to serve its recovered data when {machine} was lost, and does so once that machine returns")))
    }
}

// --- [PROCEDURE]

impl Procedure for ServerReturn {
    fn id(&self) -> Uuid { self.id }

    fn title(&self) -> String { format!("the return of {} to {}", self.instance, self.target()) }

    fn owners(&self) -> BTreeSet<Address> { self.owners.clone() }

    fn duties(&self) -> Vec<(Name, HostDuty)> { iter::chain(CONTENT_DUTIES, [HostDuty::BaseBackup]).map(|duty| (self.machine.name().clone(), duty)).collect() }

    fn reads(&self, state: &Snapshot) -> BTreeSet<Address> { BTreeSet::from([state.services.address(&self.instance)]) }

    // --- [STAGES]

    fn operates(&self, stage: &ReturnStage, state: &Snapshot) -> BTreeSet<Address> { if matches!(stage, ReturnStage::Installing { .. }) { self.reads(state) } else { BTreeSet::new() } }

    fn without(&self, stage: &ReturnStage, machine: &Id<{ Kind::Machine }>, _: &Snapshot) -> Option<ReturnStage> { (self.machine == *machine).then(|| stage.clone()) }

    // --- [EXECUTION]

    async fn begin_unclaimed(&self, operator: &Operator<'_>, state: &Snapshot, stage: &ReturnStage) -> Result<(), DeploymentError> {
        if !state.retains_work(self.machine.name()) {
            return Ok(());
        }
        let ReturnStage::Archiving { serving } = stage else { return self.stage(operator, state).await.map(drop) };
        let archiving = &self.archived(operator, &placement(operator.document, operator.environment, &state.native())?).await?;
        let copying = async |turn: Turn| self.serving(operator, RecordSource::Plan(state), async |server| Ok(serving.archive(&server, archiving, &turn).await?)).await;
        operator.taking_turns(&self.instance, copying).await
    }

    async fn review(&self, cutover: &Cutover<'_>) -> Result<(), DeploymentError> {
        (self.keep_until > Timestamp::now()).ok_or_else(|| refused(&self.instance, "the plan expired. Plan the recovery again"))?;
        self.require_unchanged(cutover.machines.state)?;
        cutover.machines.claimed.require_unpaused(&cutover.writers).await
    }

    async fn perform(&self, cutover: &Cutover<'_>, step: &mut Step<'_, Infrastructure, DeploymentError>, stage: ReturnStage) -> Result<Next<ReturnStage, RecoveredServer>, DeploymentError> {
        const RECHECK: Duration = Duration::from_secs(2);
        let (claimed, is_lost) = (&cutover.machines.claimed, !cutover.machines.claimed.state().retains_work(self.machine.name()));
        match stage {
            ReturnStage::Staging | ReturnStage::Pausing { .. } | ReturnStage::Sealing { .. } if is_lost =>
                Err(refused(&self.instance, format_args!("stands on {}, which is lost. Its replacement gets the newest instant of the archive", self.machine))),
            ReturnStage::Staging => {
                let recovered = step.bounded(self.stage(claimed, cutover.machines.state)).await??;
                self.require_unchanged(cutover.machines.state)?;
                step.bounded(self.require_agreement(cutover, &recovered)).await??;
                Ok(Next::Stage(ReturnStage::Pausing { pause: Pause::default(), recovered }))
            }
            ReturnStage::Pausing { pause, recovered } => {
                if let Some(reason) = step.bounded(claimed.end_copies(&cutover.writers)).await?? {
                    return Ok(Next::Wait { stage: ReturnStage::Pausing { pause, recovered }, until: Until::After(RECHECK), reason });
                }
                let pause = cutover.pause(step, &pause, BTreeSet::new, |pause| ReturnStage::Pausing { pause, recovered: recovered.clone() }).await?;
                step.bounded(self.require_agreement(cutover, &recovered)).await??;
                Ok(Next::Stage(ReturnStage::Sealing { pause, recovered }))
            }
            ReturnStage::Sealing { pause, recovered } => {
                let pause = cutover.pause(step, &pause, BTreeSet::new, |pause| ReturnStage::Sealing { pause, recovered: recovered.clone() }).await?;
                step.admit().await?;
                let ready = step.bounded(self.prepare(cutover, &recovered)).await??;
                Ok(Next::Stage(ReturnStage::Installing { pause, recovered: Box::new(recovered), ready }))
            }
            ReturnStage::Installing { pause, recovered, ready } => {
                step.admit().await?;
                let ready = if is_lost { ready } else { step.bounded(self.prepare(cutover, &recovered)).await?? };
                step.bounded(self.direct(cutover, &ready)).await??;
                let server = if is_lost { RecoveredServer::Ready(ready) } else { RecoveredServer::Serving(step.bounded(Box::pin(self.install(claimed, &ready))).await??) };
                Ok(Next::Stage(ReturnStage::Resuming { pause, server }))
            }
            ReturnStage::Resuming { pause, server } => {
                step.bounded(cutover.resume(&pause)).await??;
                Ok(match server {
                    RecoveredServer::Serving(serving) if !is_lost => Next::Stage(ReturnStage::Archiving { serving }),
                    server => Next::Complete(server),
                })
            }
            ReturnStage::Archiving { serving } => Ok(Next::Complete(RecoveredServer::Serving(serving))),
            ReturnStage::Ending { server } => Ok(Next::Complete(server)),
            ReturnStage::Undoing { pause, reason } => {
                let undoing = (!is_lost).then(|| self.serving(claimed, RecordSource::Claim(claimed.claim), async |server| Ok(self.successor.undo(&server).await?)));
                step.bounded(OptionFuture::from(undoing)).await?.transpose()?;
                let Some(pause) = pause else { return Ok(Next::Undone { reason }) };
                step.bounded(cutover.resume(&pause)).await??;
                Ok(Next::Stage(ReturnStage::Undoing { pause: None, reason }))
            }
        }
    }

    fn report(&self, result: Result<RecoveredServer, String>) -> RestoreResult {
        match result {
            Ok(server) => RestoreResult::Server(Box::new(Returned::new(self.clone(), &server))),
            Err(_) => RestoreResult::Withdrawn { instance: self.instance.0.clone(), server: self.machine.to_string() },
        }
    }

    // --- [FORMER_DATA]

    fn former(&self, _: &RecoveredServer, state: &Snapshot) -> FormerContents {
        let Self { id, backend, environment, instance, successor, keep_until, .. } = self.clone();
        let shares = state.services.instances.get(&*instance).and_then(|held| held.ownership.as_ref()).into_iter().flat_map(|ownership| ownership.shares.keys());
        let retained = shares.map(|name| FormerData { data: Data::Database(Database { instance: instance.clone(), name: name.clone() }), location: successor.former_directory().to_owned() });
        FormerContents { id, backend: backend.0, environment: environment.0, keep_until, retained: retained.collect() }
    }

    async fn forget(&self, claimed: &Claimed<'_>, _: &Snapshot, recovered: &RecoveredServer) -> Result<(), DeploymentError> {
        let forgetting = async |server: docker::Instance<'_>| {
            let serving = match recovered {
                RecoveredServer::Ready(ready) => Box::pin(ready.install(&server, async |_: &docker::Instance<'_>| Ok::<_, PostgresError>(()))).await?,
                RecoveredServer::Serving(serving) => serving.clone(),
            };
            Ok::<_, DeploymentError>(serving.forget(&server).await?)
        };
        self.serving(claimed, RecordSource::Claim(claimed.claim), forgetting).await
    }
}

impl Open<'_, ServerReturn> {
    pub(super) fn remains(self) -> Result<Remains, DeploymentError> {
        let ServerReturn { instance, machine, .. } = self.work;
        let left = self.stage.withdrawn(&Withdrawal::Requested(String::new())).ok_or_else(|| {
            let reason = format_args!("changes over to its recovered data already, and goes on by itself. To go back, return it to the instant before {}", self.work.target());
            refused(instance, reason)
        })?;
        Ok(Remains::Server { instance: instance.0.clone(), machine: machine.name().clone(), keeps_recovered: matches!(left, ReturnStage::Ending { .. }) })
    }
}

// --- [LAST_RETURN]

pub(crate) struct LastReturn {
    pub(crate) recovery: Recovery,
    pub(crate) until: Timestamp,
    pub(crate) timeline: u32,
    pub(crate) ended: Option<Timestamp>,
}

impl LastReturn {
    pub(crate) fn of(state: &Snapshot, instance: &Name) -> Option<Self> {
        let coming = Open::<ServerReturn>::of(state).filter(|open| *open.work.instance == *instance).and_then(|open| match open.stage {
            ReturnStage::Installing { ready, .. } => Some(RecoveredServer::Ready(ready)),
            ReturnStage::Resuming { server, .. } | ReturnStage::Ending { server } => Some(server),
            ReturnStage::Archiving { serving } => Some(RecoveredServer::Serving(serving)),
            ReturnStage::Staging | ReturnStage::Pausing { .. } | ReturnStage::Sealing { .. } | ReturnStage::Undoing { .. } => None,
        });
        let returned = || {
            let directory = state.writer(instance).ok()?.member.directory.as_deref()?;
            completed::<ServerReturn>(state).find(|(_, work, _)| work.successor.directory() == directory).map(|(ended, _, server)| (server.clone(), Some(ended)))
        };
        let (server, ended) = coming.map(|server| (server, None)).or_else(returned)?;
        let ((end, _), recovery) = (server.result(), server.recovery().clone());
        let until = if let Target::Instant { at, .. } = recovery.target() { at } else { end.committed.unwrap_or(recovery.backup().completed) };
        Some(Self { recovery, until, timeline: end.timeline, ended })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [QUEUES]

pub(crate) fn partners(placement: &Intent, state: &Snapshot, is_restored: impl Fn(&Database) -> bool) -> (Vec<Database>, BTreeSet<Database>) {
    let instances = &placement.resources.instances;
    let is_reached = |database: &Database| state.writer(&database.instance).is_ok() || state.is_hosted(&database.instance);
    let recorded = state.services.instances.iter().filter(|(_, held)| matches!(held.engine(), Some(Engine::Postgres(_))));
    let recorded = recorded.flat_map(|(server, held)| held.ownership.iter().flat_map(|held| held.shares.keys()).map(|name| Database { instance: server.clone(), name: name.clone() }));
    let (own, recorded): (Vec<_>, Vec<_>) = recorded.partition(&is_restored);
    let others = databases(instances).chain(recorded).chain(homes(instances).into_values()).filter(|database| !is_restored(database) && is_reached(database));
    (own, others.collect())
}

pub(crate) async fn relays_in(server: OfflineServer<'_>, includes: impl Fn(&str) -> bool) -> Result<BTreeMap<String, RelayProgress>, PostgresError> {
    let (statement, mut relays) = (Schema::default().relay_progress_statement(), BTreeMap::new());
    for database in server.databases().await?.into_iter().filter(|database| includes(database)) {
        let progress = server.read::<Option<RelayProgress>>(&database, &statement).await?.pop().flatten();
        relays.extend(progress.map(|progress| (database, progress)));
    }
    Ok(relays)
}

impl Operator<'_> {
    pub(crate) async fn relay_progress(&self, state: &Snapshot, database: &Database) -> Result<Option<RelayProgress>, DeploymentError> {
        let reading = self.administer(RecordSource::Plan(state), &database.instance, async |server| {
            session(&server, &database.name, async |connection| Schema::default().relay_progress(connection, None).await).await
        });
        reading.await
    }

    pub(super) async fn disagreements(
        &self,
        placement: &Intent,
        state: &Snapshot,
        restored: BTreeMap<Database, Relays>,
        others: BTreeSet<Database>,
        unsent: &BTreeSet<String>,
    ) -> Result<Vec<(Database, String)>, DeploymentError> {
        if restored.values().all(|Relays { former, copy }| former.is_none() && copy.is_none()) {
            return Ok(Vec::new());
        }
        let answers = |database: &Database| state.writer(&database.instance).ok().and_then(|server| server.machine).is_none_or(|machine| state.retains_work(machine.name()));
        let reading = stream::iter(others.into_iter().filter(answers)).map(async |database| Ok::<_, DeploymentError>((self.relay_progress(state, &database).await?, database)));
        let serving = reading.buffered(self.run.parallel.get()).try_collect::<Vec<_>>().await?.into_iter().filter_map(|(progress, database)| Some((database, Participant::Serving(progress?))));
        let exchanged = restored.iter().map(|(database, Relays { former, copy })| (database.clone(), Participant::Restored { former: former.clone(), copy: copy.as_ref() }));
        let (participants, homes) = (exchanged.chain(serving).collect::<BTreeMap<_, _>>(), homes(&placement.resources.instances));
        let found = conflicts(&participants, &homes).into_iter().filter_map(|(database, conflict)| match conflict {
            Conflict::Unsent { queue, .. } if unsent.contains(queue) => None,
            Conflict::Unsent { queue, .. } => Some((database.clone(), format!("{conflict}. Their jobs would go on without the rows they were sent with. State `--unsent {queue}` to accept that"))),
            Conflict::Elsewhere { .. } | Conflict::Missing { .. } | Conflict::Lost { .. } | Conflict::Unrecognized { .. } | Conflict::UnreadReceiver { .. } | Conflict::UnreadSender { .. } =>
                Some((database.clone(), conflict.to_string())),
        });
        Ok(found.collect())
    }

    pub(super) async fn require_agreement(
        &self,
        placement: &Intent,
        state: &Snapshot,
        instance: &Name,
        mut copies: BTreeMap<String, RelayProgress>,
        unsent: &BTreeSet<String>,
    ) -> Result<(), DeploymentError> {
        let (own, others) = partners(placement, state, |database| *database.instance == *instance);
        let reading = stream::iter(own).map(async |database| Ok::<_, DeploymentError>((self.relay_progress(state, &database).await?, database)));
        let formers = reading.buffered(self.run.parallel.get()).try_collect::<Vec<_>>().await?;
        let restored = formers.into_iter().map(|(former, database)| {
            let copy = copies.remove(&database.name);
            (database, Relays { former, copy })
        });
        let found = self.disagreements(placement, state, restored.collect(), others, unsent).await?;
        DeploymentError::all(found.into_iter().map(|(database, conflict)| refused(database, conflict)))
    }

    // --- [PLANS]

    pub(super) async fn return_server(&self, state: &Snapshot, instance: &Name, target: Target, keep_until: Option<Timestamp>, unsent: BTreeSet<String>) -> Result<ServerReturn, DeploymentError> {
        let same = Open::<ServerReturn>::of(state).map(|open| open.work).filter(|open| *open.instance == *instance && open.target() == target && unsent.is_subset(&open.unsent));
        self.require_only(state, same.map(|same| same.id))?;
        if let Some(same) = same {
            return Ok(same.clone());
        }
        let stored = state.writer(instance)?;
        let machine = stored.machine.ok_or_else(|| refused(instance, "has no recorded machine. Run `apply` first"))?.clone();
        let owners = stored.ownership()?.shares.values().cloned().collect::<BTreeSet<_>>();
        let (_, recovery) = self.recovery(state, instance, target).await?;
        let kept = self.environment.backup.as_ref().and_then(|backup| backup.continuous.as_ref()).map(|continuous| lock_end(quantities::Duration::from(continuous.keep)));
        let keep_until = keep_until.or(kept).filter(|until| *until > Timestamp::now()).ok_or_else(|| refused(self.name(), "state a future time with `--keep-until`"))?;
        let successor = self.serve(RecordSource::Plan(state), instance, async |target| Ok(Successor::of(&target.postgres()?, recovery).await?)).await?;
        let (backend, environment, instance) = (self.document.backend.clone().into(), self.name().clone().into(), instance.clone().into());
        Ok(ServerReturn { id: Uuid::now_v7(), backend, environment, instance, machine, owners, successor, keep_until, unsent })
    }
}

// --- [SERVER]

impl ServerReturn {
    const fn target(&self) -> Target { self.successor.recovery().target() }

    async fn serving<T>(&self, operator: &Operator<'_>, records: RecordSource<'_>, work: impl AsyncFnOnce(docker::Instance<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let reached = async |target: ServiceTarget<'_>| operator.run.settling(work(target.postgres()?), target.docker.finished()).await;
        operator.serve(records, &self.instance, reached).await
    }

    async fn archived(&self, operator: &Operator<'_>, placement: &Intent) -> Result<Archiving, DeploymentError> {
        let own = operator.archived_servers(&placement.resources.instances).await?.remove(&*self.instance);
        own.ok_or_else(|| refused(&self.instance, "has no continuous archive any more. State `continuous` in `backups(…)` again"))
    }

    fn require_unchanged(&self, state: &Snapshot) -> Result<(), DeploymentError> {
        let Self { instance, machine, owners, .. } = self;
        let stored = state.writer(instance)?;
        let is_same = stored.machine == Some(machine) && stored.ownership()?.shares.values().all(|owner| owners.contains(owner)) && state.services.members(instance).count() == 1;
        is_same.ok_or_else(|| refused(instance, "has another machine, other databases or standbys since the plan. Plan the recovery again"))
    }

    async fn require_agreement(&self, cutover: &Cutover<'_>, recovered: &Successor<docker::Recovered>) -> Result<(), DeploymentError> {
        let claimed = &cutover.machines.claimed;
        let state = claimed.state();
        let own = state.services.stored(&self.instance)?.ownership()?.shares.keys().cloned().collect::<BTreeSet<_>>();
        let reading = async |isolated: IsolatedServer<'_>| relays_in(*isolated, |database| own.contains(database)).await;
        let copies = self.serving(claimed, RecordSource::Claim(claimed.claim), async |server| Ok(recovered.with_recovered(&server, reading).await?)).await?;
        claimed.require_agreement(cutover.placement, &state, &self.instance, copies, &self.unsent).await
    }

    async fn stage(&self, operator: &Operator<'_>, state: &Snapshot) -> Result<Successor<docker::Recovered>, DeploymentError> {
        let (archiving, successor) = (&self.archived(operator, &placement(operator.document, operator.environment, &state.native())?).await?, &self.successor);
        let replaying = async |server: docker::Instance<'_>| {
            archiving::following(&server, archiving, successor.recovery(), async |recovery| Ok(successor.along(recovery.clone()).stage(&server, archiving).await?)).await
        };
        operator.taking_turns(&self.instance, async |_: Turn| self.serving(operator, RecordSource::Plan(state), replaying).await).await
    }

    async fn prepare(&self, cutover: &Cutover<'_>, recovered: &Successor<docker::Recovered>) -> Result<Successor<Ready>, DeploymentError> {
        let claimed = &cutover.machines.claimed;
        let (archiving, state) = (&self.archived(claimed, cutover.placement).await?, claimed.state());
        let logins = &state.valid_logins(&self.instance)?;
        self.serving(claimed, RecordSource::Claim(claimed.claim), async |server| Ok(recovered.prepare(&server, archiving, logins, UnarchivedWal::Refuse).await?)).await
    }

    async fn direct(&self, cutover: &Cutover<'_>, ready: &Successor<Ready>) -> Result<(), DeploymentError> {
        let (Self { instance, machine, .. }, claimed) = (self, &cutover.machines.claimed);
        let (address, returned) = (claimed.state().services.address(instance), Fingerprint::of(&self.id)?);
        let directing = claimed.claim.update(|draft| {
            let member = draft.services.instances.get_mut(instance).and_then(|held| held.members.get_mut(&Location::from(Some(machine))));
            member.into_iter().for_each(|member| member.directory = Some(ready.directory()));
            draft.writers.get_mut(&address).into_iter().for_each(|replication| (replication.timeline, replication.quorum) = (ready.stage.end.timeline, None));
            let runs = draft.last_runs.iter_mut().filter(|(task, _)| cutover.writers.owners.iter().any(|owner| owner.contains(task)));
            runs.filter_map(|(_, run)| if let Purpose::Release { data, .. } = &mut run.purpose { Some(data) } else { None }).for_each(|data| *data = returned);
            Ok::<_, StateFailure>(())
        });
        Ok(directing.await?)
    }

    async fn install(&self, claimed: &Claimed<'_>, ready: &Successor<Ready>) -> Result<Successor<Serving>, DeploymentError> {
        let machine = &self.machine;
        let (declared, mut left) = (claimed.require(machine)?, Vec::new());
        let starting = async |_: &docker::Instance<'_>| {
            left.extend(Box::pin(claimed.converge_machine(declared)).await?.into_errors());
            Ok::<_, DeploymentError>(())
        };
        let installed = self.serving(claimed, RecordSource::Claim(claimed.claim), async |server| ready.install(&server, starting).await).await;
        match installed {
            Ok(serving) => {
                left.into_iter().for_each(|error| tracing::warn!(%machine, error = %Report::new(error), "something beside the recovered server does not run"));
                Ok(serving)
            }
            failed => DeploymentError::cleaned(failed, DeploymentError::all(left)),
        }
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
        let Self { recovery: ServerReturn { id, environment, instance, keep_until, .. }, end, is_serving, former_directory, logins: RecoveredLogins { ended, passwordless, withheld } } = self;
        let since = if *is_serving { "" } else { ", once its machine returns" };
        writeln!(out, "{instance} of {environment} serves what it held at {end}{since}")?;
        let logins = [(ended, "ended, as they are valid no longer"), (passwordless, "have no password until you set one"), (withheld, "wait for the next `apply`, as they need roles made since")];
        logins.iter().filter(|(logins, _)| !logins.is_empty()).try_for_each(|(logins, state)| writeln!(out, "  Logins that {state}: {}", logins.iter().format(", ")))?;
        writeln!(out, "  Its former data stays in {former_directory} until {keep_until}. `backup forget {environment} {id}` removes it after that")
    }
}
