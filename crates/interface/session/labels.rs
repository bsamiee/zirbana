use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use hmac_sha256::Hash;
use zirbana_document::Label;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
enum Hold {
    Open(NonZero<usize>),
    Closed(Instant),
}

#[derive(Debug)]
pub struct Counts {
    labels: BTreeMap<Label, Hold>,
    removing: BTreeSet<Label>,
    free: Instant,
    due: Duration,
    idle: Duration,
}

impl Counts {
    // --- [HOLDS]

    #[must_use]
    pub const fn new(started: Instant, due: Duration, idle: Duration) -> Self { Self { labels: BTreeMap::new(), removing: BTreeSet::new(), free: started, due, idle } }

    #[must_use]
    pub fn held(mut self, label: &Label) -> Self {
        let count = match self.labels.get(label) {
            Some(Hold::Open(count)) => count.saturating_add(1),
            Some(Hold::Closed(_)) | None => NonZero::<usize>::MIN,
        };
        self.labels.insert(label.clone(), Hold::Open(count));
        self
    }

    #[must_use]
    pub fn closed(mut self, label: &Label, now: Instant) -> Self {
        self.labels.get_mut(label).into_iter().for_each(|hold| {
            *hold = match *hold {
                Hold::Open(count) => NonZero::new(count.get() - 1).map_or(Hold::Closed(now), Hold::Open),
                Hold::Closed(at) => Hold::Closed(at),
            };
        });
        self
    }

    // --- [REMOVALS]

    #[must_use]
    pub fn due(mut self, now: Instant) -> (Self, BTreeSet<Label>) {
        let due = self.labels.extract_if(.., |label, hold| waits(&self.removing, self.due, (label, hold)).is_some_and(|at| at <= now));
        let due = due.map(|(label, _)| label).collect::<BTreeSet<_>>();
        self.removing.extend(due.iter().cloned());
        (self, due)
    }

    #[must_use]
    pub fn removing(&self, label: &Label) -> bool { self.removing.contains(label) }

    #[must_use]
    pub fn removed(mut self, label: &Label, now: Instant) -> Self {
        let free = if self.removing.remove(label) { now } else { self.free };
        Self { free, ..self }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn label(pid: u32, start: u64, group: u32, namespace: Option<u64>) -> Label {
    let caller = match namespace {
        Some(inode) => format!("{pid}:{start}:{group}:{inode}"),
        None => format!("{pid}:{start}:{group}"),
    };
    let digest = hex::encode(Hash::hash(caller.as_bytes()));
    #[expect(clippy::expect_used, reason = "The hex text of a 32-byte digest holds 64 characters")]
    Label::try_new(digest).expect("a digest's hex text")
}

fn waits(removing: &BTreeSet<Label>, due: Duration, (label, hold): (&Label, &Hold)) -> Option<Instant> {
    match hold {
        Hold::Closed(at) if !removing.contains(label) => Some(*at + due),
        Hold::Closed(_) | Hold::Open(_) => None,
    }
}
