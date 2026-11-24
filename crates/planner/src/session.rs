//! The session process's label of a caller, and its connections counted per label, which say when a label's objects are removed and when the
//! process exits (decisions 246 and 247).

use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};
use sha2::{Digest as _, Sha256};

/// Connections the session process holds per label, and the instant since which it may have held none and run no removal.
#[derive(Debug)]
pub struct Counts {
    labels: BTreeMap<String, Hold>,
    /// Its start, or the end of its last removal.
    free: Timestamp,
}

/// What the session process holds of one label.
#[derive(Debug)]
enum Hold {
    /// Connections open under it.
    Open(NonZero<usize>),
    /// Its last connection closed at this instant, and the removal of its objects has not ended.
    Closed(Timestamp),
}

/// The SHA-256 in lowercase hex of `<pid>:<start>`, a test runner's process id and its start in whole seconds since the epoch (decision 246).
#[must_use]
pub fn label(pid: u32, start: u64) -> String { hex::encode(Sha256::digest(format!("{pid}:{start}"))) }

impl Counts {
    /// The counts of a process that started at an instant and holds no label.
    #[must_use]
    pub const fn new(started: Timestamp) -> Self { Self { labels: BTreeMap::new(), free: started } }

    /// A connection holds a label, which raises its count and ends any wait for its removal.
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
    pub fn closed(mut self, label: &str, now: Timestamp) -> Self {
        if let Some(hold) = self.labels.get_mut(label)
            && let Hold::Open(count) = *hold
        {
            *hold = NonZero::new(count.get() - 1).map_or(Hold::Closed(now), Hold::Open);
        }
        self
    }

    /// The removal of a label's objects ended at an instant, which ends the wait of a label whose connections are all closed.
    #[must_use]
    pub fn removed(mut self, label: &str, now: Timestamp) -> Self {
        if let Some(Hold::Closed(_)) = self.labels.get(label) {
            self.labels.remove(label);
        }
        Self { free: now, ..self }
    }

    /// Each label whose last connection closed 10 seconds or more before an instant, with no removal ended since (decision 247).
    #[must_use]
    pub fn due(&self, now: Timestamp) -> BTreeSet<String> {
        self.labels.iter().filter(|(_, hold)| matches!(hold, Hold::Closed(at) if now.duration_since(*at) >= SignedDuration::from_secs(10))).map(|(label, _)| label.clone()).collect()
    }

    /// Whether the process has held no label and run no removal for 60 seconds or more by an instant, counted from its start or from the end of
    /// its last removal (decision 247).
    #[must_use]
    pub fn idle(&self, now: Timestamp) -> bool { self.labels.is_empty() && now.duration_since(self.free) >= SignedDuration::from_secs(60) }
}
