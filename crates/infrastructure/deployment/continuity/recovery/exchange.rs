use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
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
use zirbana_provisioning::procedure::{Next, Until};
use zirbana_service_manager::ServiceId;

use super::data::{Selected, is_restored_since, select};
use super::queues::partners;
use super::server::recovered;
use super::{Cutover, FormerContents, Machines, Open, address, completed};
use crate::DeploymentError;
use crate::continuity::data::{Contents, Opened};
use crate::continuity::loading::Destination;
use crate::continuity::writers::{CONTENT_DUTIES, writers_for};
use crate::continuity::{lock_end, lost_machine};
use crate::host::progress::{Phase, Progress};
use crate::machines::daemons::UnitName;
use crate::operator::{Claimed, Context};
use crate::services::ServiceTarget;
use crate::services::credentials::Change;
use crate::state::availability::Condition;
use crate::state::generations::login_roles;
use crate::state::work::Infrastructure;
use crate::state::work::continuity::{CompletedRestore, Data, DataChange, Database, Pause, Proof, Restoration, RestoreOutcome, RestoreScope, RestoreStage, RestoredData, Write};
use crate::state::work::workloads::Generation;
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [WRITES]

impl RestoredData {
    pub(super) fn replayed_with(&self, other: &Self) -> Option<&docker::Restoration> {
        let is_shared = (self.data.instance(), self.change.recovery()?) == (other.data.instance(), other.change.recovery()?);
        self.change.restoration().filter(|_| is_shared)
    }

    fn reached(&self, write: Option<&Write>, state: &Snapshot) -> Option<Write> {
        match (write, self.change.is_staged()) {
            (Some(Write::Begun | Write::Completed(_)), false) => write.cloned(),
            _ if self.is_gone(state) => Some(Write::Unreached(write.and_then(Write::proof).cloned())),
            (Some(Write::Completed(_)), true) if self.machine().map(Id::name) == self.holder(state) => write.cloned(),
            (Some(Write::Begun | Write::Completed(_) | Write::Unreached(_)), true) => Some(Write::Begun),
            (Some(Write::Unreached(_)), false) | (None, _) => None,
        }
    }
}

impl RestoreStage {
    pub(super) fn writes(&self, work: &Restoration, state: &Snapshot) -> BTreeMap<usize, Write> {
        match self {
            Self::Activating { completed, .. } | Self::Ending(completed) => iter::chain(work.reached(const { &BTreeMap::new() }, state), completed.writes.clone()).collect(),
            Self::Reserving | Self::Loading { .. } | Self::Pausing(_) | Self::Sealing(_) | Self::Exchanging { .. } | Self::Resuming { .. } =>
                work.reached(self.written().unwrap_or(const { &BTreeMap::new() }), state),
        }
    }
}

// --- [PROCEDURE]

impl Restoration {
    pub(super) fn title(&self) -> String { format!("restore {}", self.id) }

    pub(super) fn owners(&self) -> BTreeSet<Address> { self.entries.iter().flat_map(|entry| &entry.owners).cloned().collect() }

    pub(super) fn duties(&self) -> impl Iterator<Item = (Name, HostDuty)> {
        let duties = |data: &Data| CONTENT_DUTIES.into_iter().chain(matches!(data, Data::Server(_)).then_some(HostDuty::BaseBackup));
        self.entries.iter().filter_map(|entry| Some((entry.machine()?, &entry.data))).flat_map(move |(machine, data)| duties(data).map(move |duty| (machine.name().clone(), duty)))
    }

    pub(super) fn revises(&self, open: &Open<'_, Self>) -> bool {
        let is_unwritten = |index| matches!(&open.stage, RestoreStage::Exchanging { writes, .. } if matches!(writes.get(&index), None | Some(Write::Begun)));
        let is_same = *self == Self { entries: self.entries.clone(), ..open.work.clone() } && self.entries.len() == open.work.entries.len();
        is_same && self.entries().zip(&open.work.entries).all(|((index, next), former)| next == former || is_unwritten(index) && next.revises(former))
    }

    pub(super) fn reads(&self, state: &Snapshot) -> BTreeSet<Address> { self.entries.iter().filter_map(|entry| entry.data.server(state).or_else(|| entry.data.owner().cloned())).collect() }

    // --- [STAGES]

    pub(super) fn operates(&self, stage: &RestoreStage, state: &Snapshot) -> BTreeSet<Address> {
        let (RestoreStage::Resuming { .. } | RestoreStage::Activating { .. }) = stage else { return BTreeSet::new() };
        let writes = stage.writes(self, state);
        let machines = self.entries().flat_map(|(index, entry)| {
            let outcome = entry.outcome(writes.get(&index));
            let is_kept = matches!(outcome, RestoreOutcome::Restored | RestoreOutcome::Undecided);
            let is_awaited = move |condition: &Condition| is_kept && condition.awaiting.get(&entry.data).is_some_and(|awaited| entry.reservation == Some(awaited.reservation));
            let awaiting = state.conditions.iter().filter(move |(_, condition)| is_awaited(condition)).map(|(machine, _)| machine);
            entry.machine().filter(move |_| outcome == RestoreOutcome::Lost).into_iter().chain(awaiting)
        });
        let server = self.server().filter(|_| recovered(&writes).is_some());
        machines.map(Address::from).chain(server.map(|server| state.services.address(server.instance))).collect()
    }

    pub(super) fn without(&self, stage: &RestoreStage, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Option<RestoreStage> {
        let (address, standing) = (Address::from(machine), state.programs_on(machine).collect::<BTreeSet<_>>());
        let stays = |owner: &Address| !address.contains(owner) && !standing.contains(owner);
        let spared = |Pause { writers, deploys }: Pause| Pause { writers: writers.into_iter().filter(|(on, _)| on != machine).collect(), deploys: deploys.into_iter().filter(stays).collect() };
        let next = match stage.clone() {
            RestoreStage::Resuming { pause, writes, withdrawn } => RestoreStage::Resuming { pause: spared(pause), writes, withdrawn },
            RestoreStage::Activating { owners, completed } => RestoreStage::Activating { owners: owners.into_iter().filter(stays).collect(), completed },
            stage @ (RestoreStage::Reserving | RestoreStage::Loading { .. } | RestoreStage::Pausing(_) | RestoreStage::Sealing(_) | RestoreStage::Exchanging { .. } | RestoreStage::Ending(_)) => stage,
        };
        let has_data = !matches!(stage, RestoreStage::Activating { .. }) && self.entries.iter().any(|entry| entry.holder(state) == Some(machine.name()));
        (has_data || next != *stage).then_some(next)
    }

    fn reached(&self, written: &BTreeMap<usize, Write>, state: &Snapshot) -> BTreeMap<usize, Write> {
        self.entries().filter_map(|(index, entry)| Some((index, entry.reached(written.get(&index), state)?))).collect()
    }

    fn left_beside(&self, writes: &BTreeMap<usize, Write>) -> impl Iterator<Item = (usize, &RestoredData)> {
        self.with(writes, RestoreOutcome::Restored).filter(|(_, entry)| matches!(entry.change, DataChange::Disk { .. }))
    }

    pub(super) fn conclusion(&self, owners: BTreeSet<Address>, completed: CompletedRestore) -> Next<RestoreStage, CompletedRestore> {
        let is_left = |(index, entry): (usize, &RestoredData)| match entry.outcome(completed.writes.get(&index)) {
            RestoreOutcome::Undone => entry.change.is_staged(),
            RestoreOutcome::Restored => completed.withdrawn.is_none() && matches!(entry.data, Data::Server(_)),
            RestoreOutcome::Lost | RestoreOutcome::Undecided | RestoreOutcome::Unreached => false,
        };
        let is_ending = completed.writes.is_empty() || self.entries().any(is_left) || self.left_beside(&completed.writes).next().is_some();
        match (owners.is_empty(), is_ending) {
            (false, _) => Next::Stage(RestoreStage::Activating { owners, completed }),
            (true, true) => Next::Stage(RestoreStage::Ending(completed)),
            (true, false) => Next::Complete(completed),
        }
    }

    // --- [FORMER_DATA]

    pub(super) fn former(&self, completed: &CompletedRestore) -> FormerContents {
        let Self { id, backend, environment, keep_until, .. } = self.clone();
        FormerContents { id, backend: backend.0, environment: environment.0, keep_until, retained: self.replaced(completed).map(|(_, former)| former).collect() }
    }

    pub(super) async fn forget(&self, claimed: &Claimed<'_>, state: &Snapshot, completed: &CompletedRestore) -> Result<(), DeploymentError> {
        self.replaced(completed).try_for_each(|(entry, _)| {
            let (now, was) = (entry.data.machine(state)?, entry.machine().map(Id::name));
            let system = entry.data.instance().and_then(|instance| state.replication(instance)).map(|replication| replication.system);
            let is_replicated = entry.change.restoration().is_some_and(|restoration| Some(restoration.system) == system);
            (is_replicated || was == Some(now)).ok_or_else(|| DeploymentError::refused(&entry.data, format_args!("its former data is on {}, and it is on {now} now", was.into_iter().format(", "))))
        })?;
        let machines = Machines::new(*claimed, state);
        let forgetting = stream::iter(self.replaced(completed)).then(async |(entry, _)| {
            claimed.claim.admit().await?;
            machines.open(entry).await?.destination(self.id, &entry.change)?.forget().await
        });
        DeploymentError::collected(forgetting.collect::<Vec<_>>().await)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [EXECUTION]

impl Cutover<'_> {
    pub(super) async fn review(&self) -> Result<(), DeploymentError> {
        let state = self.machines.state;
        let (awaited, is_begun) = (lost_machine::Awaited::of(state), Open::<Restoration>::of(state).is_some());
        if !is_begun {
            (self.work.keep_until > Timestamp::now()).ok_or_else(|| DeploymentError::refused(&self.work.environment, "the restore plan expired. Plan the restore again"))?;
            self.archives().require_awaited(state)?;
        }
        self.machines.claimed.require_unpaused(&self.writers).await?;
        let selected = select(self.placement, state, &awaited, &self.work.scope)?;
        let planned = self.work.entries.iter().map(|entry| (&entry.data, entry)).collect::<BTreeMap<_, _>>();
        let changes = planned.into_iter().merge_join_by(&selected, |(planned, _), (data, _)| planned.cmp(data)).filter_map(|pair| match pair {
            EitherOrBoth::Left((data, _)) => Some(DeploymentError::refused(data, "is in the plan and no longer part of this restore. Plan the restore again")),
            EitherOrBoth::Right((data, _)) => Some(DeploymentError::refused(data, "is part of this restore and not in the plan. Plan the restore again")),
            EitherOrBoth::Both((data, entry), (_, selected)) => {
                let planned = Selected { owners: entry.owners.clone(), on: entry.on.clone(), reservation: entry.reservation };
                (planned != *selected).then(|| DeploymentError::refused(data, format_args!("was {planned} in the plan, and is {selected} now. Plan the restore again")))
            }
        });
        DeploymentError::all(changes)?;
        let reviewing = stream::iter(&self.work.entries).map(async |entry| {
            let pinned = awaited.archive(&entry.data).and_then(|awaited| awaited.source.archive()).filter(|_| self.work.scope == RestoreScope::MachineRecovery);
            self.require_archives(entry, pinned).await?;
            let destination = self.destination(entry).await?;
            destination.admit().await?;
            if is_begun { destination.require_copy().await } else { self.require_unsaved(entry).await }?;
            self.require_bucket(entry).await
        });
        reviewing.buffered(self.machines.claimed.run.parallel.get()).try_collect().await
    }

    pub(super) async fn perform(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, stage: RestoreStage) -> Result<Next<RestoreStage, CompletedRestore>, DeploymentError> {
        const RECHECK: Duration = Duration::from_secs(2);
        let claimed = &self.machines.claimed;
        match stage {
            RestoreStage::Reserving => {
                let (sources, repository) = (self.work.entries.iter().filter_map(|entry| entry.archive.as_ref()), self.archives().repository().await?);
                step.bounded(claimed.reserve(sources, repository, step.request.id)).await??;
                Ok(Next::Stage(RestoreStage::Loading { loaded: BTreeSet::new() }))
            }
            RestoreStage::Loading { loaded } => match self.work.entries().find(|(index, entry)| entry.change.is_staged() && !loaded.contains(index)) {
                None => {
                    step.bounded(self.require_agreement(Data::is_postgres)).await??;
                    Ok(Next::Stage(RestoreStage::Pausing(Pause::default())))
                }
                Some((index, entry)) => {
                    let left = self.work.entries().filter(|(other, _)| *other != index && !loaded.contains(other));
                    let (others, beside): (Vec<_>, Vec<_>) = left.filter_map(|(other, next)| Some((other, next.replayed_with(entry)?))).unzip();
                    let staging = async || self.destination(entry).await?.stage(claimed, &beside, async || self.read(entry).await).await;
                    step.perform(staging()).await??;
                    Ok(Next::Stage(RestoreStage::Loading { loaded: iter::chain(loaded, [index]).chain(others).collect() }))
                }
            },
            RestoreStage::Pausing(pause) => {
                self.reviewed.get_or_try_init(async || step.bounded(self.review()).await?).await?;
                if let Some(reason) = step.bounded(claimed.end_copies(&self.writers)).await?? {
                    return Ok(Next::Wait { stage: RestoreStage::Pausing(pause), until: Until::After(RECHECK), reason });
                }
                let pause = self.pause(step, &pause, RestoreStage::Pausing).await?;
                step.bounded(self.require_agreement(|data| matches!(data, Data::Server(_)))).await??;
                Ok(Next::Stage(RestoreStage::Sealing(pause)))
            }
            RestoreStage::Sealing(pause) => {
                let pause = self.pause(step, &pause, RestoreStage::Sealing).await?;
                let sealed = step.perform(self.each(self.work.entries(), async |_, destination| destination.seal(claimed).await)).await??;
                step.bounded(self.require_agreement(|data| data.database().is_some())).await??;
                for entry in &self.work.entries {
                    self.preserve(step, entry).await?;
                }
                step.bounded(self.require_room()).await??;
                let writes = sealed.into_iter().filter_map(|(index, proof)| Some((index, Write::Completed(Some(proof?))))).collect::<BTreeMap<_, _>>();
                Ok(Next::Stage(if writes.is_empty() { RestoreStage::Exchanging { pause, writes } } else { RestoreStage::Resuming { pause, writes, withdrawn: None } }))
            }
            RestoreStage::Exchanging { pause, writes } => {
                let pause = self.pause(step, &pause, |pause| RestoreStage::Exchanging { pause, writes: writes.clone() }).await?;
                let is_due = |(index, entry): &(usize, &RestoredData)| match writes.get(index) {
                    Some(Write::Completed(_) | Write::Unreached(_)) => false,
                    Some(Write::Begun) => entry.change.is_staged() || !self.has_lost(entry),
                    None => true,
                };
                let Some((index, entry)) = self.work.entries().find(is_due) else { return Ok(Next::Stage(RestoreStage::Resuming { pause, writes, withdrawn: None })) };
                let write = if self.has_lost(entry) {
                    Write::Unreached(None)
                } else {
                    self.preserve(step, entry).await?;
                    match writes.get(&index) {
                        Some(_) => Write::Completed(self.exchange(step, entry).await?),
                        None => Write::Begun,
                    }
                };
                Ok(Next::Stage(RestoreStage::Exchanging { pause, writes: writes.into_iter().chain([(index, write)]).collect() }))
            }
            RestoreStage::Resuming { pause, writes, withdrawn } => {
                let writes = step.bounded(self.decided(&writes)).await??;
                let disagreements = withdrawn.is_some().then(|| self.disagreements(self.work.with(&writes, RestoreOutcome::Restored), RestoreOutcome::Restored));
                let disagreements = step.bounded(OptionFuture::from(disagreements)).await?.transpose()?;
                let completed = CompletedRestore { writes, unrelayed: disagreements.into_iter().flatten().map(|(database, _)| database).collect(), withdrawn };
                step.bounded(self.settle(step.request.id, &pause, &completed)).await??;
                Ok(self.work.conclusion(pause.deploys, completed))
            }
            stage @ RestoreStage::Activating { .. } => Ok(Next::Wait { stage, until: Until::NextRun, reason: "programs of the replaced machine wait for their release".to_owned() }),
            RestoreStage::Ending(CompletedRestore { writes, unrelayed, withdrawn }) => {
                let writes = iter::chain(self.work.reached(&BTreeMap::new(), &claimed.state()), writes).collect::<BTreeMap<_, _>>();
                let decided = step.bounded(self.each(self.work.with(&writes, RestoreOutcome::Undone), async |_, destination| destination.decide(None).await)).await??;
                step.bounded(self.clear_former(&writes)).await??;
                step.bounded(self.release(&writes, step.request.id)).await?.unwrap_or_else(|error| unreleased(&error));
                let writes = iter::chain(writes, decided.into_iter().filter_map(|(index, write)| Some((index, write?)))).collect::<BTreeMap<_, _>>();
                Ok(match withdrawn {
                    Some(reason) if writes.is_empty() => Next::Undone { reason },
                    withdrawn => Next::Complete(CompletedRestore { writes, unrelayed, withdrawn }),
                })
            }
        }
    }

    // --- [REVIEW]

    async fn require_archives(&self, entry: &RestoredData, pinned: Option<&Archive>) -> Result<(), DeploymentError> {
        let (data, archives, subject) = (&entry.data, self.archives(), entry.data.subject(self.machines.state));
        if let Some(archive) = &entry.archive {
            (archive.subject == subject).ok_or_else(|| DeploymentError::refused(data, format_args!("the plan names an archive of {}, and its archives are those of {subject}", archive.subject)))?;
            let other = pinned.filter(|pinned| !pinned.is_same_copy(archive));
            other.map_or(Ok(()), |pinned| Err(DeploymentError::refused(data, format_args!("the plan names archive {}, and {} waits for this data", archive.id, pinned.id))))?;
            archives.repository().await?.refresh(archive).await?;
        }
        Ok(())
    }

    async fn require_unsaved(&self, entry: &RestoredData) -> Result<(), DeploymentError> {
        let (data, archives) = (&entry.data, self.archives());
        let Some(former) = entry.former_archives.last() else { return Ok(()) };
        archives.require_lock().await?;
        let taken = archives.repository().await?.find(&data.subject(self.machines.state), &former.id.into()).await?;
        taken.map_or(Ok(()), |taken| {
            Err(DeploymentError::refused(data, format_args!("archive {} exists already, and the plan saves the former contents under that ID. Plan the restore again", taken.id)))
        })
    }

    async fn require_bucket(&self, entry: &RestoredData) -> Result<(), DeploymentError> {
        let DataChange::Bucket { .. } = &entry.change else { return Ok(()) };
        let (contents, file) = self.read(entry).await?;
        let current = self.machines.open(entry).await?.compare(&contents, &file).await?;
        (current == entry.change).ok_or_else(|| DeploymentError::refused(&entry.data, "the bucket changed after review. Preview the restore again"))
    }

    async fn require_room(&self) -> Result<(), DeploymentError> {
        let mut free = BTreeMap::<(Option<Name>, PathBuf), u64>::new();
        for entry in self.work.entries.iter().filter(|entry| !self.has_lost(entry)) {
            let (DataChange::Volume { .. }, Some(archive)) = (&entry.change, &entry.archive) else { continue };
            let Some(room) = self.machines.open(entry).await?.replacing(&archive.read_description::<Contents>()?).await? else { continue };
            let place = (entry.holder(self.machines.state).cloned(), room.filesystem.mount.clone());
            let left = free.get(&place).copied().unwrap_or_else(|| room.filesystem.writable_bytes());
            free.insert(place, room.left(&entry.data, left)?);
        }
        Ok(())
    }

    // --- [ARCHIVES]

    async fn read(&self, entry: &RestoredData) -> Result<(Contents, NamedTempFile), DeploymentError> {
        let archives = self.archives();
        let archive = entry.archive.as_ref().ok_or_else(|| DeploymentError::refused(&entry.data, "comes from a continuous archive, which holds no file of this data alone"))?;
        archives.read(&entry.data, &archives.repository().await?.refresh(archive).await?).await
    }

    async fn preserve(&self, step: &Step<'_, Infrastructure, DeploymentError>, entry: &RestoredData) -> Result<(), DeploymentError> {
        let Some(former) = entry.former_archives.last().filter(|_| !self.has_lost(entry)) else { return Ok(()) };
        let (archives, claim, subject) = (self.archives(), self.machines.claimed.claim, entry.data.subject(self.machines.state));
        let repository = archives.repository().await?;
        let saving = async || {
            let archive = match repository.find(&subject, &former.id.into()).await? {
                Some(archive) => archive,
                None => {
                    self.destination(entry).await?.admit().await?;
                    self.require_bucket(entry).await?;
                    let captured = self.machines.open(entry).await?.capture(|_| false, drop).await?;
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

    async fn each<'entry, T>(
        &self,
        entries: impl IntoIterator<Item = (usize, &'entry RestoredData)>,
        work: impl AsyncFn(usize, Destination<'_>) -> Result<T, DeploymentError>,
    ) -> Result<Vec<(usize, T)>, DeploymentError> {
        let staged = entries.into_iter().filter(|(_, entry)| entry.change.is_staged() && !self.has_lost(entry));
        let working = stream::iter(staged).then(async |(index, entry)| {
            self.machines.claimed.claim.admit().await?;
            Ok((index, work(index, self.destination(entry).await?).await?))
        });
        DeploymentError::collected(working.collect::<Vec<_>>().await)
    }

    async fn exchange(&self, step: &Step<'_, Infrastructure, DeploymentError>, entry: &RestoredData) -> Result<Option<Proof>, DeploymentError> {
        let run = self.machines.claimed.run;
        let address = entry.owners.first().cloned().or_else(|| entry.data.server(self.machines.state)).unwrap_or_else(|| Segment::Backup.into());
        run.progressed(Progress::Change { address: address.clone(), phase: Phase::Started { request: self.work.id, resumed: false } });
        let installing = async || self.destination(entry).await?.install(async || self.read(entry).await).await;
        let installed = step.perform(installing()).await??;
        run.progressed(Progress::Change { address, phase: Phase::Completed });
        Ok(installed)
    }

    async fn decided(&self, written: &BTreeMap<usize, Write>) -> Result<BTreeMap<usize, Write>, DeploymentError> {
        let reached = self.work.reached(written, &self.machines.claimed.state());
        let undecided = self.work.with(&reached, RestoreOutcome::Undecided);
        let decided = self.each(undecided, async |index, destination| destination.decide(written.get(&index).and_then(Write::proof)).await).await?;
        let decided = decided.into_iter().collect::<BTreeMap<_, _>>();
        Ok(reached.into_iter().filter_map(|(index, write)| Some((index, decided.get(&index).cloned().unwrap_or(Some(write))?))).collect())
    }

    async fn disagreements<'entry>(&self, copies: impl Iterator<Item = (usize, &'entry RestoredData)>, outcome: RestoreOutcome) -> Result<Vec<(Database, String)>, DeploymentError> {
        let claimed = &self.machines.claimed;
        let copies = copies.filter(|(_, entry)| entry.data.is_postgres() && !self.has_lost(entry)).collect::<Vec<_>>();
        let restored = self.each(copies.iter().copied(), async |_, destination| destination.relays(claimed, outcome).await).await?;
        let (state, restored) = (claimed.state(), restored.into_iter().flat_map(|(_, relays)| relays).collect());
        let others = partners(self.placement, &state, |database| copies.iter().any(|(_, entry)| entry.data.holds(database)));
        claimed.disagreements(self.placement, &state, restored, others, &self.work.unsent).await
    }

    async fn require_agreement(&self, is_compared: impl Fn(&Data) -> bool) -> Result<(), DeploymentError> {
        let disagreements = self.disagreements(self.work.entries().filter(|(_, entry)| is_compared(&entry.data)), RestoreOutcome::Undone).await?;
        DeploymentError::all(disagreements.into_iter().map(|(database, conflict)| DeploymentError::refused(database, conflict)))
    }

    // --- [ENDING]

    async fn settle(&self, request: Uuid, pause: &Pause, completed: &CompletedRestore) -> Result<(), DeploymentError> {
        let (Machines { state, claimed, .. }, writes) = (&self.machines, &completed.writes);
        let restored = self.work.with(writes, RestoreOutcome::Restored).map(|(_, entry)| entry).collect::<Vec<_>>();
        if let (Some(server), Some(recovered)) = (self.work.server(), recovered(writes)) {
            self.direct(&server, recovered).await?;
        }
        self.serve(writes, RestoreOutcome::Restored).await?;
        let returned = self.serve(writes, RestoreOutcome::Undone).await;
        returned.unwrap_or_else(|error| tracing::warn!(%error, "could not open every database again before its programs start"));
        self.renew_logins(request, &restored, pause).await?;
        let lost = self.work.with(writes, RestoreOutcome::Lost).flat_map(|(_, entry)| &entry.owners).cloned().collect::<BTreeSet<_>>();
        let stays = writers_for(state, &self.placement.dependencies, &lost).into_keys().chain(self.waiting()).chain(pause.deploys.iter().cloned()).collect::<BTreeSet<_>>();
        let unrelayed = completed.unrelayed.iter().flat_map(|database| state.writing_machine(&database.instance).into_iter().chain(state.relays_to(&database.instance)).map(Id::name));
        let (unrelayed, relay) = (unrelayed.collect::<BTreeSet<_>>(), UnitName::from(HostDuty::OutboxRelay).service_name(&claimed.project));
        let is_relay = |machine: &Name, service: Option<&ServiceId>| service.is_some_and(|service| service.name == relay) && unrelayed.contains(machine);
        claimed.resume_writers(&pause.writers, |machine, service, owner| stays.contains(owner) || is_relay(machine, service)).await?;
        let releasing = async || {
            self.release(writes, request).await?;
            claimed.settle_archives(self.archives().repository().await?, &restored.iter().map(|entry| &entry.data).collect()).await
        };
        match (releasing().await, &completed.withdrawn) {
            (released, None) => released,
            (released, Some(_)) => released.inspect_err(unreleased).or(Ok(())),
        }
    }

    async fn clear_former(&self, writes: &BTreeMap<usize, Write>) -> Result<(), DeploymentError> {
        self.each(self.work.left_beside(writes), async |_, destination| destination.forget().await).await.map(drop)
    }

    async fn release(&self, writes: &BTreeMap<usize, Write>, request: Uuid) -> Result<(), DeploymentError> {
        let reserved = self.work.entries().filter(|(index, entry)| entry.outcome(writes.get(index)) != RestoreOutcome::Lost).filter_map(|(_, entry)| entry.archive.as_ref());
        self.machines.claimed.release(reserved, self.archives().repository().await?, request).await
    }

    async fn serve(&self, writes: &BTreeMap<usize, Write>, outcome: RestoreOutcome) -> Result<(), DeploymentError> {
        let servers = self.work.with(writes, outcome).filter(|(_, entry)| entry.data.is_postgres());
        self.each(servers, async |_, destination| destination.serve(&self.machines.claimed, outcome).await).await.map(drop)
    }

    pub(super) fn deploys(&self) -> BTreeSet<Address> {
        let daemons = self.writers.duties.keys().map(|machine| Address::from(Segment::Machine(machine.clone())).child(Segment::Daemons));
        match self.work.entries.iter().any(|entry| entry.reservation.is_some()) {
            true => self.writers.owners.iter().cloned().chain(daemons).collect(),
            false if self.misses_machine() => self.holders(),
            false => BTreeSet::new(),
        }
    }
}

fn unreleased(error: &DeploymentError) {
    tracing::warn!(%error, "could not release the archives of a restore that is given up. The next `backup prune` does it");
}

// --- [MACHINES]

impl Machines<'_> {
    async fn open<'opened>(&'opened self, entry: &'opened RestoredData) -> Result<Opened<'opened>, DeploymentError> {
        match entry.data.in_cluster(&self.claimed, self.state, Some(self.claimed.claim)).await? {
            Some(opened) => Ok(opened),
            None => {
                let machine = entry.holder(self.state).ok_or_else(|| DeploymentError::refused(&entry.data, "has no recorded machine. Apply its current placement first"))?;
                entry.data.open(self.docker(machine).await?, self.claimed.home(), self.state).await
            }
        }
    }
}

impl Cutover<'_> {
    fn has_lost(&self, entry: &RestoredData) -> bool { entry.is_gone(&self.machines.claimed.state()) }

    async fn destination<'entry>(&'entry self, entry: &'entry RestoredData) -> Result<Destination<'entry>, DeploymentError> {
        (!self.has_lost(entry)).ok_or_else(|| DeploymentError::refused(&entry.data, format_args!("was on {}, which was lost since the plan", entry.on)))?;
        self.machines.open(entry).await?.destination(self.work.id, &entry.change)
    }

    // --- [LOGINS]

    fn misses_machine(&self) -> bool {
        let state = self.machines.claimed.state();
        self.machines.state.hosts.keys().any(|machine| !state.target(machine.name()).retains_work())
    }

    fn shares<'entry>(&'entry self, entries: impl IntoIterator<Item = &'entry RestoredData>) -> BTreeMap<&'entry Name, Vec<&'entry Share>> {
        let instances = &self.placement.resources.instances;
        let served = entries.into_iter().filter_map(|entry| match &entry.data {
            Data::Database(Database { instance, name }) => Some((instance, Some(name.as_str()))),
            Data::KeyValue(instance) | Data::Server(instance) => Some((instance, None)),
            Data::Keys { .. } | Data::Bucket { .. } | Data::Volume(_) => None,
        });
        let shares = served.flat_map(|(instance, object)| {
            let placed = instances.iter().filter(move |placed| *placed.name() == **instance);
            placed.flat_map(move |placed| placed.shares.iter().filter(move |share| object.is_none_or(|object| share.object() == object)).map(move |share| (placed.name(), [share])))
        });
        grouped(shares)
    }

    fn holders(&self) -> BTreeSet<Address> {
        let (shares, state) = (self.shares(&self.work.entries), self.machines.claimed.state());
        let is_renewed = |login: &Generation| shares.get(&*login.instance).into_iter().flatten().any(|share| login_roles(&share.native_name, true).any(|role| role == login.role));
        let holds = |owner: &&Address| owner.kind() != Kind::App && state.work(owner).into_iter().flat_map(|work| work.requirements().credentials).any(is_renewed);
        self.writers.owners.iter().filter(holds).cloned().collect()
    }

    async fn renew_logins(&self, restore: Uuid, restored: &[&RestoredData], pause: &Pause) -> Result<(), DeploymentError> {
        let claimed = &self.machines.claimed;
        if !self.misses_machine() || !self.holders().is_subset(&pause.deploys) {
            return Ok(());
        }
        for (instance, shares) in self.shares(restored.iter().copied()) {
            self.end_former_logins(instance, &shares).await?;
            claimed.claim.update(|state| state.services.instances.get_mut(instance).into_iter().for_each(|held| shares.iter().for_each(|share| held.renew(share, restore)))).await?;
            self.end_former_logins(instance, &shares).await?;
        }
        Ok(())
    }

    async fn end_former_logins(&self, instance: &Name, shares: &[&Share]) -> Result<(), DeploymentError> {
        let (claimed, state) = (&self.machines.claimed, self.machines.claimed.state());
        let stored = state.writer(instance)?;
        let machine = stored.machine.ok_or_else(|| DeploymentError::refused(instance, "runs on no machine, so its logins cannot be replaced"))?;
        let target = ServiceTarget { docker: self.machines.docker(machine.name()).await?, stored };
        let is_renewing = |role: &String| stored.instance.logins.get(role).is_some_and(|login| login.next.is_some());
        let renewing = shares.iter().flat_map(|share| login_roles(&share.native_name, true)).filter(is_renewing).unique().collect::<Vec<_>>();
        for change in [Change::Issue, Change::End] {
            target.change_logins(&claimed.context(), &renewing, change).await?;
        }
        Ok(claimed.claim.settle_logins(instance, &renewing).await?)
    }
}

// --- [RETURNING_MACHINES]

pub(super) fn unsettled<'state>(recorded: &'state Snapshot, state: &'state Snapshot, machine: &'state Name) -> impl Iterator<Item = (&'state Restoration, BTreeMap<usize, Write>)> {
    completed(recorded).filter_map(move |(ended, work, result)| {
        let is_here = |entry: &RestoredData| entry.machine().map(Id::name).into_iter().chain(entry.holder(state)).any(|on| on == machine) && !entry.is_gone(state);
        let is_superseded = |entry: &RestoredData| entry.is_replaced(state, ended) || is_restored_since(recorded, ended, |data| *data == entry.data);
        let missed = work.left_beside(&result.writes).filter(|_| state.target(machine).has_missed(ended));
        let left = work.with(&result.writes, RestoreOutcome::Unreached).chain(missed).filter(|(_, entry)| is_here(entry) && !is_superseded(entry));
        let left = left.filter_map(|(index, _)| Some((index, result.writes.get(&index)?.clone()))).collect::<BTreeMap<_, _>>();
        (!left.is_empty()).then_some((work, left))
    })
}

impl Claimed<'_> {
    pub(crate) async fn settle_restores(&self, machine: &Machine) -> Result<(), DeploymentError> {
        let (state, name) = (Context::state(self).await?, machine.id.name());
        if unsettled(&state, &state, name).next().is_none() {
            return Ok(());
        }
        let settling = self.beside([Address::from(Segment::Backup)], async |holding| {
            let settling = self.run.bounded(async || {
                let (recorded, state) = (holding.state(), self.claim.current().await?);
                for (work, left) in unsettled(&recorded, &state, name) {
                    work.settle_unreached(self, holding.claim, left).await?;
                }
                Ok::<_, DeploymentError>(())
            });
            match DeploymentError::contained(settling.await)? {
                Err(failure) if !self.run.is_interrupted() =>
                    Err(DeploymentError::waiting(format_args!("a restore ended without the data on it, which has to serve again first. If its server is gone, `apply` makes it again: {failure}"))),
                settled => settled,
            }
        });
        settling.await
    }
}

impl Restoration {
    async fn settle_unreached(&self, claimed: &Claimed<'_>, holding: &Claim, left: BTreeMap<usize, Write>) -> Result<(), DeploymentError> {
        let state = claimed.state();
        let placement = state.intent(claimed)?;
        let cutover = Cutover::new(*claimed, &state, &placement, self);
        let settling = async {
            let mut decided = cutover.decided(&left).await?;
            decided.retain(|index, _| left.contains_key(index));
            let unrelayed = cutover.disagreements(self.with(&decided, RestoreOutcome::Restored), RestoreOutcome::Restored).await?;
            cutover.serve(&decided, RestoreOutcome::Restored).await?;
            let is_awaited = |data: &Data| state.conditions.iter().any(|(machine, condition)| condition.awaiting.contains_key(data) && claimed.claim.writes(&Address::from(machine).operation()));
            let awaited = self.with(&decided, RestoreOutcome::Restored).map(|(_, entry)| &entry.data).filter(|data| is_awaited(data)).collect::<BTreeSet<_>>();
            if !awaited.is_empty() {
                claimed.settle_archives(cutover.archives().repository().await?, &awaited).await?;
            }
            let settled = |CompletedRestore { writes, unrelayed: known, withdrawn }| CompletedRestore {
                writes: writes.into_iter().filter(|(index, _)| !left.contains_key(index)).chain(decided.clone()).collect(),
                unrelayed: known.into_iter().chain(unrelayed.into_iter().map(|(database, _)| database)).collect(),
                withdrawn,
            };
            holding.record(&address(self.id), |record| record.revise_outputs::<Self>(settled)).await?;
            cutover.clear_former(&decided).await
        };
        claimed.run.settling(Box::pin(settling), cutover.finished()).await
    }
}
