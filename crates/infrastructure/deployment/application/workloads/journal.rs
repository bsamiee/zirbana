use core::{fmt, iter, mem, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, Renames};
use zirbana::schedule::{Overlap, Schedule};
use zirbana_state::{Scope, Snapshot, StateFailure};

use crate::DeploymentError;
use crate::state::Claim;
use crate::state::invocations::{Calendar, Entry, Invocation, Key, Ledger, Receipt, Section, Skip, Status, Stop, Timeline, Withdrawal, WorkloadRun};
use crate::state::work::registration::Registration;

// --- [VALUES] --------------------------------------------------------------------------

const RETAINED_RUNS: usize = 128;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Runs<'held> {
    pub(super) claim: &'held zirbana_state::Claim<Key, Entry>,
    pub(super) root: Option<&'held Claim>,
    pub(super) workload: Address,
}

impl<'held> Runs<'held> {
    pub(super) fn all(claim: &'held zirbana_state::Claim<Key, Entry>) -> Vec<Self> {
        let scope = claim.scope();
        claim.state().iter().filter(|(key, entry)| entry.try_as_active_ref().is_some() && scope.writes(key)).map(|(key, _)| Self { claim, root: None, workload: key.workload.clone() }).collect()
    }

    pub(super) fn timeline(&self) -> Timeline { self.claim.state().get(&active(&self.workload)).and_then(Entry::try_as_active_ref).cloned().unwrap_or_default() }
    pub(super) fn find(&self, id: Uuid) -> Option<WorkloadRun> { recorded(&self.claim.state(), &self.workload, id) }

    pub(super) async fn admit(&self) -> Result<(), DeploymentError> {
        OptionFuture::from(self.root.map(Claim::require_current)).await.transpose()?;
        Ok(self.claim.require_current().await?)
    }

    pub(super) async fn revise<T>(&self, change: impl FnOnce(&mut Timeline) -> T) -> Result<T, DeploymentError> {
        self.admit().await?;
        let revising = self.claim.update(|entries| {
            let key = active(&self.workload);
            let mut timeline = entries.get(&key).and_then(Entry::try_as_active_ref).cloned().unwrap_or_default();
            let output = change(&mut timeline);
            retain(entries, &self.workload, mem::take(&mut timeline.receipts));
            let is_used = timeline.calendar.is_some() || !timeline.runs.is_empty();
            entries.set(key, is_used.then_some(Entry::Active(timeline)));
            output
        });
        Ok(revising.await?)
    }

    pub(super) async fn send(&self, id: Uuid) -> Result<(), DeploymentError> {
        self.revise(|timeline| timeline.record(id, Status::Starting { sent: Timestamp::now() })).await?;
        self.admit().await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [TRANSITIONS]

impl Invocation {
    pub(super) fn running(&self, since: Option<Timestamp>, limit: Option<Duration>) -> Status {
        let now = Timestamp::now();
        match self.run.status {
            Status::Stopping { began, reason } => Status::Stopping { began: since.or(began).or(Some(now)), reason },
            Status::Starting { sent: began } | Status::Running { began } => {
                let began = since.unwrap_or(began);
                let is_overdue = limit.is_some_and(|limit| now.duration_since(began) >= *limit.as_ref());
                if is_overdue { Status::Stopping { began: Some(began), reason: Stop::Timeout } } else { Status::Running { began } }
            }
            Status::Queued | Status::Exited { .. } | Status::Skipped { .. } | Status::Unknown { .. } => self.run.status.clone(),
        }
    }

    fn is_registered(&self, current: Option<&Registration>) -> bool { current.is_some_and(|current| self.run.due.is_none() || self.registration.registered == current.registered) }
}

impl Calendar {
    const fn new(registered: Timestamp) -> Self { Self { registered, through: registered, occupied: Vec::new() } }
}

impl Timeline {
    pub(super) fn pending(&self) -> impl Iterator<Item = &Invocation> { self.runs.values().filter(|invocation| invocation.run.status.is_pending()) }
    pub(super) fn queued(&self) -> impl Iterator<Item = &Invocation> { self.pending().filter(|invocation| matches!(invocation.run.status, Status::Queued)) }
    pub(super) fn on_hosts(&self) -> impl Iterator<Item = &Invocation> { self.runs.values().filter(|invocation| !matches!(invocation.run.status, Status::Queued)) }

    pub(super) fn dispatchable(&self) -> impl Iterator<Item = &Invocation> {
        let is_free = self.queued().count() == self.pending().count();
        let ordered = self.queued().sorted_unstable_by_key(|invocation| invocation.run.chronology()).enumerate();
        ordered.filter(move |(place, invocation)| invocation.registration.overlap() == Overlap::Allow || is_free && *place == 0).map(|(_, invocation)| invocation)
    }

    pub(super) fn needs_claim(&self, current: Option<&Registration>, waits: impl Fn(&Registration) -> bool) -> bool {
        let has_calendar = current.is_some_and(|registration| registration.schedule.is_some());
        let is_settled = |invocation: &Invocation| match invocation.run.status {
            Status::Queued => invocation.is_registered(current),
            Status::Starting { .. } | Status::Running { .. } => true,
            Status::Stopping { .. } | Status::Exited { .. } | Status::Skipped { .. } | Status::Unknown { .. } => false,
        };
        self.calendar.is_some() && !has_calendar || !self.runs.values().all(is_settled) || self.dispatchable().any(|invocation| !waits(&invocation.registration))
    }

    pub(super) fn is_due(&self, registration: &Registration, now: Timestamp) -> bool {
        registration.schedule.as_ref().and_then(|schedule| schedule.cron.following(self.calendar(registration).through)).is_some_and(|at| at <= now)
    }

    pub(super) fn schedule(&mut self, workload: &Address, registration: &Registration, now: Timestamp) {
        let Some(Schedule { cron, missed, .. }) = &registration.schedule else { return };
        let Calendar { registered, through, occupied } = self.calendar(registration);
        let run = |at, status| WorkloadRun { id: Uuid::now_v7(), workload: workload.clone(), target: registration.target.clone(), requested: now, due: Some(at), status };
        let due = cron.due(*missed, Some(through), now - SignedDuration::from_mins(1), now).take(RETAINED_RUNS).collect::<Vec<_>>();
        let passed = due.first().map_or_else(|| cron.newest(now), |first| cron.preceding(*first));
        let passed = iter::successors(passed, |at| cron.preceding(*at)).take_while(|at| *at > through).take(RETAINED_RUNS).collect::<Vec<_>>();
        let latest = due.last().or_else(|| passed.first()).copied().unwrap_or(through);
        self.receipts.extend(passed.into_iter().map(|at| run(at, Status::Skipped { reason: Skip::Missed })));
        due.into_iter().for_each(|at| drop(self.enqueue(registration, run(at, Status::Queued))));
        self.calendar = Some(Calendar { registered, through: latest, occupied: occupied.into_iter().filter(|interval| interval.end > latest).collect() });
    }

    pub(super) fn enqueue(&mut self, registration: &Registration, run: WorkloadRun) -> WorkloadRun {
        let is_occupied = |at: &Timestamp| self.calendar(registration).occupied.iter().any(|interval| interval.contains(at));
        if registration.overlap() == Overlap::Skip && (self.pending().next().is_some() || run.due.as_ref().is_some_and(is_occupied)) {
            let skipped = WorkloadRun { status: Status::Skipped { reason: Skip::Overlap }, ..run };
            self.receipts.push(skipped.clone());
            skipped
        } else {
            self.runs.insert(run.id, Invocation { run: run.clone(), attempt: Uuid::new_v4(), container: None, registration: registration.clone() });
            run
        }
    }

    pub(super) fn record(&mut self, id: Uuid, status: Status) {
        let Some(Invocation { run, registration, .. }) = self.runs.get_mut(&id) else { return };
        run.status = status;
        if run.status.is_pending() {
            return;
        }
        if let (Status::Exited { ended, .. }, Some(schedule)) = (&run.status, &registration.schedule) {
            let calendar = self.calendar.get_or_insert_with(|| Calendar::new(registration.registered));
            let interval = run.due.unwrap_or(run.requested)..*ended;
            let is_open = schedule.cron.preceding(*ended).is_some_and(|at| at > calendar.through && interval.contains(&at));
            calendar.occupied.extend((is_open && calendar.registered == registration.registered).then_some(interval));
        }
        self.receipts.push(run.clone());
        run.status = run.status.without_output();
    }

    pub(super) fn reconcile(&mut self, current: Option<&Registration>) {
        let is_obsolete = |invocation: &Invocation| matches!(invocation.run.status, Status::Queued) && !invocation.is_registered(current);
        self.transition(|invocation| is_obsolete(invocation).then_some(Status::Skipped { reason: Skip::Withdrawn(Withdrawal::Removed) }));
        self.calendar.take_if(|_| current.is_none_or(|registration| registration.schedule.is_none()));
    }

    pub(super) fn abandon(&mut self, is_lost: impl Fn(&Registration) -> bool) {
        let unknown = || Status::Unknown { reason: "the place it was sent to is no longer recorded".to_owned(), output: None };
        let lost = |run: &WorkloadRun| if run.status == Status::Queued { Status::Skipped { reason: Skip::Withdrawn(Withdrawal::Removed) } } else { unknown() };
        self.transition(|invocation| is_lost(&invocation.registration).then(|| lost(&invocation.run)));
        self.runs.retain(|_, invocation| !is_lost(&invocation.registration));
    }

    pub(super) fn withdraw(&mut self, withdrawal: Withdrawal) {
        self.transition(|invocation| match invocation.run.status {
            Status::Queued => Some(Status::Skipped { reason: Skip::Withdrawn(withdrawal) }),
            Status::Starting { .. } => Some(Status::Stopping { began: None, reason: Stop::Withdrawn(withdrawal) }),
            Status::Running { began } => Some(Status::Stopping { began: Some(began), reason: Stop::Withdrawn(withdrawal) }),
            Status::Stopping { .. } | Status::Exited { .. } | Status::Skipped { .. } | Status::Unknown { .. } => None,
        });
        self.calendar.take_if(|_| withdrawal == Withdrawal::Removed);
    }

    fn calendar(&self, registration: &Registration) -> Calendar {
        self.calendar.clone().filter(|calendar| calendar.registered == registration.registered).unwrap_or_else(|| Calendar::new(registration.registered))
    }

    fn transition(&mut self, next: impl Fn(&Invocation) -> Option<Status>) {
        let changed = self.pending().filter_map(|invocation| Some((invocation.run.id, next(invocation)?))).collect::<Vec<_>>();
        changed.into_iter().for_each(|(id, status)| self.record(id, status));
    }
}

// --- [SCOPES]

pub(super) fn scope<'owner>(owners: impl IntoIterator<Item = &'owner Address>) -> Scope { Scope::write(owners.into_iter().flat_map(sections)) }

fn sections(owner: &Address) -> [impl fmt::Display; 2] { [Section::Active, Section::History].map(|section| fmt::from_fn(move |out| write!(out, "{section}/{owner}"))) }
fn active(workload: &Address) -> Key { Key { workload: workload.clone(), run: None } }

// --- [RECEIPTS]

fn retain(held: &mut Snapshot<Key, Entry>, workload: &Address, finished: Vec<WorkloadRun>) {
    let key = |id: Uuid| Key { workload: workload.clone(), run: Some(id) };
    let next = receipts(held, workload).iter().filter_map(|receipt| receipt.batch).max().map_or(0, |batch| batch + 1);
    for run in finished {
        let batch = run.status.has_run().then_some(next);
        held.set(key(run.id), Some(Entry::Completed(Receipt { run, batch })));
    }
    let expired = {
        let receipts = receipts(held, workload);
        let newest = receipts.iter().k_largest_by_key(RETAINED_RUNS, |receipt| receipt.run.chronology());
        let executed = receipts.iter().filter_map(|receipt| Some((receipt.batch?, receipt.run.id))).k_largest(RETAINED_RUNS);
        let retained = newest.map(|receipt| receipt.run.id).chain(executed.map(|(_, id)| id)).collect::<BTreeSet<_>>();
        receipts.iter().map(|receipt| &receipt.run).filter(|run| !retained.contains(&run.id)).cloned().collect::<Vec<_>>()
    };
    for run in expired {
        let archived = run.due.is_none().then(|| Entry::Archived(WorkloadRun { status: run.status.without_output(), ..run.clone() }));
        held.set(key(run.id), archived);
    }
}

fn receipts<'held>(held: &'held Snapshot<Key, Entry>, workload: &Address) -> Vec<&'held Receipt> {
    let receipts = held.iter().filter_map(|(key, entry)| match entry {
        Entry::Completed(receipt) if key.workload == *workload => Some(receipt),
        Entry::Completed(_) | Entry::Active(_) | Entry::Archived(_) => None,
    });
    receipts.collect()
}

// --- [READS]

pub(super) async fn timelines(ledger: &Ledger, moves: &[Renames]) -> Result<BTreeMap<Address, Timeline>, StateFailure> {
    let held = ledger.read(&Scope::default().reading([Section::Active]), moves).await?;
    Ok(held.iter().filter_map(|(key, entry)| Some((key.workload.clone(), entry.try_as_active_ref()?.clone()))).collect())
}

pub(super) async fn history(ledger: &Ledger, moves: &[Renames], workload: &Address, limit: NonZero<usize>) -> Result<Vec<(WorkloadRun, Option<Invocation>)>, StateFailure> {
    let scope = match moves {
        [] => Scope::default().reading(sections(workload)),
        [_, ..] => Scope::everything(),
    };
    let held = ledger.read(&scope, moves).await?;
    let runs = held.iter().filter(|(key, _)| key.workload == *workload).flat_map(|(_, entry)| match entry {
        Entry::Active(timeline) => timeline.pending().map(|invocation| (&invocation.run, Some(invocation))).collect(),
        Entry::Completed(receipt) => vec![(&receipt.run, None)],
        Entry::Archived(_) => Vec::new(),
    });
    Ok(runs.k_largest_by_key(limit.get(), |(run, _)| run.chronology()).map(|(run, invocation)| (run.clone(), invocation.cloned())).collect())
}

pub(super) async fn find(ledger: &Ledger, workload: &Address, id: Uuid) -> Result<Option<WorkloadRun>, StateFailure> {
    let scope = Scope::default().reading([None, Some(id)].map(|run| Key { workload: workload.clone(), run }));
    Ok(recorded(&ledger.read(&scope, &[]).await?, workload, id))
}

fn recorded(journal: &Snapshot<Key, Entry>, workload: &Address, id: Uuid) -> Option<WorkloadRun> {
    let entry = |run| journal.get(&Key { workload: workload.clone(), run });
    match entry(Some(id)).or_else(|| entry(None))? {
        Entry::Archived(run) | Entry::Completed(Receipt { run, .. }) => Some(run.clone()),
        Entry::Active(timeline) => timeline.runs.get(&id).map(|invocation| invocation.run.clone()),
    }
}
