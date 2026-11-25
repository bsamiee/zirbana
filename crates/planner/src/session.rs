//! The session process's label of a caller, and its connections counted per label (decisions 246 and 247).
//!
//! The counts say when a label's objects are removed, when a hold waits on a removal, when the process next wakes, and when it exits (decisions
//! 436 to 439).

use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use sha2::{Digest as _, Sha256};

/// Connections the session process holds per label, and the labels whose removal runs.
///
/// Each instant is one of the monotonic clock (decision 438).
#[derive(Debug)]
pub struct Counts {
    labels: BTreeMap<String, Hold>,
    /// Labels whose removal `due` started, until it ends.
    removing: BTreeSet<String>,
    /// Its start, or the end of its last removal.
    free: Instant,
}

/// What the session process holds of one label.
#[derive(Debug)]
enum Hold {
    /// Connections open under it.
    Open(NonZero<usize>),
    /// Its last connection closed at this instant.
    Closed(Instant),
}

/// The SHA-256 in lowercase hex of `<pid>:<start>:<pgid>`, a test runner's process id, its start in whole seconds since the epoch, and the
/// process group of `attach` (decisions 246 and 534).
#[must_use]
pub fn label(pid: u32, start: u64, group: u32) -> String { hex::encode(Sha256::digest(format!("{pid}:{start}:{group}"))) }

impl Counts {
    /// The counts of a process that started at an instant and holds no label.
    #[must_use]
    pub const fn new(started: Instant) -> Self { Self { labels: BTreeMap::new(), removing: BTreeSet::new(), free: started } }

    /// A connection holds a label, which raises its count at once, its removal running or not, and ends any wait for its removal (decision 437).
    #[must_use]
    pub fn held(mut self, label: &str) -> Self {
        let count = match self.labels.get(label) {
            Some(Hold::Open(count)) => count.saturating_add(1),
            Some(Hold::Closed(_)) | None => NonZero::<usize>::MIN,
        };
        self.labels.insert(label.to_owned(), Hold::Open(count));
        self
    }

    /// A connection of a label closed at an instant, which lowers its count, and the last close starts the wait for its removal. A label with no
    /// open connection is left as it is.
    #[must_use]
    pub fn closed(mut self, label: &str, now: Instant) -> Self {
        if let Some(hold) = self.labels.get_mut(label)
            && let Hold::Open(count) = *hold
        {
            *hold = NonZero::new(count.get() - 1).map_or(Hold::Closed(now), Hold::Open);
        }
        self
    }

    /// Each label whose last connection closed 10 seconds or more before an instant and whose removal does not run, which `serve` removes, each
    /// removing until `removed`, so a label falls due once (decisions 247 and 436).
    #[must_use]
    pub fn due(mut self, now: Instant) -> (Self, BTreeSet<String>) {
        let due = self.labels.extract_if(.., |label, hold| waits(&self.removing, (label, hold)).is_some_and(|at| at <= now));
        let due = due.map(|(label, _)| label).collect::<BTreeSet<_>>();
        self.removing.extend(due.iter().cloned());
        (self, due)
    }

    /// Whether the removal `due` started for a label runs, so `serve` answers a hold of it only when that removal ends (decision 437).
    #[must_use]
    pub fn removing(&self, label: &str) -> bool { self.removing.contains(label) }

    /// The removal `due` started for a label ended at an instant, which leaves the label as connections since have left it.
    #[must_use]
    pub fn removed(mut self, label: &str, now: Instant) -> Self {
        if self.removing.remove(label) {
            self.free = now;
        }
        self
    }

    /// The earliest instant at which a label falls due or the process falls idle, or none while every label is held or removing (decision 439).
    #[must_use]
    pub fn next(&self) -> Option<Instant> { self.quiet().or_else(|| self.labels.iter().filter_map(|entry| waits(&self.removing, entry)).min()) }

    /// Whether the process has held no label and run no removal for 60 seconds or more by an instant, counted from its start or from the end of
    /// its last removal (decision 247).
    #[must_use]
    pub fn idle(&self, now: Instant) -> bool { self.quiet().is_some_and(|at| at <= now) }

    /// The instant the process falls idle, while it holds no label and runs no removal (decision 247).
    fn quiet(&self) -> Option<Instant> { (self.labels.is_empty() && self.removing.is_empty()).then(|| self.free + Duration::from_mins(1)) }
}

/// The instant a label falls due: 10 seconds after its last connection closed, while no removal of it runs (decisions 247 and 436).
fn waits(removing: &BTreeSet<String>, (label, hold): (&String, &Hold)) -> Option<Instant> {
    match hold {
        Hold::Closed(at) if !removing.contains(label) => Some(*at + Duration::from_secs(10)),
        Hold::Closed(_) | Hold::Open(_) => None,
    }
}
