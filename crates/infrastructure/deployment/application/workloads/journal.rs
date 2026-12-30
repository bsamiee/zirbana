use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::Itertools;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Renames};
use zirbana_state::records::Draft;
use zirbana_state::{Holder, Scope, Snapshot, StateFailure};

use super::timeline::RETAINED_RUNS;
use crate::DeploymentError;
use crate::state::invocations::{Entry, Invocation, Key, Ledger, Receipt, Section, Timeline, WorkloadRun};
use crate::state::work::workloads::Generation;
use crate::state::{Claim, ClaimStore};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Journal<'root> {
    claim: zirbana_state::Claim<Key, Entry>,
    root: Option<&'root Claim>,
}

impl<'root> Journal<'root> {
    pub(super) async fn open(ledger: &Ledger, scope: Scope, holder: &Holder, root: Option<&'root Claim>) -> Result<Self, StateFailure> { Ok(Self { claim: ledger.claim(scope, holder).await?, root }) }

    pub(super) const fn runs(&self, workload: Address) -> Runs<'_> { Runs { journal: self, workload } }

    pub(super) fn workloads(&self) -> Vec<Runs<'_>> { self.claim.found().iter().filter(|(_, entry)| entry.timeline().is_some()).map(|(key, _)| self.runs(key.workload.clone())).collect() }

    pub(super) async fn admit(&self) -> Result<(), DeploymentError> {
        OptionFuture::from(self.root.map(Claim::require_current)).await.transpose()?;
        Ok(self.claim.require_current().await?)
    }

    pub(super) async fn close<T>(self, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> { DeploymentError::cleaned(result, self.claim.release().await.map_err(DeploymentError::from)) }
}

pub(super) struct Runs<'journal> {
    journal: &'journal Journal<'journal>,
    pub(super) workload: Address,
}

impl Runs<'_> {
    pub(super) fn timeline(&self) -> Timeline { self.journal.claim.state().get(&active(&self.workload)).and_then(Entry::timeline).cloned().unwrap_or_default() }

    pub(super) fn find(&self, id: Uuid) -> Option<WorkloadRun> { recorded(&self.journal.claim.state(), &self.workload, id) }

    pub(super) async fn admit(&self) -> Result<(), DeploymentError> { self.journal.admit().await }

    pub(super) async fn revise<T>(&self, change: impl FnOnce(&mut Timeline) -> T) -> Result<T, DeploymentError> {
        self.admit().await?;
        let revising = self.journal.claim.update(|draft| {
            let key = active(&self.workload);
            let mut timeline = draft.get(&key).and_then(Entry::timeline).cloned().unwrap_or_default();
            let output = change(&mut timeline);
            retain(draft, &self.workload, timeline.take_receipts())?;
            draft.set(key, timeline.is_used().then_some(Entry::Active(timeline)))?;
            Ok::<_, StateFailure>(output)
        });
        Ok(revising.await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SCOPES]

pub(super) fn scope<'owner>(owners: impl IntoIterator<Item = &'owner Address>) -> Scope { Scope::write(owners.into_iter().flat_map(sections)) }

fn sections(owner: &Address) -> [impl fmt::Display; 2] { [Section::Active, Section::History].map(|section| fmt::from_fn(move |out| write!(out, "{section}/{owner}"))) }

fn active(workload: &Address) -> Key { Key { workload: workload.clone(), run: None } }

// --- [RECEIPTS]

impl Receipt {
    fn execution(&self) -> Option<(u64, Uuid)> { self.batch.map(|batch| (batch, self.run.id)) }

    fn archived(&self) -> Option<Entry> { self.run.due.is_none().then(|| Entry::Archived(WorkloadRun { status: self.run.status.without_output(), ..self.run.clone() })) }
}

fn retain(draft: &mut Draft<'_, Key, Entry>, workload: &Address, finished: Vec<WorkloadRun>) -> Result<(), StateFailure> {
    if finished.is_empty() {
        return Ok(());
    }
    let prior = Snapshot::clone(draft);
    let recorded = prior.iter().filter_map(|(key, entry)| match entry {
        Entry::Completed(receipt) if key.workload == *workload => Some(receipt),
        Entry::Completed(_) | Entry::Active(_) | Entry::Archived(_) => None,
    });
    let recorded = recorded.collect::<Vec<_>>();
    let batch = recorded.iter().filter_map(|receipt| receipt.batch).max().unwrap_or_default().checked_add(1);
    let batch = batch.ok_or_else(|| StateFailure::conflict(&active(workload), "has exhausted its execution sequence"))?;
    let received = |run: WorkloadRun| {
        let batch = run.status.has_run().then_some(batch);
        Receipt { run, batch }
    };
    let added = finished.into_iter().map(received).collect::<Vec<_>>();
    let receipts = || recorded.iter().copied().chain(&added);
    let oldest = receipts().map(|receipt| receipt.run.chronology()).k_largest(RETAINED_RUNS).next_back();
    let oldest_execution = receipts().filter_map(Receipt::execution).k_largest(RETAINED_RUNS).next_back();
    let is_expired = |receipt: &Receipt| Some(receipt.run.chronology()) < oldest && receipt.execution().is_none_or(|execution| Some(execution) < oldest_execution);
    let expired = recorded.iter().copied().filter(|receipt| is_expired(receipt)).map(|receipt| (receipt.run.id, receipt.archived()));
    let entries = added.into_iter().map(|receipt| (receipt.run.id, if is_expired(&receipt) { receipt.archived() } else { Some(Entry::Completed(receipt)) }));
    expired.chain(entries).try_for_each(|(id, entry)| draft.set(Key { workload: workload.clone(), run: Some(id) }, entry))
}

fn recorded(journal: &Snapshot<Key, Entry>, workload: &Address, id: Uuid) -> Option<WorkloadRun> {
    let entry = |run| journal.get(&Key { workload: workload.clone(), run });
    match entry(Some(id)).or_else(|| entry(None))? {
        Entry::Archived(run) | Entry::Completed(Receipt { run, .. }) => Some(run.clone()),
        Entry::Active(timeline) => timeline.runs.get(&id).map(|invocation| invocation.run.clone()),
    }
}

// --- [READS]

pub(super) async fn timelines(ledger: &Ledger, moves: &[Renames]) -> Result<BTreeMap<Address, Timeline>, StateFailure> {
    let held = ledger.read(&Scope::default().reading([Section::Active]), moves).await?;
    Ok(held.iter().filter_map(|(key, entry)| Some((key.workload.clone(), entry.timeline()?.clone()))).collect())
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

pub(crate) async fn pending<T: Ord>(store: &ClaimStore, environment: &Name, select: impl Fn(&WorkloadRun, &BTreeSet<Generation>) -> Option<T>) -> Result<BTreeSet<T>, StateFailure> {
    let timelines = timelines(&Ledger::of(&store.environment(environment)), &[]).await?;
    Ok(timelines.values().flat_map(Timeline::pending).filter_map(|invocation| select(&invocation.run, &invocation.registration.credentials)).collect())
}
