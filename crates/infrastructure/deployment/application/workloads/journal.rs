use core::{fmt, mem, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::Itertools;
use uuid::Uuid;
use zirbana::reference::{Address, Renames};
use zirbana_state::{Scope, Snapshot, StateFailure};

use super::timeline::RETAINED_RUNS;
use crate::DeploymentError;
use crate::state::Claim;
use crate::state::invocations::{Entry, Invocation, Key, Ledger, Receipt, Section, Timeline, WorkloadRun};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Runs<'held> {
    pub(super) claim: &'held zirbana_state::Claim<Key, Entry>,
    pub(super) root: Option<&'held Claim>,
    pub(super) workload: Address,
}

impl<'held> Runs<'held> {
    pub(super) fn all(claim: &'held zirbana_state::Claim<Key, Entry>) -> Vec<Self> {
        claim.state().iter().filter(|(_, entry)| entry.timeline().is_some()).map(|(key, _)| Self { claim, root: None, workload: key.workload.clone() }).collect()
    }

    pub(super) fn timeline(&self) -> Timeline { self.claim.state().get(&active(&self.workload)).and_then(Entry::timeline).cloned().unwrap_or_default() }

    pub(super) fn find(&self, id: Uuid) -> Option<WorkloadRun> { recorded(&self.claim.state(), &self.workload, id) }

    pub(super) async fn admit(&self) -> Result<(), DeploymentError> {
        OptionFuture::from(self.root.map(Claim::require_current)).await.transpose()?;
        Ok(self.claim.require_current().await?)
    }

    pub(super) async fn revise<T>(&self, change: impl FnOnce(&mut Timeline) -> T) -> Result<T, DeploymentError> {
        self.admit().await?;
        let revising = self.claim.update(|entries| {
            let key = active(&self.workload);
            let mut timeline = entries.get(&key).and_then(Entry::timeline).cloned().unwrap_or_default();
            let output = change(&mut timeline);
            retain(entries, &self.workload, mem::take(&mut timeline.receipts));
            let is_used = timeline.calendar.is_some() || !timeline.runs.is_empty();
            entries.set(key, is_used.then_some(Entry::Active(timeline)));
            output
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

fn receipts<'held>(held: &'held Snapshot<Key, Entry>, workload: &Address) -> Vec<&'held Receipt> {
    let receipts = held.iter().filter_map(|(key, entry)| match entry {
        Entry::Completed(receipt) if key.workload == *workload => Some(receipt),
        Entry::Completed(_) | Entry::Active(_) | Entry::Archived(_) => None,
    });
    receipts.collect()
}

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
