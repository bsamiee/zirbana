use core::{fmt, ops::Range, slice};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::daemon::HostDuty;
use zirbana::reference::{Address, ComputeTarget, Kind, Renames, Renaming};
use zirbana_state::{Claim, Holder, Partition, Scope, Snapshot, StateFailure};

use super::renames::conflict;
use super::work::registration::Registration;
use super::work::{Infrastructure, Rewrite};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RUNS]

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Rewrite)]
#[serde(rename_all = "camelCase")]
pub struct WorkloadRun {
    pub id: Uuid,
    pub workload: Address,
    pub target: Option<ComputeTarget>,
    #[schemars(with = "String")]
    pub requested: Timestamp,
    #[schemars(with = "Option<String>")]
    pub due: Option<Timestamp>,
    pub status: Status,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Status {
    Queued,
    Starting {
        #[schemars(with = "String")]
        sent: Timestamp,
    },
    Running {
        #[schemars(with = "String")]
        began: Timestamp,
    },
    Stopping {
        #[schemars(with = "Option<String>")]
        began: Option<Timestamp>,
        reason: Stop,
    },
    Exited {
        #[schemars(with = "String")]
        ended: Timestamp,
        code: Option<u32>,
        signal: Option<i32>,
        timed_out: bool,
        output: Option<String>,
        reason: Option<String>,
    },
    Skipped {
        reason: Skip,
    },
    Unknown {
        reason: String,
        output: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[display(rename_all = "lowercase")]
#[serde(rename_all = "camelCase")]
pub enum Skip {
    Missed,
    Overlap,
    #[serde(untagged)]
    Withdrawn(Withdrawal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Stop {
    #[display("time limit")]
    Timeout,
    #[serde(untagged)]
    Withdrawn(Withdrawal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Withdrawal {
    #[display("removal")]
    Removed,
    #[display("data recovery")]
    Recovery,
}

impl Status {
    pub const fn is_pending(&self) -> bool { matches!(self, Self::Queued | Self::Starting { .. } | Self::Running { .. } | Self::Stopping { .. }) }

    pub(crate) const fn has_run(&self) -> bool { matches!(self, Self::Exited { .. } | Self::Unknown { .. }) }

    pub(crate) fn without_output(&self) -> Self {
        match self {
            Self::Exited { ended, code, signal, timed_out, reason, .. } => Self::Exited { ended: *ended, code: *code, signal: *signal, timed_out: *timed_out, output: None, reason: reason.clone() },
            Self::Unknown { reason, .. } => Self::Unknown { reason: reason.clone(), output: None },
            Self::Queued | Self::Starting { .. } | Self::Running { .. } | Self::Stopping { .. } | Self::Skipped { .. } => self.clone(),
        }
    }
}

impl WorkloadRun {
    pub(crate) fn chronology(&self) -> (Timestamp, Uuid) { (self.due.unwrap_or(self.requested), self.id) }
}

impl fmt::Display for WorkloadRun {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} {} at {}", self.workload, self.id, self.due.unwrap_or(self.requested))?;
        self.target.iter().try_for_each(|target| write!(out, " on {target}"))?;
        write!(out, " · ")?;
        let captured = match &self.status {
            Status::Queued => write!(out, "queued").map(|()| None),
            Status::Starting { sent } => write!(out, "awaiting confirmation of start at {sent}").map(|()| None),
            Status::Running { began } => write!(out, "running since {began}").map(|()| None),
            Status::Stopping { reason, .. } => write!(out, "stopping ({reason})").map(|()| None),
            Status::Skipped { reason } => write!(out, "skipped ({reason})").map(|()| None),
            Status::Unknown { reason, output } => write!(out, "outcome unknown ({reason})").map(|()| output.as_deref()),
            Status::Exited { ended, code, signal, timed_out, output, reason } => {
                write!(out, "ended at {ended}")?;
                code.iter().try_for_each(|code| write!(out, " · exit {code}"))?;
                signal.iter().try_for_each(|signal| write!(out, " · signal {signal}"))?;
                timed_out.then(|| write!(out, " · timed out")).transpose()?;
                reason.iter().try_for_each(|reason| write!(out, " · {reason}")).map(|()| output.as_deref())
            }
        }?;
        writeln!(out)?;
        captured.filter(|output| !output.is_empty()).map_or(Ok(()), |output| writeln!(out, "{}", output.strip_suffix('\n').unwrap_or(output)))
    }
}

// --- [TIMELINES]

#[derive(Debug, Clone, Serialize, Deserialize, Rewrite)]
pub(crate) struct Invocation {
    pub(crate) run: WorkloadRun,
    pub(crate) attempt: Uuid,
    pub(crate) container: Option<String>,
    pub(crate) registration: Registration,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Calendar {
    pub(crate) registered: Timestamp,
    pub(crate) through: Timestamp,
    pub(crate) occupied: Vec<Range<Timestamp>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, Rewrite)]
pub(crate) struct Timeline {
    pub(crate) calendar: Option<Calendar>,
    pub(crate) runs: BTreeMap<Uuid, Invocation>,
    #[serde(skip)]
    pub(crate) receipts: Vec<WorkloadRun>,
}

zirbana::Rewrite! { Infrastructure: Calendar, Status }

// --- [ENTRIES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct Key {
    pub(crate) workload: Address,
    pub(crate) run: Option<Uuid>,
}

impl fmt::Display for Key {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.run {
            Some(run) => write!(out, "{}/{}/{run}", Section::History, self.workload),
            None => write!(out, "{}/{}", Section::Active, self.workload),
        }
    }
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub(crate) enum Section {
    Active,
    History,
}

#[derive(Debug, Clone, Serialize, Deserialize, Rewrite)]
pub(crate) struct Receipt {
    #[serde(flatten)]
    pub(crate) run: WorkloadRun,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) batch: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Rewrite)]
pub(crate) enum Entry {
    Active(Timeline),
    Completed(Receipt),
    Archived(WorkloadRun),
}

impl Entry {
    pub(crate) const fn timeline(&self) -> Option<&Timeline> {
        match self {
            Self::Active(timeline) => Some(timeline),
            Self::Completed(_) | Self::Archived(_) => None,
        }
    }
}

// --- [LEDGER]

#[derive(Debug, Clone)]
pub(crate) struct Ledger(Partition);

impl Ledger {
    pub(crate) fn of(environment: &Partition) -> Self { Self(environment.child(HostDuty::Workloads.into_str())) }

    pub(crate) async fn is_initialized(&self) -> Result<bool, StateFailure> { Ok(self.0.location().await?.is_some()) }

    pub(crate) async fn read(&self, scope: &Scope, moves: &[Renames]) -> Result<Snapshot<Key, Entry>, StateFailure> {
        let stored = self.0.read(scope).await?;
        moves.iter().try_fold(stored, |held, renames| renames.apply(|renaming| renamed(&held, renames, renaming)).map_err(conflict)?.0)
    }

    pub(crate) async fn claim(&self, scope: Scope, holder: &Holder) -> Result<Claim<Key, Entry>, StateFailure> { self.0.claim(scope, holder).await }

    // --- [RENAMES]

    pub(super) async fn identities(&self, pending: Option<&Renames>, renames: &Renames) -> Result<(BTreeSet<Address>, BTreeMap<Address, Address>), StateFailure> {
        let current = self.read(&Scope::everything(), pending.map_or_default(slice::from_ref)).await?;
        let workloads = current.addresses().map(|key| &key.workload).dedup().cloned().collect::<BTreeSet<_>>();
        let (rewritten, moves) = renames
            .apply(|renaming| {
                workloads.iter().for_each(|workload| drop(renaming.current(workload)));
                renames.affects(&[Kind::Machine]).then(|| renamed(&current, renames, renaming)).transpose()
            })
            .map_err(conflict)?;
        rewritten.map(|_| (workloads, moves))
    }

    pub(super) async fn rename(&self, renames: &Renames, holder: &Holder, prepare: impl AsyncFnOnce() -> Result<(), StateFailure>) -> Result<(), StateFailure> {
        let claim = self.claim(Scope::everything(), holder).await?;
        let moving = claim.during(async |claim| {
            let (next, _) = renames.apply(|renaming| renamed(claim.found(), renames, renaming)).map_err(conflict)?;
            let next = next?;
            prepare().await?;
            claim.update(|draft| draft.replace(&next)).await
        });
        moving.await
    }

    // --- [PARTITIONS]

    pub(crate) async fn reset(&self, holder: &Holder) -> Result<(), StateFailure> {
        if !self.is_initialized().await? {
            return Ok(());
        }
        self.claim(Scope::everything(), holder).await?.reset().await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn renamed(journal: &Snapshot<Key, Entry>, renames: &Renames, renaming: &mut Renaming<'_>) -> Result<Snapshot<Key, Entry>, StateFailure> {
    let entry = |entry: &Entry| zirbana::reference::Rewrite::<Infrastructure>::rewritten(entry.clone(), renaming);
    journal.renamed(|key| Key { workload: renames.current(&key.workload), run: key.run }, entry)
}
