use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::PathBuf;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{EitherOrBoth, Itertools};
use jiff::Timestamp;
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana::daemon::HostDuty;
use zirbana::errors::grouped;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_backup::{Archive, Capture, Expiry, Extent};
use zirbana_placement::services::Share;
use zirbana_postgres::docker;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Until};
use zirbana_service_manager::ServiceId;
use zirbana_state::StateFailure;

use super::data::{Restored, Selected, is_restored_since, select};
use super::server::partners;
use super::{Cutover, FormerContents, Machines, Open, Procedure, RestoreResult, address, completed};
use crate::DeploymentError;
use crate::continuity::data::{Contents, Opened};
use crate::continuity::loading::Destination;
use crate::continuity::writers::{CONTENT_DUTIES, writers_for};
use crate::continuity::{check_lock, lock_end, lost_machine, refused};
use crate::definition::target::placement;
use crate::host::progress::{Phase, Progress};
use crate::machines::daemons::UnitName;
use crate::operator::{Claimed, Context};
use crate::services::ServiceTarget;
use crate::state::availability::{Condition, Vacancy};
use crate::state::generations::login_roles;
use crate::state::work::Infrastructure;
use crate::state::work::continuity::{CompletedRestore, Data, DataChange, Database, Pause, Restoration, RestoreOutcome, RestoreScope, RestoreSource, RestoreStage, RestoredData, Write};
use crate::state::work::rotation::Client;
use crate::state::work::workloads::Generation;
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OUTCOMES]

impl RestoreStage {
    pub(super) fn outcomes(&self, work: &Restoration, state: &Snapshot) -> BTreeMap<usize, RestoreOutcome> {
        let writes = match self {
            Self::Activating { completed, .. } => return completed.outcomes.clone(),
            Self::Exchanging { writes, .. } | Self::Resuming { writes, .. } => writes,
            Self::Reserving | Self::Loading { .. } | Self::Pausing(_) | Self::Sealing(_) | Self::Undoing { .. } => const { &BTreeMap::new() },
        };
        outcomes(work, writes, state)
    }
}

fn outcomes(work: &Restoration, writes: &BTreeMap<usize, Write>, state: &Snapshot) -> BTreeMap<usize, RestoreOutcome> {
    let outcomes = work.entries().map(|(index, entry)| {
        let outcome = match (writes.get(&index), entry.change.is_staged()) {
            (Some(Write::Begun), false) => RestoreOutcome::Lost,
            (Some(Write::Completed(_)), false) => RestoreOutcome::Restored,
            (Some(Write::Unreached) | None, _) | (Some(Write::Begun | Write::Completed(_)), true) if entry.is_gone(state) => RestoreOutcome::Unreached,
            (Some(Write::Completed(_)), true) if entry.source.machine().is_some_and(|machine| Some(machine.name()) == entry.holder(state)) => RestoreOutcome::Restored,
            (Some(Write::Begun | Write::Completed(_) | Write::Unreached), true) => RestoreOutcome::Undecided,
            (Some(Write::Unreached), false) | (None, _) => RestoreOutcome::Undone,
        };
        (index, outcome)
    });
    outcomes.collect()
}

// --- [PROCEDURE]

impl Procedure for Restoration {
    fn id(&self) -> Uuid { self.id }

    fn title(&self) -> String { format!("restore {}", self.id) }

    fn owners(&self) -> BTreeSet<Address> { self.entries.iter().flat_map(|entry| &entry.owners).cloned().collect() }

    fn duties(&self) -> Vec<(Name, HostDuty)> {
        let machines = self.entries.iter().filter_map(|entry| entry.source.machine()).unique();
        machines.flat_map(|machine| CONTENT_DUTIES.map(|duty| (machine.name().clone(), duty))).collect()
    }

    fn is_repeatable(&self) -> bool { self.entries.iter().all(|entry| entry.former_archives.is_empty()) }

    fn revises(&self, open: &Open<'_, Self>) -> bool {
        let is_unwritten = |index| if let RestoreStage::Exchanging { writes, .. } = &open.stage { matches!(writes.get(&index), None | Some(Write::Begun)) } else { false };
        let is_same = *self == Self { entries: self.entries.clone(), ..open.work.clone() } && self.entries.len() == open.work.entries.len();
        is_same && self.entries().zip(&open.work.entries).all(|((index, next), former)| next == former || is_unwritten(index) && next.revises(former))
    }

    fn reads(&self, state: &Snapshot) -> BTreeSet<Address> { self.entries.iter().filter_map(|entry| entry.data.server(state).or_else(|| entry.data.owner().cloned())).collect() }

    // --- [STAGES]

    fn operates(&self, stage: &RestoreStage, state: &Snapshot) -> BTreeSet<Address> {
        let (RestoreStage::Resuming { .. } | RestoreStage::Activating { .. }) = stage else { return BTreeSet::new() };
        let outcomes = stage.outcomes(self, state);
        let machines = self.entries().flat_map(|(index, entry)| {
            let outcome = outcomes.get(&index).copied();
            let is_kept = matches!(outcome, Some(RestoreOutcome::Restored | RestoreOutcome::Undecided));
            let is_awaited = move |condition: &Condition| is_kept && condition.awaiting.get(&entry.data).is_some_and(|awaited| entry.recovery == Some(awaited.reservation));
            let awaiting = state.conditions.iter().filter(move |(_, condition)| is_awaited(condition)).map(|(machine, _)| machine);
            entry.source.machine().filter(move |_| outcome == Some(RestoreOutcome::Lost)).into_iter().chain(awaiting)
        });
        machines.map(Address::from).collect()
    }

    fn without(&self, stage: &RestoreStage, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Option<RestoreStage> {
        let (address, standing) = (Address::from(machine), state.programs_on(machine).collect::<BTreeSet<_>>());
        let stays = |owner: &Address| !address.contains(owner) && !standing.contains(owner);
        let spared = |Pause { writers, deploys }: Pause| Pause { writers: writers.into_iter().filter(|(on, _)| on != machine).collect(), deploys: deploys.into_iter().filter(stays).collect() };
        let next = match stage.clone() {
            RestoreStage::Resuming { pause, writes, withdrawn } => RestoreStage::Resuming { pause: spared(pause), writes, withdrawn },
            RestoreStage::Activating { owners, completed } => RestoreStage::Activating { owners: owners.into_iter().filter(stays).collect(), completed },
            RestoreStage::Undoing { pause, reason } => RestoreStage::Undoing { pause: pause.map(spared), reason },
            running @ (RestoreStage::Reserving | RestoreStage::Loading { .. } | RestoreStage::Pausing(_) | RestoreStage::Sealing(_) | RestoreStage::Exchanging { .. }) => running,
        };
        let has_data = !matches!(stage, RestoreStage::Activating { .. }) && self.entries.iter().any(|entry| entry.holder(state) == Some(machine.name()));
        (has_data || next != *stage).then_some(next)
    }

    fn deploying(stage: &RestoreStage) -> Option<(&BTreeSet<Address>, &CompletedRestore)> { if let RestoreStage::Activating { owners, completed } = stage { Some((owners, completed)) } else { None } }

    // --- [EXECUTION]

    async fn review(&self, cutover: &Cutover<'_>) -> Result<(), DeploymentError> {
        let (state, awaited) = (cutover.machines.state, lost_machine::Awaited::of(cutover.machines.state));
        if !cutover.is_begun {
            (self.keep_until > Timestamp::now()).ok_or_else(|| refused(&self.environment, "the restore plan expired. Plan the restore again"))?;
            cutover.archives(&self.store).require_awaited(state)?;
        }
        cutover.machines.claimed.require_unpaused(&cutover.writers).await?;
        let selected = select(cutover.placement, state, &awaited, &self.scope)?;
        let planned = self.entries.iter().map(|entry| (&entry.data, entry)).collect::<BTreeMap<_, _>>();
        let changes = planned.into_iter().merge_join_by(&selected, |(planned, _), (data, _)| planned.cmp(data)).filter_map(|pair| match pair {
            EitherOrBoth::Left((data, _)) => Some(refused(data, "is in the plan and no longer part of this restore. Plan the restore again")),
            EitherOrBoth::Right((data, _)) => Some(refused(data, "is part of this restore and not in the plan. Plan the restore again")),
            EitherOrBoth::Both((data, entry), (_, selected)) => {
                let planned = Selected { owners: entry.owners.clone(), on: entry.source.target(), recovery: entry.recovery };
                (planned != *selected).then(|| refused(data, format_args!("was {planned} in the plan, and is {selected} now. Plan the restore again")))
            }
        });
        DeploymentError::all(changes)?;
        let reviewing = stream::iter(&self.entries).map(async |entry| {
            let pinned = awaited.archive(&entry.data).and_then(|awaited| awaited.source.archive()).filter(|_| self.scope == RestoreScope::MachineRecovery);
            self.require_archives(cutover, entry, pinned).await?;
            let destination = cutover.destination(self.id, entry).await?;
            if cutover.is_begun { destination.admit_staged().await } else { destination.admit().await }?;
            self.require_bucket(cutover, entry).await
        });
        reviewing.buffered(cutover.machines.claimed.run.parallel.get()).try_collect().await
    }

    async fn perform(&self, cutover: &Cutover<'_>, step: &mut Step<'_, Infrastructure, DeploymentError>, stage: RestoreStage) -> Result<Next<RestoreStage, CompletedRestore>, DeploymentError> {
        const RECHECK: Duration = Duration::from_secs(2);
        let (claimed, archives) = (&cutover.machines.claimed, cutover.archives(&self.store));
        let sources = || self.entries.iter().filter_map(|entry| entry.source.archive());
        match stage {
            RestoreStage::Reserving => {
                let repository = archives.repository().await?;
                step.bounded(claimed.reserve(sources(), repository, step.request.id)).await??;
                Ok(Next::Stage(RestoreStage::Loading { loaded: BTreeSet::new() }))
            }
            RestoreStage::Loading { loaded } => match self.entries().find(|(index, entry)| entry.change.is_staged() && !loaded.contains(index)) {
                None => Ok(Next::Stage(RestoreStage::Pausing(Pause::default()))),
                Some((index, entry)) => {
                    step.admit().await?;
                    let staging = async || {
                        let destination = cutover.destination(self.id, entry).await?;
                        match (&entry.source, &destination) {
                            (RestoreSource::Continuous { recovery, .. }, Destination::Postgres { target, restoration, .. }) => claimed.stage_recovered(*target, restoration, recovery).await,
                            (RestoreSource::Archive { .. } | RestoreSource::Continuous { .. }, _) => destination.stage(async || self.read(cutover, entry).await).await,
                        }
                    };
                    step.bounded(staging()).await??;
                    Ok(Next::Stage(RestoreStage::Loading { loaded: loaded.into_iter().chain([index]).collect() }))
                }
            },
            RestoreStage::Pausing(pause) => {
                cutover.reviewed.get_or_try_init(async || step.bounded(self.review(cutover)).await?).await?;
                if let Some(reason) = step.bounded(claimed.end_copies(&cutover.writers)).await?? {
                    return Ok(Next::Wait { stage: RestoreStage::Pausing(pause), until: Until::After(RECHECK), reason });
                }
                Ok(Next::Stage(RestoreStage::Sealing(cutover.pause(step, &pause, || self.deploys(cutover), RestoreStage::Pausing).await?)))
            }
            RestoreStage::Sealing(pause) => {
                let pause = cutover.pause(step, &pause, || self.deploys(cutover), RestoreStage::Sealing).await?;
                step.bounded(self.each_staged(cutover, async |destination| destination.close().await)).await??;
                let disagreements = step.bounded(self.disagreements(cutover, self.entries(), false)).await??;
                DeploymentError::all(disagreements.into_iter().map(|(database, conflict)| refused(database, conflict)))?;
                for entry in &self.entries {
                    self.preserve(cutover, step, entry).await?;
                }
                step.bounded(self.require_room(cutover)).await??;
                Ok(Next::Stage(RestoreStage::Exchanging { pause, writes: BTreeMap::new() }))
            }
            RestoreStage::Exchanging { pause, writes } => {
                let pause = cutover.pause(step, &pause, || self.deploys(cutover), |pause| RestoreStage::Exchanging { pause, writes: writes.clone() }).await?;
                let is_due = |(index, entry): &(usize, &RestoredData)| match writes.get(index) {
                    Some(Write::Completed(_) | Write::Unreached) => false,
                    Some(Write::Begun) => entry.change.is_staged() || !cutover.has_lost(entry),
                    None => true,
                };
                let Some((index, entry)) = self.entries().find(is_due) else { return Ok(Next::Stage(RestoreStage::Resuming { pause, writes, withdrawn: None })) };
                let write = if cutover.has_lost(entry) {
                    Write::Unreached
                } else {
                    self.preserve(cutover, step, entry).await?;
                    match writes.get(&index) {
                        Some(_) => Write::Completed(self.exchange(cutover, step, entry).await?.map(Box::new)),
                        None => Write::Begun,
                    }
                };
                Ok(Next::Stage(RestoreStage::Exchanging { pause, writes: writes.into_iter().chain([(index, write)]).collect() }))
            }
            RestoreStage::Resuming { pause, writes, withdrawn } => {
                let decided = step.bounded(self.decided(cutover, outcomes(self, &writes, &claimed.state()), &writes)).await??;
                let disagreements = withdrawn.is_some().then(|| self.disagreements(cutover, self.with(&decided, RestoreOutcome::Restored), true));
                let disagreements = step.bounded(OptionFuture::from(disagreements)).await?.transpose()?;
                let completed = CompletedRestore { unrelayed: disagreements.into_iter().flatten().map(|(database, _)| database).collect(), withdrawn, ..decided };
                step.bounded(self.settle(cutover, step.request.id, &pause, &completed)).await??;
                Ok(if pause.deploys.is_empty() { Next::Complete(completed) } else { Next::Stage(RestoreStage::Activating { owners: pause.deploys, completed }) })
            }
            stage @ RestoreStage::Activating { .. } => Ok(Next::Wait { stage, until: Until::NextRun, reason: "programs of the replaced machine wait for their release".to_owned() }),
            RestoreStage::Undoing { pause: Some(pause), reason } => {
                let reopened = step.bounded(self.each_staged(cutover, async |destination| destination.return_former().await)).await?;
                reopened.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "could not open every database again before its programs start"));
                step.bounded(cutover.resume(&pause)).await??;
                Ok(Next::Stage(RestoreStage::Undoing { pause: None, reason }))
            }
            RestoreStage::Undoing { pause: None, reason } => {
                step.bounded(self.each_staged(cutover, async |destination| destination.undo().await)).await??;
                let releasing = async || claimed.release(sources(), archives.repository().await?, step.request.id).await;
                step.bounded(releasing()).await?.unwrap_or_else(unreleased);
                let outcomes = outcomes(self, &BTreeMap::new(), &claimed.state());
                let is_whole = outcomes.values().all(|outcome| *outcome != RestoreOutcome::Unreached);
                Ok(if is_whole { Next::Undone { reason } } else { Next::Complete(CompletedRestore { outcomes, withdrawn: Some(reason), ..CompletedRestore::default() }) })
            }
        }
    }

    fn report(&self, result: Result<CompletedRestore, String>) -> RestoreResult {
        let completed = result.unwrap_or_else(|reason| CompletedRestore { outcomes: self.entries().map(|(index, _)| (index, RestoreOutcome::Undone)).collect(), withdrawn: Some(reason), .. });
        RestoreResult::Data(Box::new(Restored::new(self, completed)))
    }

    // --- [FORMER_DATA]

    fn former(&self, completed: &CompletedRestore, _: &Snapshot) -> FormerContents {
        let Self { id, backend, environment, keep_until, .. } = self.clone();
        FormerContents { id, backend: backend.0, environment: environment.0, keep_until, retained: self.replaced(completed).map(|(.., former)| former).collect() }
    }

    async fn forget(&self, claimed: &Claimed<'_>, state: &Snapshot, completed: &CompletedRestore) -> Result<(), DeploymentError> {
        self.replaced(completed).try_for_each(|(_, entry, _)| {
            let (now, was) = (entry.data.machine(state)?, entry.source.machine().map(Id::name));
            let system = entry.data.instance().and_then(|instance| state.replication(instance)).map(|replication| replication.system);
            let is_replicated = matches!(&entry.change, DataChange::Postgres { restoration, .. } if Some(restoration.system) == system);
            (is_replicated || was == Some(now)).ok_or_else(|| refused(&entry.data, format_args!("its former data is on {}, and it is on {now} now", was.into_iter().format(", "))))
        })?;
        let machines = Machines::new(*claimed, state);
        let forgetting = stream::iter(self.replaced(completed)).then(async |(index, entry, _)| {
            claimed.claim.admit().await?;
            machines.open(entry).await?.destination(self.id, &entry.change)?.forget(completed.databases.get(&index)).await
        });
        DeploymentError::all(forgetting.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REVIEW]

impl Restoration {
    async fn require_archives(&self, cutover: &Cutover<'_>, entry: &RestoredData, pinned: Option<&Archive>) -> Result<(), DeploymentError> {
        let (data, archives, subject) = (&entry.data, cutover.archives(&self.store), entry.data.subject(cutover.machines.state));
        if let Some(archive) = entry.source.archive() {
            (archive.subject == subject).ok_or_else(|| refused(data, format_args!("the plan names an archive of {}, and its archives are those of {subject}", archive.subject)))?;
            let other = pinned.filter(|pinned| !pinned.is_same_copy(archive));
            other.map_or(Ok(()), |pinned| Err(refused(data, format_args!("the plan names archive {}, and {} waits for this data", archive.id, pinned.id))))?;
            archives.repository().await?.refresh(archive).await?;
        }
        let Some(former) = entry.former_archives.last().filter(|_| !cutover.is_begun) else { return Ok(()) };
        let repository = archives.repository().await?;
        check_lock(repository, &archives.policy).await?;
        let taken = repository.find(&subject, &former.id.into()).await?;
        taken.map_or(Ok(()), |taken| Err(refused(data, format_args!("archive {} exists already, and the plan saves the former contents under that ID. Plan the restore again", taken.id))))
    }

    async fn require_bucket(&self, cutover: &Cutover<'_>, entry: &RestoredData) -> Result<(), DeploymentError> {
        let DataChange::Bucket { .. } = &entry.change else { return Ok(()) };
        let (contents, file) = self.read(cutover, entry).await?;
        let current = cutover.machines.open(entry).await?.compare(&contents, &file).await?;
        (current == entry.change).ok_or_else(|| refused(&entry.data, "the bucket changed after review. Preview the restore again"))
    }

    async fn require_room(&self, cutover: &Cutover<'_>) -> Result<(), DeploymentError> {
        let mut free = BTreeMap::<(Option<Name>, PathBuf), u64>::new();
        for entry in self.entries.iter().filter(|entry| !cutover.has_lost(entry)) {
            let (DataChange::Volume { .. }, Some(archive)) = (&entry.change, entry.source.archive()) else { continue };
            let Some(room) = cutover.machines.open(entry).await?.replacing(&archive.read_description::<Contents>()?).await? else { continue };
            let place = (entry.holder(cutover.machines.state).cloned(), room.filesystem.mount.clone());
            let left = free.get(&place).copied().unwrap_or_else(|| room.filesystem.writable_bytes());
            free.insert(place, room.left(&entry.data, left)?);
        }
        Ok(())
    }

    // --- [ARCHIVES]

    async fn read(&self, cutover: &Cutover<'_>, entry: &RestoredData) -> Result<(Contents, NamedTempFile), DeploymentError> {
        let archives = cutover.archives(&self.store);
        let archive = entry.source.archive().ok_or_else(|| refused(&entry.data, "comes from a continuous archive, which holds no file of this data alone"))?;
        archives.read(&entry.data, &archives.repository().await?.refresh(archive).await?).await
    }

    async fn preserve(&self, cutover: &Cutover<'_>, step: &Step<'_, Infrastructure, DeploymentError>, entry: &RestoredData) -> Result<(), DeploymentError> {
        let Some(former) = entry.former_archives.last().filter(|_| !cutover.has_lost(entry)) else { return Ok(()) };
        let (archives, claim, subject) = (cutover.archives(&self.store), cutover.machines.claimed.claim, entry.data.subject(cutover.machines.state));
        let repository = archives.repository().await?;
        let saving = async || {
            let archive = match repository.find(&subject, &former.id.into()).await? {
                Some(archive) => archive,
                None => {
                    cutover.destination(self.id, entry).await?.admit().await?;
                    self.require_bucket(cutover, entry).await?;
                    let captured = cutover.machines.open(entry).await?.capture(|_| false, drop).await?;
                    claim.admit().await?;
                    let retain_until = archives.policy.lock.map(|period| lock_end(period).max(former.keep_until));
                    let (expiry, description, file) = (Expiry::At(former.keep_until), &captured.contents, captured.file.path());
                    repository.save(Capture { subject: &subject, id: former.id, captured: captured.at, expiry, description, file, retain_until, .. }).await?
                }
            };
            claim.admit().await?;
            Ok::<_, DeploymentError>(repository.reserve(&archive, step.request.id, Extent::Archive).await?)
        };
        step.bounded(saving()).await?
    }

    // --- [EXCHANGE]

    async fn each_staged(&self, cutover: &Cutover<'_>, work: impl AsyncFn(Destination<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let staged = self.entries.iter().filter(|entry| entry.change.is_staged() && !cutover.has_lost(entry));
        let working = stream::iter(staged).then(async |entry| {
            cutover.machines.claimed.claim.admit().await?;
            work(cutover.destination(self.id, entry).await?).await
        });
        DeploymentError::all(working.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
    }

    async fn exchange(&self, cutover: &Cutover<'_>, step: &Step<'_, Infrastructure, DeploymentError>, entry: &RestoredData) -> Result<Option<docker::Restoration<docker::Installed>>, DeploymentError> {
        let run = cutover.machines.claimed.run;
        let address = entry.owners.first().cloned().or_else(|| entry.data.server(cutover.machines.state)).unwrap_or_else(|| Segment::Backup.into());
        run.progressed(Progress::Change { address: address.clone(), phase: Phase::Started { request: self.id, resumed: false } });
        step.admit().await?;
        let installing = async || cutover.destination(self.id, entry).await?.install(async || self.read(cutover, entry).await).await;
        let installed = step.bounded(installing()).await??;
        run.progressed(Progress::Change { address, phase: Phase::Completed });
        Ok(installed)
    }

    async fn decided(&self, cutover: &Cutover<'_>, outcomes: BTreeMap<usize, RestoreOutcome>, writes: &BTreeMap<usize, Write>) -> Result<CompletedRestore, DeploymentError> {
        let deciding = stream::iter(outcomes).then(async |(index, outcome)| {
            let staged = self.entries.get(index).filter(|entry| entry.change.is_staged());
            let decided = match (outcome, staged, writes.get(&index)) {
                (RestoreOutcome::Undone, Some(entry), _) => cutover.destination(self.id, entry).await?.undo().await.map(|()| (outcome, None))?,
                (RestoreOutcome::Undecided, Some(entry), _) => cutover.destination(self.id, entry).await?.decide().await?,
                (RestoreOutcome::Restored, _, Some(Write::Completed(installed))) => (outcome, installed.as_deref().cloned()),
                (outcome, ..) => (outcome, None),
            };
            Ok::<_, DeploymentError>((index, decided))
        });
        let decided = DeploymentError::collected(deciding.collect::<Vec<_>>().await)?;
        let outcomes = decided.iter().map(|&(index, (outcome, _))| (index, outcome)).collect();
        Ok(CompletedRestore { outcomes, databases: decided.into_iter().filter_map(|(index, (_, installed))| Some((index, installed?))).collect(), ..CompletedRestore::default() })
    }

    async fn serve(&self, cutover: &Cutover<'_>, databases: &BTreeMap<usize, docker::Restoration<docker::Installed>>) -> Result<(), DeploymentError> {
        let installed = databases.iter().filter_map(|(&index, installed)| Some((self.entries.get(index)?, installed)));
        stream::iter(installed).then(async |(entry, installed)| cutover.destination(self.id, entry).await?.serve(installed).await).try_collect().await
    }

    async fn disagreements<'entry>(&self, cutover: &Cutover<'_>, copies: impl Iterator<Item = (usize, &'entry RestoredData)>, are_installed: bool) -> Result<Vec<(Database, String)>, DeploymentError> {
        let claimed = &cutover.machines.claimed;
        let reading = stream::iter(copies.filter(|(_, entry)| !cutover.has_lost(entry)).filter_map(|(_, entry)| Some((entry.data.database()?.clone(), entry))));
        let reading = reading.then(async |(database, entry)| Ok::<_, DeploymentError>(cutover.destination(self.id, entry).await?.relays(are_installed).await?.map(|relays| (database, relays))));
        let restored = reading.try_filter_map(async |read| Ok(read)).try_collect::<BTreeMap<_, _>>().await?;
        let state = claimed.state();
        let (_, others) = partners(cutover.placement, &state, |database| restored.contains_key(database));
        claimed.disagreements(cutover.placement, &state, restored, others, &self.unsent).await
    }

    // --- [ENDING]

    async fn settle(&self, cutover: &Cutover<'_>, request: Uuid, pause: &Pause, completed: &CompletedRestore) -> Result<(), DeploymentError> {
        let Machines { state, claimed, .. } = &cutover.machines;
        let restored = self.with(completed, RestoreOutcome::Restored).map(|(_, entry)| entry).collect::<Vec<_>>();
        self.serve(cutover, &completed.databases).await?;
        cutover.renew_logins(request, &self.entries, &restored, pause).await?;
        let releasing = async || {
            let repository = cutover.archives(&self.store).repository().await?;
            claimed
                .release(self.entries().filter(|(index, _)| completed.outcomes.get(index) != Some(&RestoreOutcome::Lost)).filter_map(|(_, entry)| entry.source.archive()), repository, request)
                .await?;
            claimed.settle_archives(repository, &restored.iter().map(|entry| &entry.data).collect()).await
        };
        match (releasing().await, &completed.withdrawn) {
            (Err(error), Some(_)) => unreleased(error),
            (released, _) => released?,
        }
        let lost = self.with(completed, RestoreOutcome::Lost).flat_map(|(_, entry)| &entry.owners).cloned().collect::<BTreeSet<_>>();
        let stays = writers_for(state, &cutover.placement.dependencies, &lost).into_keys().chain(cutover.waiting()).chain(pause.deploys.iter().cloned()).collect::<BTreeSet<_>>();
        let unrelayed = completed.unrelayed.iter().flat_map(|database| {
            let writer = state.writer(&database.instance).ok().and_then(|server| server.machine);
            writer.into_iter().chain(state.relays_to(&state.services.address(&database.instance)).collect_vec()).map(Id::name)
        });
        let (unrelayed, relay) = (unrelayed.collect::<BTreeSet<_>>(), UnitName::from(HostDuty::OutboxRelay).service_name(&claimed.project));
        let is_relay = |machine: &Name, service: Option<&ServiceId>| service.is_some_and(|service| service.name == relay) && unrelayed.contains(machine);
        claimed.resume_writers(&pause.writers, |machine, service, owner| stays.contains(owner) || is_relay(machine, service)).await
    }

    fn deploys(&self, cutover: &Cutover<'_>) -> BTreeSet<Address> {
        let daemons = cutover.writers.duties.keys().map(|machine| Address::from(Segment::Machine(machine.clone())).child(Segment::Daemons));
        match self.entries.iter().any(|entry| entry.recovery.is_some()) {
            true => cutover.writers.owners.iter().cloned().chain(daemons).collect(),
            false if cutover.misses_machine() => cutover.holders(&self.entries),
            false => BTreeSet::new(),
        }
    }
}

fn unreleased(error: DeploymentError) {
    tracing::warn!(error = %Report::new(error), "could not release the archives of a restore that is given up. The next `backup prune` does it");
}

// --- [MACHINES]

impl Machines<'_> {
    async fn open<'opened>(&'opened self, entry: &'opened RestoredData) -> Result<Opened<'opened>, DeploymentError> {
        match entry.data.in_cluster(&self.claimed, self.state, Some(self.claimed.claim)).await? {
            Some(opened) => Ok(opened),
            None => {
                let machine = entry.holder(self.state).ok_or_else(|| refused(&entry.data, "has no recorded machine. Apply its current placement first"))?;
                entry.data.open(self.docker(machine).await?, self.claimed.home(), self.state).await
            }
        }
    }
}

impl Cutover<'_> {
    fn has_lost(&self, entry: &RestoredData) -> bool { entry.is_gone(&self.machines.claimed.state()) }

    async fn destination<'entry>(&'entry self, restore: Uuid, entry: &'entry RestoredData) -> Result<Destination<'entry>, DeploymentError> {
        self.machines.open(entry).await?.destination(restore, &entry.change)
    }

    // --- [LOGINS]

    fn misses_machine(&self) -> bool {
        let state = self.machines.claimed.state();
        self.machines.state.hosts.keys().any(|machine| !state.retains_work(machine.name()))
    }

    fn shares<'entry>(&'entry self, entries: impl IntoIterator<Item = &'entry RestoredData>) -> BTreeMap<&'entry Name, Vec<&'entry Share>> {
        let instances = &self.placement.resources.instances;
        let served = entries.into_iter().filter_map(|entry| match &entry.data {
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

    fn holders(&self, entries: &[RestoredData]) -> BTreeSet<Address> {
        let (shares, state) = (self.shares(entries), self.machines.claimed.state());
        let is_renewed = |login: &Generation| shares.get(&*login.instance).into_iter().flatten().any(|share| login_roles(&share.native_name, true).any(|role| role == login.role));
        let holds = |owner: &&Address| owner.kind() != Kind::App && state.work(owner).into_iter().flat_map(|work| work.requirements().credentials).any(is_renewed);
        self.writers.owners.iter().filter(holds).cloned().collect()
    }

    async fn renew_logins(&self, restore: Uuid, entries: &[RestoredData], restored: &[&RestoredData], pause: &Pause) -> Result<(), DeploymentError> {
        let claimed = &self.machines.claimed;
        if !self.misses_machine() || !self.holders(entries).is_subset(&pause.deploys) {
            return Ok(());
        }
        for (instance, shares) in self.shares(restored.iter().copied()) {
            self.end_former_logins(instance, &shares).await?;
            let renewing = claimed.claim.update(|state| {
                state.services.instances.get_mut(instance).into_iter().for_each(|held| shares.iter().for_each(|share| held.renew(share, restore)));
                Ok::<_, StateFailure>(())
            });
            renewing.await?;
            self.end_former_logins(instance, &shares).await?;
        }
        Ok(())
    }

    async fn end_former_logins(&self, instance: &Name, shares: &[&Share]) -> Result<(), DeploymentError> {
        let (claimed, state) = (&self.machines.claimed, self.machines.claimed.state());
        let stored = state.writer(instance)?;
        let machine = stored.machine.ok_or_else(|| refused(instance, "runs on no machine, so its logins cannot be replaced"))?;
        let target = ServiceTarget { docker: self.machines.docker(machine.name()).await?, stored };
        let is_renewed = |client: &&Client| shares.iter().any(|share| login_roles(&share.native_name, true).any(|role| role == client.role));
        let passing = stored.instance.credentials.passing.values().filter(is_renewed).cloned().collect::<Vec<_>>();
        for client in &passing {
            claimed.claim.admit().await?;
            client.succeed(claimed, &state, target).await?;
        }
        Ok(claimed.claim.end_former_logins(instance, &passing).await?)
    }
}

// --- [RETURNING_MACHINES]

fn unsettled<'state>(
    recorded: &'state Snapshot,
    state: &'state Snapshot,
    machine: &'state Name,
) -> impl Iterator<Item = (&'state Restoration, &'state CompletedRestore, BTreeMap<usize, &'state RestoredData>)> {
    completed::<Restoration>(recorded).filter_map(move |(ended, work, result)| {
        let is_here = |entry: &RestoredData| entry.source.machine().map(Id::name).into_iter().chain(entry.holder(state)).any(|on| on == machine) && !entry.is_gone(state);
        let is_superseded = |entry: &RestoredData| entry.is_replaced(state, ended) || is_restored_since(recorded, ended, |data| *data == entry.data);
        let left = work.with(result, RestoreOutcome::Unreached).filter(|(_, entry)| is_here(entry) && !is_superseded(entry)).collect::<BTreeMap<_, _>>();
        (!left.is_empty()).then_some((work, result, left))
    })
}

impl Claimed<'_> {
    pub(crate) async fn settle_restores(&self, machine: &Machine) -> Result<Vacancy, DeploymentError> {
        let (state, name) = (Context::state(self).await?, machine.id.name());
        if unsettled(&state, &state, name).next().is_none() {
            return Ok(Vacancy::Ready);
        }
        let settling = self.beside([Address::from(Segment::Backup)], async |holding| {
            let settling = self.run.bounded(async || {
                let (recorded, state) = (holding.state(), self.claim.current().await?);
                for (work, result, left) in unsettled(&recorded, &state, name) {
                    work.settle_unreached(self, holding.claim, result, left).await?;
                }
                Ok::<_, DeploymentError>(())
            });
            match DeploymentError::contained(settling.await)? {
                Ok(()) => Ok(Vacancy::Ready),
                Err(failure) if self.run.is_interrupted() => Err(failure),
                Err(failure) => Ok(Vacancy::Waiting {
                    reason: format!("a restore ended without the data on it, which has to serve again first. If its server is gone, `apply` makes it again: {}", Report::new(failure)),
                }),
            }
        });
        Vacancy::unless_held(settling.await)
    }
}

impl Restoration {
    async fn settle_unreached(&self, claimed: &Claimed<'_>, holding: &Claim, result: &CompletedRestore, left: BTreeMap<usize, &RestoredData>) -> Result<(), DeploymentError> {
        let state = claimed.state();
        let placement = placement(claimed.document, claimed.environment, &state.native())?;
        let cutover = Cutover::new(*claimed, &state, &placement, self, true);
        let settling = async {
            let undecided = left.iter().map(|(&index, entry)| (index, if entry.change.is_staged() { RestoreOutcome::Undecided } else { RestoreOutcome::Undone }));
            let decided = self.decided(&cutover, undecided.collect(), &BTreeMap::new()).await?;
            let unrelayed = self.disagreements(&cutover, self.with(&decided, RestoreOutcome::Restored), true).await?.into_iter().map(|(database, _)| database);
            self.serve(&cutover, &decided.databases).await?;
            let is_awaited = |data: &Data| state.conditions.iter().any(|(machine, condition)| condition.awaiting.contains_key(data) && claimed.claim.writes(&Address::from(machine).operation()));
            let awaited = self.with(&decided, RestoreOutcome::Restored).map(|(_, entry)| &entry.data).filter(|data| is_awaited(data)).collect::<BTreeSet<_>>();
            if !awaited.is_empty() {
                claimed.settle_archives(cutover.archives(&self.store).repository().await?, &awaited).await?;
            }
            let earlier = result.clone();
            let settled = CompletedRestore {
                outcomes: iter::chain(earlier.outcomes, decided.outcomes).collect(),
                databases: iter::chain(earlier.databases.into_iter().filter(|(index, _)| !left.contains_key(index)), decided.databases).collect(),
                unrelayed: iter::chain(earlier.unrelayed, unrelayed).collect(),
                withdrawn: earlier.withdrawn,
            };
            let address = address(self.id)?;
            let recording = holding.record(&address, |record| {
                if let Some(outputs) = record.outputs_mut() {
                    *outputs = Outputs::of::<Self>(settled);
                }
            });
            Ok(recording.await?)
        };
        claimed.run.settling(Box::pin(settling), cutover.finished()).await
    }
}
