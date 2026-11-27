use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use hmac_sha256::Hash;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Counts {
    labels: BTreeMap<String, Hold>,
    removing: BTreeSet<String>,
    free: Instant,
    due: Duration,
    idle: Duration,
}

impl Counts {
    // --- [HOLDS]

    #[must_use]
    pub const fn new(started: Instant, due: Duration, idle: Duration) -> Self { Self { labels: BTreeMap::new(), removing: BTreeSet::new(), free: started, due, idle } }

    #[must_use]
    pub fn held(mut self, label: &str) -> Self {
        let count = match self.labels.get(label) {
            Some(Hold::Open(count)) => count.saturating_add(1),
            Some(Hold::Closed(_)) | None => NonZero::<usize>::MIN,
        };
        self.labels.insert(label.to_owned(), Hold::Open(count));
        self
    }

    #[must_use]
    pub fn closed(mut self, label: &str, now: Instant) -> Self {
        if let Some(hold) = self.labels.get_mut(label)
            && let Hold::Open(count) = *hold
        {
            *hold = NonZero::new(count.get() - 1).map_or(Hold::Closed(now), Hold::Open);
        }
        self
    }

    // --- [REMOVALS]

    #[must_use]
    pub fn due(mut self, now: Instant) -> (Self, BTreeSet<String>) {
        let due = self.labels.extract_if(.., |label, hold| waits(&self.removing, self.due, (label, hold)).is_some_and(|at| at <= now));
        let due = due.map(|(label, _)| label).collect::<BTreeSet<_>>();
        self.removing.extend(due.iter().cloned());
        (self, due)
    }

    #[must_use]
    pub fn removing(&self, label: &str) -> bool { self.removing.contains(label) }

    #[must_use]
    pub fn removed(mut self, label: &str, now: Instant) -> Self {
        if self.removing.remove(label) {
            self.free = now;
        }
        self
    }

    // --- [WAITS]

    #[must_use]
    pub fn next(&self) -> Option<Instant> {
        let waiting = self.labels.iter().filter_map(|entry| waits(&self.removing, self.due, entry));
        self.quiet().or_else(|| waiting.min())
    }

    #[must_use]
    pub fn idle(&self, now: Instant) -> bool { self.quiet().is_some_and(|at| at <= now) }

    fn quiet(&self) -> Option<Instant> { (self.labels.is_empty() && self.removing.is_empty()).then(|| self.free + self.idle) }
}

#[derive(Debug)]
enum Hold {
    Open(NonZero<usize>),
    Closed(Instant),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn label(pid: u32, start: u64, group: u32) -> String { hex::encode(Hash::hash(format!("{pid}:{start}:{group}").as_bytes())) }

fn waits(removing: &BTreeSet<String>, due: Duration, (label, hold): (&String, &Hold)) -> Option<Instant> {
    match hold {
        Hold::Closed(at) if !removing.contains(label) => Some(*at + due),
        Hold::Closed(_) | Hold::Open(_) => None,
    }
}
