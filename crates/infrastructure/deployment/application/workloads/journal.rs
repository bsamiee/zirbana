use core::{fmt, iter, num::NonZero, ops::Range};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::{Either, Itertools};
use jiff::{SignedDuration, Timestamp};
use oci_spec::image::Digest;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::{Rename, Renames};
use zirbana::reference::{Address, Kind, LOCAL};
use zirbana::schedule::{Overlap, Schedule};
use zirbana_docker::Project;
use zirbana_jobs::{Cron, MissedTimes};
use zirbana_state::{Claim, Environment, Holder, Readers, Scope, Snapshot, StateFailure};

use super::{Registration, Skip, Status, WorkloadRun, registrations};
use crate::DeploymentError;
use crate::host::Host;
use crate::host::paths::EngineHome;
use crate::state::ClaimStore;

// --- [VALUES] --------------------------------------------------------------------------

const ACTIVE: &str = "active";
const DUE_BATCH: usize = 128;
const HISTORY: &str = "history";
const RETAINED_RUNS: usize = 128;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [INVOCATIONS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) struct Key {
    pub(super) workload: Address,
    run: Option<Uuid>,
}

impl fmt::Display for Key {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.run {
            Some(run) => write!(out, "{HISTORY}/{}/{run}", self.workload),
            None => write!(out, "{ACTIVE}/{}", self.workload),
        }
    }
}

#[derive(Clone, Serialize, Deserialize, derive_more::Debug)]
pub(super) struct Active {
    pub(super) run: WorkloadRun,
    pub(super) attempt: Uuid,
    pub(super) container: Option<String>,
    #[debug(skip)]
    pub(super) configuration: Registration,
}

impl Rename for Active {
    fn renamed(self, renames: &Renames) -> Self { Self { run: self.run.renamed(renames), configuration: self.configuration.renamed(renames), ..self } }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Receipt {
    #[serde(flatten)]
    run: WorkloadRun,
    #[serde(skip_serializing_if = "Option::is_none")]
    batch: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) enum Entry {
    Active(Timeline),
    Completed(Receipt),
    Archived(WorkloadRun),
}

impl Rename for Entry {
    fn renamed(self, renames: &Renames) -> Self {
        match self {
            Self::Completed(receipt) => Self::Completed(Receipt { run: receipt.run.renamed(renames), ..receipt }),
            Self::Archived(run) => Self::Archived(run.renamed(renames)),
            Self::Active(held) => Self::Active(Timeline { active: held.active.renamed(renames), removing: held.removing.renamed(renames), ..held }),
        }
    }
}

// --- [SCHEDULING]

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Timeline {
    cursor: Option<Timestamp>,
    occupied: Vec<(Timestamp, Range<Timestamp>)>,
    pub(super) active: BTreeMap<Uuid, Active>,
    pub(super) removing: BTreeMap<Uuid, Active>,
}

impl Timeline {
    fn through(&self, registered: Timestamp) -> Timestamp { registered.max(self.cursor.unwrap_or(registered)) }

    pub(super) fn retire(&mut self) {
        self.cursor = None;
        self.occupied.clear();
    }

    pub(super) fn request(&mut self, id: Uuid, address: &Address, configuration: &Registration, now: Timestamp) -> WorkloadRun {
        self.enqueue(configuration, WorkloadRun { id, workload: address.clone(), machine: configuration.machine.clone(), requested: now, due: None, status: Status::Queued })
    }

    fn enqueue(&mut self, configuration: &Registration, run: WorkloadRun) -> WorkloadRun {
        match configuration.schedule.as_ref().map(|rule| rule.overlap) {
            Some(Overlap::Skip)
                if !self.active.is_empty() || run.due.is_some_and(|at| self.occupied.iter().any(|(registered, interval)| *registered == configuration.registered && interval.contains(&at))) =>
                WorkloadRun { status: Status::Skipped { reason: Skip::Overlap }, ..run },
            Some(Overlap::Skip | Overlap::Allow | Overlap::Queue) | None => {
                self.active.insert(run.id, Active { run: run.clone(), attempt: Uuid::new_v4(), container: None, configuration: configuration.clone() });
                run
            }
        }
    }

    pub(super) fn due(&mut self, address: &Address, configuration: &Registration, now: Timestamp) -> Vec<WorkloadRun> {
        let Some(Schedule { cron, missed, .. }) = &configuration.schedule else {
            self.retire();
            return Vec::new();
        };
        let through = self.through(configuration.registered);
        let scheduled = |at, status| WorkloadRun { id: Uuid::now_v7(), workload: address.clone(), machine: configuration.machine.clone(), requested: now, due: Some(at), status };
        let runs: Vec<_> = match missed {
            MissedTimes::All => iter::successors(cron.following(through), |at| cron.following(*at))
                .take_while(|&at| at <= now)
                .take(DUE_BATCH)
                .map(|at| self.enqueue(configuration, scheduled(at, Status::Queued)))
                .collect(),
            MissedTimes::Newest | MissedTimes::Skip => {
                let mut times = iter::successors(cron.newest(now), |at| before(cron, *at)).take_while(|&at| at > through).peekable();
                let current =
                    times.next_if(|&at| *missed == MissedTimes::Newest || now.duration_since(at) < SignedDuration::from_mins(1)).map(|at| self.enqueue(configuration, scheduled(at, Status::Queued)));
                let remaining = RETAINED_RUNS - usize::from(current.as_ref().is_some_and(|run| !run.pending()));
                current.into_iter().chain(times.take(remaining).map(|at| scheduled(at, Status::Skipped { reason: Skip::Missed }))).collect()
            }
        };
        self.cursor = runs.iter().filter_map(|run| run.due).max().or(self.cursor);
        let processed = self.through(configuration.registered);
        self.occupied.retain(|(registered, interval)| *registered == configuration.registered && interval.end > processed);
        runs
    }

    pub(super) fn dispatchable(&self) -> impl Iterator<Item = Uuid> + use<> {
        let active = self.active.values().any(|held| !matches!(held.run.status, Status::Queued));
        self.active
            .values()
            .filter(|held| matches!(held.run.status, Status::Queued))
            .map(|held| (chronology(&held.run), held.configuration.schedule.as_ref().is_none_or(|rule| rule.overlap == Overlap::Allow)))
            .sorted_unstable_by_key(|(order, _)| *order)
            .enumerate()
            .filter_map(move |(index, ((_, id), overlap))| (overlap || index == 0 && !active).then_some(id))
    }

    pub(super) fn complete(&mut self, id: Uuid, status: Status, remove: bool) -> Option<WorkloadRun> {
        let Active { run, attempt, container, configuration } = self.active.remove(&id)?;
        let overlap = match (&configuration.schedule, &status) {
            (Some(Schedule { cron, .. }), Status::Exited { ended, .. }) => {
                let occupied = run.due.unwrap_or(run.requested)..*ended;
                let through = self.through(configuration.registered);
                before(cron, *ended).filter(|at| *at > through && occupied.contains(at)).map(|_| (configuration.registered, occupied))
            }
            _ => None,
        };
        self.occupied.extend(overlap);
        let run = WorkloadRun { status, ..run };
        remove.then(|| self.removing.insert(id, Active { run: without_output(&run), attempt, container, configuration }));
        Some(run)
    }

    const fn is_idle(&self) -> bool { self.active.is_empty() && self.removing.is_empty() }

    fn is_running(&self, current: Option<&Registration>) -> bool {
        let is_registered = |held: &Active| current.is_some_and(|current| held.run.due.is_none() || held.configuration.registered == current.registered);
        let is_settled = self.active.values().all(|held| !matches!(held.run.status, Status::Queued) || is_registered(held));
        !self.active.is_empty() && self.removing.is_empty() && is_settled && self.dispatchable().next().is_none()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INVOCATIONS]

fn before(cron: &Cron, at: Timestamp) -> Option<Timestamp> { cron.newest(at.checked_sub(SignedDuration::from_nanos(1)).ok()?) }

fn chronology(run: &WorkloadRun) -> (Timestamp, Uuid) { (run.due.unwrap_or(run.requested), run.id) }

const fn is_execution(run: &WorkloadRun) -> bool { matches!(run.status, Status::Exited { .. } | Status::Unknown { .. }) }

fn without_output(run: &WorkloadRun) -> WorkloadRun {
    let status = match &run.status {
        Status::Exited { ended, code, signal, timed_out, reason, .. } => Status::Exited { ended: *ended, code: *code, signal: *signal, timed_out: *timed_out, reason: reason.clone(), output: None },
        Status::Unknown { reason, .. } => Status::Unknown { reason: reason.clone(), output: None },
        Status::Queued | Status::Starting { .. } | Status::Running { .. } | Status::Skipped { .. } => run.status.clone(),
    };
    WorkloadRun { workload: run.workload.clone(), machine: run.machine.clone(), status, ..*run }
}

// --- [PARTITIONS]

pub(super) fn partition(store: &ClaimStore, name: &Name) -> Environment { store.environment(name).partition(zirbana::daemon::WORKLOADS) }

pub(crate) async fn reset(environment: &Environment, holder: &Holder) -> Result<(), StateFailure> {
    let ledger = environment.partition(zirbana::daemon::WORKLOADS);
    OptionFuture::from(ledger.is_initialized().await?.then_some(async { ledger.claim::<Key, Entry>(Scope::everything(), holder).await?.reset().await })).await.transpose().map(drop)
}

pub(crate) async fn share(environment: &Environment, readers: &Readers, holder: &Holder) -> Result<(), StateFailure> {
    let ledger = environment.partition(zirbana::daemon::WORKLOADS);
    OptionFuture::from(ledger.is_initialized().await?.then(|| ledger.share::<Key, Entry>(readers, holder))).await.transpose().map(drop)
}

pub(crate) async fn transfer(from: &Environment, to: &Environment, holder: &Holder) -> Result<(), StateFailure> {
    let [source, target] = [from, to].map(|held| held.partition(zirbana::daemon::WORKLOADS));
    OptionFuture::from(source.is_initialized().await?.then(|| source.transfer::<Key, Entry>(&target, holder))).await.transpose().map(drop)
}

fn renamed(held: &Snapshot<Key, Entry>, renames: &Renames) -> Result<Snapshot<Key, Entry>, StateFailure> {
    held.renamed(|key| Key { workload: renames.current(&key.workload), run: key.run }, |entry| Ok(entry.clone().renamed(renames)))
}

async fn read(environment: &Environment, scope: &Scope, moves: &[Renames]) -> Result<Snapshot<Key, Entry>, StateFailure> {
    let stored = environment.read(scope).await?;
    moves.iter().try_fold(stored, |held, renames| renamed(&held, renames))
}

pub(crate) async fn identities(environment: &Environment, pending: Option<&Renames>, renames: &Renames) -> Result<(BTreeSet<Address>, BTreeMap<Address, Address>), StateFailure> {
    let ledger = environment.partition(zirbana::daemon::WORKLOADS);
    let current = read(&ledger, &Scope::everything(), pending.map_or_default(core::slice::from_ref)).await?;
    let workloads = current.addresses().map(|key| &key.workload).dedup().cloned().collect::<BTreeSet<_>>();
    let ((), moves) = renames.apply(|renames| {
        renames.affects(&[Kind::Machine]).then_some(&current).map_or_else(
            || {
                workloads.iter().for_each(|owner| drop(renames.current(owner)));
                Ok(())
            },
            |journal| renamed(journal, renames).map(drop),
        )
    })?;
    Ok((workloads, moves))
}

pub(crate) async fn rename(environment: &Environment, renames: &Renames, holder: &Holder, prepare: impl AsyncFnOnce() -> Result<(), StateFailure>) -> Result<(), StateFailure> {
    let ledger = environment.partition(zirbana::daemon::WORKLOADS);
    let held = ledger.claim::<Key, Entry>(Scope::everything(), holder).await?;
    let moved = async {
        let next = renamed(held.found(), renames)?;
        prepare().await?;
        held.update(|state| state.replace(&next)).await
    }
    .await;
    moved.and(held.release().await)
}

// --- [WRITES]

fn sections(owner: &Address) -> [impl fmt::Display; 2] { [ACTIVE, HISTORY].map(|section| fmt::from_fn(move |out| write!(out, "{section}/{owner}"))) }

pub(super) fn scope(owners: &BTreeSet<Address>) -> Scope { Scope::write(owners.iter().flat_map(sections)) }

pub(super) async fn work<T>(
    environment: &Environment,
    host: &Host,
    address: &Address,
    action: impl AsyncFnOnce(&Claim<Key, Entry>, &Key, &Timeline) -> Result<T, DeploymentError>,
) -> Result<T, DeploymentError> {
    let key = Key { workload: address.clone(), run: None };
    let claim = environment.claim(Scope::write(sections(address)), &host.claimant("workload")).await?;
    let timeline = match claim.found().get(&key) {
        Some(Entry::Active(held)) => held,
        Some(Entry::Archived(_) | Entry::Completed(_)) | None => &Timeline::default(),
    };
    let done = action(&claim, &key, timeline).await;
    DeploymentError::cleaned(done, claim.release().await.map_err(DeploymentError::from))
}

pub(super) async fn save(claim: &Claim<Key, Entry>, key: &Key, timeline: &Timeline, finished: Vec<WorkloadRun>) -> Result<(), StateFailure> {
    claim
        .update(|draft| {
            let needed = !timeline.is_idle() || timeline.cursor.is_some() || !timeline.occupied.is_empty();
            draft.set(key.clone(), needed.then(|| Entry::Active(timeline.clone())))?;
            let [_, ..] = finished.as_slice() else { return Ok(()) };
            let prior = Snapshot::clone(draft);
            let execution_order = |run: &WorkloadRun, batch| is_execution(run).then_some((batch, run.id));
            let recorded = prior
                .iter()
                .filter_map(|(stored, entry)| match entry {
                    Entry::Completed(Receipt { run, batch }) if stored.workload == key.workload => Some((run, execution_order(run, batch.unwrap_or_default()))),
                    Entry::Active(_) | Entry::Archived(_) | Entry::Completed(_) => None,
                })
                .collect::<Vec<_>>();
            let batch = recorded
                .iter()
                .filter_map(|(_, order)| order.map(|(batch, _)| batch))
                .max()
                .unwrap_or_default()
                .checked_add(u64::from(finished.iter().any(is_execution)))
                .ok_or_else(|| StateFailure::conflict(key, "has exhausted its execution sequence"))?;
            let receipts = recorded.iter().copied().chain(finished.iter().map(|run| (run, execution_order(run, batch))));
            let history = receipts.clone().map(|(run, _)| chronology(run)).k_largest(RETAINED_RUNS).next_back();
            let executions = receipts.filter_map(|(_, order)| order).k_largest(RETAINED_RUNS).next_back();
            let expired = |run: &WorkloadRun, order: Option<(u64, Uuid)>| Some(chronology(run)) < history && order.is_none_or(|rank| Some(rank) < executions);
            let archive = |run: &WorkloadRun| run.due.is_none().then(|| Entry::Archived(without_output(run)));
            let removed = recorded.into_iter().filter(|&(run, order)| expired(run, order)).map(|(run, _)| (run.id, archive(run)));
            let added = finished.into_iter().filter_map(|run| {
                let id = run.id;
                let entry = match execution_order(&run, batch) {
                    rank if expired(&run, rank) => archive(&run)?,
                    rank => Entry::Completed(Receipt { run, batch: rank.map(|(sequence, _)| sequence) }),
                };
                Some((id, Some(entry)))
            });
            removed.chain(added).try_for_each(|(id, receipt)| draft.set(Key { workload: key.workload.clone(), run: Some(id) }, receipt))
        })
        .await
}

// --- [READS]

pub(super) async fn active(environment: &Environment) -> Result<Vec<Active>, StateFailure> {
    let held = read(environment, &Scope::default().reading([ACTIVE]), &[]).await?;
    let active = held.iter().filter_map(|(_, entry)| if let Entry::Active(timeline) = entry { Some(timeline.active.values().cloned()) } else { None });
    Ok(active.flatten().collect())
}

pub(super) async fn ready(
    environment: &Environment,
    moves: &[Renames],
    registered: &BTreeMap<Address, Registration>,
    now: Timestamp,
    schedules: impl Fn(&Address) -> bool,
) -> Result<(BTreeSet<Address>, BTreeMap<Address, Timeline>), StateFailure> {
    let held = read(environment, &Scope::default().reading([ACTIVE]), moves).await?;
    let pending = held.iter().filter_map(|(key, entry)| match entry {
        Entry::Active(timeline) if !timeline.is_idle() || registered.get(&key.workload).is_none_or(|configuration| configuration.schedule.is_none()) => Some((&key.workload, timeline)),
        Entry::Active(_) | Entry::Archived(_) | Entry::Completed(_) => None,
    });
    let (running, waiting): (BTreeMap<_, _>, Vec<_>) =
        pending.partition_map(|(address, timeline)| if timeline.is_running(registered.get(address)) { Either::Left((address.clone(), timeline.clone())) } else { Either::Right(address.clone()) });
    let due = registered.iter().filter_map(|(address, configuration)| {
        let cron = &configuration.schedule.as_ref()?.cron;
        let key = Key { workload: address.clone(), run: None };
        let through = match held.get(&key) {
            Some(Entry::Active(timeline)) => timeline.through(configuration.registered),
            Some(Entry::Archived(_) | Entry::Completed(_)) | None => configuration.registered,
        };
        (schedules(address) && cron.following(through).is_some_and(|at| at <= now)).then(|| address.clone())
    });
    let ready = waiting.into_iter().chain(due).collect::<BTreeSet<_>>();
    let running = running.into_iter().filter(|(address, _)| !ready.contains(address)).collect();
    Ok((ready, running))
}

pub(super) async fn history(environment: &Environment, moves: &[Renames], address: &Address, limit: NonZero<usize>) -> Result<Vec<(WorkloadRun, Option<(Uuid, String)>)>, DeploymentError> {
    let scope = match moves {
        [] => Scope::default().reading(sections(address)),
        [_, ..] => Scope::everything(),
    };
    let held = environment.read::<Key, Entry>(&scope).await?;
    let selected = |key: &Key| match moves {
        [] => &key.workload == address,
        [first, rest @ ..] => rest.iter().fold(first.current(&key.workload), Rename::renamed) == *address,
    };
    let runs = held.iter().filter_map(|(key, entry)| match entry {
        Entry::Active(timeline) if selected(key) => Some(Either::Left(timeline.active.values().map(|active| (&active.run, active.container.as_ref().map(|id| (active.attempt, id)))))),
        Entry::Completed(receipt) if selected(key) => Some(Either::Right(iter::once((&receipt.run, None)))),
        Entry::Active(_) | Entry::Archived(_) | Entry::Completed(_) => None,
    });
    Ok(runs
        .flatten()
        .k_largest_by_key(limit.get(), |(run, _)| chronology(run))
        .map(|(run, container)| (moves.iter().fold(run.clone(), Rename::renamed), container.map(|(attempt, id)| (attempt, id.clone()))))
        .collect())
}

pub(crate) async fn pending<T: Ord>(store: &ClaimStore, name: &Name, select: impl Fn(&WorkloadRun, &BTreeSet<crate::rotation::Generation>) -> Option<T>) -> Result<BTreeSet<T>, StateFailure> {
    let held = partition(store, name).read::<Key, Entry>(&Scope::default().reading([ACTIVE])).await?;
    Ok(held
        .iter()
        .filter_map(|(_, entry)| match entry {
            Entry::Active(timeline) => Some(timeline.active.values()),
            Entry::Archived(_) | Entry::Completed(_) => None,
        })
        .flatten()
        .filter_map(|active| select(&active.run, active.configuration.credentials.as_ref()))
        .collect())
}

pub(crate) async fn revisions(home: EngineHome<'_>, project: &Project) -> Result<Vec<Digest>, DeploymentError> {
    let (store, name) = (ClaimStore::checkout(home, &project.name), literal!(Name, LOCAL));
    let (state, runs) = (store.read(&name).await?, partition(&store, &name).read::<Key, Entry>(&Scope::default().reading([ACTIVE])).await?);
    let queued = runs.iter().filter_map(|(_, entry)| match entry {
        Entry::Active(timeline) => Some(timeline.active.values().map(|active| &active.configuration)),
        Entry::Archived(_) | Entry::Completed(_) => None,
    });
    let registered = registrations(&state, false)?;
    Ok(registered.values().chain(queued.flatten()).filter_map(Registration::revision).cloned().collect())
}

pub(crate) async fn running(store: &ClaimStore, name: &Name) -> Result<BTreeSet<Name>, StateFailure> {
    pending(store, name, |run, _| run.machine.clone().filter(|_| !matches!(run.status, Status::Queued))).await
}

pub(super) fn previous(state: &Snapshot<Key, Entry>, address: &Address, id: Uuid) -> Option<WorkloadRun> {
    let entry = |run| state.get(&Key { workload: address.clone(), run });
    match entry(Some(id)).or_else(|| entry(None))? {
        Entry::Archived(run) | Entry::Completed(Receipt { run, .. }) => Some(run.clone()),
        Entry::Active(timeline) => timeline.active.get(&id).or_else(|| timeline.removing.get(&id)).map(|active| active.run.clone()),
    }
}

pub(super) async fn find(environment: &Environment, address: &Address, id: Uuid) -> Result<Option<WorkloadRun>, StateFailure> {
    let scope = Scope::default().reading([None, Some(id)].map(|run| Key { workload: address.clone(), run }));
    let state = environment.read(&scope).await?;
    Ok(previous(&state, address, id))
}
