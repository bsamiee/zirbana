use core::{iter, ops::Bound};
use std::collections::BTreeMap;

use itertools::chain;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::{LastPosition, Lsn, MemberName, Position};
use crate::statistics::{Sample, WalReceiverStatus};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Member {
    pub time: Timestamp,
    pub name: Option<MemberName> = None,
    pub position: Position,
    pub ancestors: BTreeMap<u32, Lsn> = BTreeMap::new(),
    pub successors: BTreeMap<u32, Lsn> = BTreeMap::new(),
    pub limits: BTreeMap<String, u64> = BTreeMap::new(),
    pub is_held: bool = false,
    pub role: Role,
}

impl Member {
    pub fn end_of(&self, timeline: u32) -> Option<Lsn> { (timeline == self.position.timeline).then_some(self.position.lsn).or_else(|| self.ancestors.get(&timeline).copied()) }

    pub fn is_settled(&self, timeline: u32) -> bool {
        match &self.role {
            Role::Writer { .. } => true,
            Role::Standby(Standby { receiver, received, replayed, awaits_wal, .. }) => {
                let is_receiving = match receiver {
                    Some(WalReceiverStatus::Streaming | WalReceiverStatus::Stopping | WalReceiverStatus::Unknown) => true,
                    Some(WalReceiverStatus::Starting | WalReceiverStatus::Connecting | WalReceiverStatus::Waiting | WalReceiverStatus::Restarting | WalReceiverStatus::Stopped) | None => false,
                };
                let is_received = self.position.timeline == timeline && self.successors.is_empty() && received.is_some_and(|received| received >= *replayed);
                !is_receiving && (*awaits_wal || is_received)
            }
        }
    }

    pub(super) fn beginnings(&self) -> impl Iterator<Item = Position> {
        let own = (self.position.timeline, self.ancestors.last_key_value().map_or(Lsn(0), |(_, &fork)| fork));
        let ancestors = iter::zip(self.ancestors.keys().copied().skip(1), self.ancestors.values().copied());
        let successors = self.successors.iter().map(|(&timeline, &fork)| (timeline, fork));
        chain!(ancestors, [own], successors).map(move |(timeline, lsn)| Position { timeline, lsn, ..self.position })
    }

    pub(super) fn fork_of(&self, parent: u32) -> Option<Lsn> { self.ancestors.last_key_value().filter(|(timeline, _)| **timeline == parent).map(|(_, &fork)| fork) }

    pub(super) fn fork(&self, from: u32, to: u32) -> Option<Lsn> {
        let own = self.position.timeline;
        let is_known = to == own || self.ancestors.contains_key(&to) || self.successors.contains_key(&to);
        let later = || self.successors.range((Bound::Excluded(from), Bound::Unbounded)).next().filter(|_| from == own || self.successors.contains_key(&from)).map(|(_, &fork)| fork);
        is_known.then(|| self.ancestors.get(&from).copied().or_else(later)).flatten()
    }
}

impl Sample for Member {
    const QUERY: &'static str = include_str!("members.sql");
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Writer { slots: BTreeMap<String, Option<Lsn>>, archived: Option<Lsn> },
    Standby(Standby),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Standby {
    pub receiver: Option<WalReceiverStatus> = None,
    pub received: Option<Lsn> = None,
    pub replayed: Lsn,
    pub awaits_wal: bool,
    pub is_paused: bool = false,
    pub writer: Option<WriterPosition> = None,
    pub saved: Option<LastPosition> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct WriterPosition {
    pub lsn: Lsn,
    pub time: Timestamp,
}
