use core::{fmt, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::{Rename, Renames};
use zirbana::reference::{Address, Kind};
use zirbana::schedule::{Overlap, Schedule};
use zirbana_jobs::MissedTimes;
use zirbana_state::{Claim, Environment, Holder, Readers, Scope, Snapshot, StateFailure};

use super::{Registration, Skip, Status, WorkloadRun};
use crate::DeploymentError;
use crate::host::Host;
use crate::state::ClaimStore;

const DUE_BATCH: usize = 128;
const ACTIVE: &str = "active";
const HISTORY: &str = "history";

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
    pub run: WorkloadRun,
    pub attempt: Uuid,
    #[debug(skip)]
    pub configuration: Registration,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) enum Entry {
    Active(Timeline),
    Completed(WorkloadRun),
}

impl Rename for Active {
    fn renamed(self, renames: &Renames) -> Self { Self { run: self.run.renamed(renames), configuration: self.configuration.renamed(renames), ..self } }
}

impl Rename for Entry {
    fn renamed(self, renames: &Renames) -> Self {
        match self {
            Self::Completed(run) => Self::Completed(run.renamed(renames)),
            Self::Active(held) => Self::Active(Timeline { active: held.active.renamed(renames), removing: held.removing.renamed(renames), ..held }),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Timeline {
    cursor: Option<Timestamp>,
    occupied_until: Option<Timestamp>,
    pub active: BTreeMap<Uuid, Active>,
    pub removing: BTreeMap<Uuid, Active>,
}

impl Timeline {
    fn through(&self, registered: Timestamp) -> Timestamp { registered.max(self.cursor.unwrap_or(registered)) }

    pub(super) const fn retire(&mut self) {
        self.cursor = None;
        self.occupied_until = None;
    }

    pub(super) fn request(&mut self, id: Uuid, address: &Address, configuration: &Registration, now: Timestamp, due: Option<Timestamp>, missed: bool) -> WorkloadRun {
        let status = match configuration.schedule.as_ref().map(|rule| rule.overlap) {
            _ if missed => Status::Skipped { reason: Skip::Missed },
            Some(Overlap::Skip) if !self.active.is_empty() || due.is_some_and(|at| Some(at) < self.occupied_until) => Status::Skipped { reason: Skip::Overlap },
            _ => Status::Queued,
        };
        let run = WorkloadRun { id, workload: address.clone(), machine: configuration.machine.clone(), requested: now, due, status };
        if matches!(run.status, Status::Queued) {
            self.active.insert(id, Active { run: run.clone(), attempt: Uuid::new_v4(), configuration: configuration.clone() });
        }
        run
    }

    pub(super) fn due(&mut self, address: &Address, configuration: &Registration, now: Timestamp) -> Vec<WorkloadRun> {
        let Some(Schedule { cron, missed, .. }) = &configuration.schedule else {
            self.cursor = None;
            return Vec::new();
        };
        let through = self.through(configuration.registered);
        let slots = iter::successors(cron.following(through), |at| cron.following(*at)).take_while(|&at| at <= now).take(DUE_BATCH + 1).collect::<Vec<_>>();
        self.cursor = Some(slots.iter().take(DUE_BATCH).next_back().copied().unwrap_or(through));
        slots
            .iter()
            .take(DUE_BATCH)
            .enumerate()
            .map(|(index, &at)| {
                let missed = match missed {
                    MissedTimes::Newest => index + 1 < slots.len(),
                    MissedTimes::All => false,
                    MissedTimes::Skip => now.as_second().div_euclid(60) != at.as_second().div_euclid(60),
                };
                self.request(Uuid::now_v7(), address, configuration, now, Some(at), missed)
            })
            .collect()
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
        let mut active = self.active.remove(&id)?;
        if let Status::Exited { ended, .. } = status {
            self.occupied_until = self.occupied_until.max(Some(ended));
        }
        active.run.status = status;
        let run = active.run.clone();
        remove.then(|| self.removing.insert(id, active));
        Some(run)
    }

    const fn is_idle(&self) -> bool { self.active.is_empty() && self.removing.is_empty() }
}

pub(super) fn environment(store: &ClaimStore, name: &Name) -> Environment { store.environment(name).partition(zirbana::daemon::WORKLOADS) }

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
    let workloads = current.addresses().map(|key| key.workload.clone()).collect::<BTreeSet<_>>();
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

pub(super) async fn work<T>(
    environment: &Environment,
    host: &Host,
    address: &Address,
    action: impl AsyncFnOnce(&Claim<Key, Entry>, &Key, &Timeline) -> Result<T, DeploymentError>,
) -> Result<T, DeploymentError> {
    let key = Key { workload: address.clone(), run: None };
    let claim = environment.claim(Scope::write([key.to_string(), format!("{HISTORY}/{address}")]), &host.claimant("workload")).await?;
    let timeline = match claim.found().get(&key) {
        Some(Entry::Active(held)) => held,
        Some(Entry::Completed(_)) | None => &Timeline::default(),
    };
    let done = action(&claim, &key, timeline).await;
    DeploymentError::cleaned(done, claim.release().await.map_err(DeploymentError::from))
}

pub(super) async fn save(claim: &Claim<Key, Entry>, key: &Key, timeline: &Timeline, finished: Vec<WorkloadRun>) -> Result<(), StateFailure> {
    claim
        .update(|draft| {
            let needed = !timeline.is_idle() || timeline.cursor.is_some() || timeline.occupied_until.is_some();
            draft.set(key.clone(), needed.then(|| Entry::Active(timeline.clone())))?;
            finished.into_iter().try_for_each(|run| draft.set(Key { workload: key.workload.clone(), run: Some(run.id) }, Some(Entry::Completed(run))))
        })
        .await
}

pub(super) async fn ready(
    environment: &Environment,
    moves: &[Renames],
    registered: &BTreeMap<Address, Registration>,
    now: Timestamp,
    schedules: impl Fn(&Address) -> bool,
) -> Result<BTreeSet<Address>, StateFailure> {
    let held = read(environment, &Scope::default().reading([ACTIVE]), moves).await?;
    let pending = held.iter().filter_map(|(key, entry)| match entry {
        Entry::Active(timeline) if !timeline.is_idle() || timeline.cursor.is_some() && registered.get(&key.workload).is_none_or(|configuration| configuration.schedule.is_none()) =>
            Some(key.workload.clone()),
        Entry::Active(_) | Entry::Completed(_) => None,
    });
    let due = registered.iter().filter_map(|(address, configuration)| {
        let cron = &configuration.schedule.as_ref()?.cron;
        let key = Key { workload: address.clone(), run: None };
        let through = match held.get(&key) {
            Some(Entry::Active(timeline)) => timeline.through(configuration.registered),
            Some(Entry::Completed(_)) | None => configuration.registered,
        };
        (schedules(address) && cron.following(through).is_some_and(|at| at <= now)).then(|| address.clone())
    });
    Ok(pending.chain(due).collect())
}

pub(crate) async fn history(store: &ClaimStore, name: &Name, address: &Address, limit: NonZero<usize>) -> Result<Vec<WorkloadRun>, DeploymentError> {
    let moves = store.read(name).await?.journal;
    let scope = if moves.is_empty() { Scope::default().reading([format!("{ACTIVE}/{address}"), format!("{HISTORY}/{address}")]) } else { Scope::everything() };
    let held = read(&environment(store, name), &scope, &moves).await?;
    let (active, ended): (Vec<_>, Vec<_>) = held.iter().filter(|(key, _)| &key.workload == address).partition_map(|(_, entry)| match entry {
        Entry::Active(timeline) => itertools::Either::Left(timeline.active.values().map(|invocation| &invocation.run)),
        Entry::Completed(run) => itertools::Either::Right(run),
    });
    Ok(active.into_iter().flatten().chain(ended).k_largest_by_key(limit.get(), |run| chronology(run)).cloned().collect())
}

pub(crate) async fn pending<T: Ord>(store: &ClaimStore, name: &Name, select: impl Fn(&WorkloadRun, &BTreeSet<crate::rotation::Generation>) -> Option<T>) -> Result<BTreeSet<T>, StateFailure> {
    let held = environment(store, name).read::<Key, Entry>(&Scope::default().reading([ACTIVE])).await?;
    Ok(held
        .iter()
        .filter_map(|(_, entry)| match entry {
            Entry::Active(timeline) => Some(timeline.active.values()),
            Entry::Completed(_) => None,
        })
        .flatten()
        .filter_map(|active| select(&active.run, &active.configuration.credentials))
        .collect())
}

pub(crate) async fn running(store: &ClaimStore, name: &Name) -> Result<BTreeSet<Name>, StateFailure> {
    pending(store, name, |run, _| run.machine.clone().filter(|_| !matches!(run.status, Status::Queued))).await
}

pub(super) fn scope(owners: &BTreeSet<Address>) -> Scope { Scope::write(owners.iter().flat_map(|owner| [ACTIVE, HISTORY].map(|section| format!("{section}/{owner}")))) }

pub(super) fn previous(state: &Snapshot<Key, Entry>, address: &Address, id: Uuid) -> Option<WorkloadRun> {
    let entry = |run| state.get(&Key { workload: address.clone(), run });
    match entry(Some(id)).or_else(|| entry(None))? {
        Entry::Completed(run) => Some(run.clone()),
        Entry::Active(timeline) => timeline.active.get(&id).map(|active| active.run.clone()),
    }
}

pub(super) async fn find(environment: &Environment, address: &Address, id: Uuid) -> Result<Option<WorkloadRun>, StateFailure> {
    let scope = Scope::default().reading([None, Some(id)].map(|run| Key { workload: address.clone(), run }));
    let state = environment.read(&scope).await?;
    Ok(previous(&state, address, id))
}

fn chronology(run: &WorkloadRun) -> (Timestamp, Uuid) { (run.due.unwrap_or(run.requested), run.id) }
