use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};

use super::{Archive, BaseBackup, Interval, Segment};
use crate::replication::{Lsn, Position};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RECOVERY]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "RecoveryTarget"))]
#[serde(rename_all = "camelCase")]
pub enum Target {
    #[display("the newest instant")]
    Newest,
    #[display("{at}")]
    Instant {
        #[cfg_attr(feature = "schema", schemars(with = "String"))]
        at: Timestamp,
        timeline: Option<u32>,
    },
    #[display("position {_0}")]
    Position(#[cfg_attr(feature = "schema", schemars(with = "String"))] Position),
}

impl Target {
    pub fn resolve(self, archive: &Archive) -> Result<Recovery, Unrecoverable> {
        let leading = archive.intervals().filter_map(|interval| Some((self.recovery(&interval)?, interval)));
        let mut candidates = match self {
            Self::Newest => Vec::from_iter(leading.max_by_key(|(_, interval)| interval.is_current)),
            Self::Instant { .. } | Self::Position(_) => leading.collect(),
        };
        let is_one_line = candidates.iter().map(|(_, interval)| (interval.system, interval.followed)).all_equal();
        match candidates.pop_if(|_| is_one_line) {
            Some((recovery, _)) => Ok(recovery),
            None => {
                let ambiguous = NEVec::try_from_vec(candidates.into_iter().map(|(_, interval)| interval).collect()).map(|intervals| Unrecoverable::Ambiguous { target: self, intervals });
                let outside = || NEVec::try_from_vec(archive.intervals().collect()).map(|intervals| Unrecoverable::Outside { target: self, intervals });
                Err(ambiguous.or_else(outside).unwrap_or(Unrecoverable::Empty))
            }
        }
    }

    fn recovery(self, interval: &Interval) -> Option<Recovery> {
        let mut newest_first = interval.backups.iter().rev();
        let (backup, until) = match self {
            Self::Newest => (newest_first.next()?, interval.until),
            Self::Instant { at, timeline } => {
                let is_held = (interval.from..=interval.until).contains(&at) && timeline.is_none_or(|timeline| timeline == interval.timeline);
                (newest_first.find(|backup| is_held && backup.completed <= at)?, at)
            }
            Self::Position(Position { system, timeline, lsn }) => {
                let is_in_last_segment = interval.followed == timeline && Segment::number_of(lsn) == Segment::number_of(interval.end);
                let is_held = (system, timeline) == (interval.system, interval.timeline) && interval.start <= lsn && (lsn <= interval.end || is_in_last_segment);
                let backup = newest_first.find(|backup| is_held && backup.position.lsn <= lsn)?;
                (backup, backup.completed)
            }
        };
        Some(Recovery { target: self, timeline: interval.followed, reaches: interval.end, until, backup: backup.clone() })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "ServerRecovery"))]
pub struct Recovery {
    target: Target,
    timeline: u32,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    reaches: Lsn,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    until: Timestamp,
    backup: BaseBackup,
}

impl Recovery {
    pub const fn target(&self) -> Target { self.target }
    pub const fn backup(&self) -> &BaseBackup { &self.backup }
    pub const fn timeline(&self) -> u32 { self.timeline }
    pub const fn reaches(&self) -> Lsn { self.reaches }
    pub const fn until(&self) -> Timestamp { self.until }
    pub const fn replayed_bytes(&self) -> u64 { self.reaches.bytes_since(self.backup.position.lsn) }

    pub fn stop(&self) -> Option<[(&'static str, String); 2]> {
        match self.target {
            Target::Newest => None,
            Target::Instant { at, .. } => Some([("recovery_target_time", at.strftime("%Y-%m-%d %H:%M:%S%.6f+00").to_string()), ("recovery_target_inclusive", "on".to_owned())]),
            Target::Position(Position { lsn, .. }) => Some([("recovery_target_lsn", lsn.to_string()), ("recovery_target_inclusive", "off".to_owned())]),
        }
    }

    pub fn restore_options(&self, excluded: &[u32]) -> Vec<String> {
        let own = [format!("--set={}", self.backup.label), "--type=default".to_owned(), format!("--target-timeline={}", self.timeline), "--delta".to_owned()];
        own.into_iter().chain(excluded.iter().map(|database| format!("--db-exclude={database}"))).collect()
    }
}

// --- [REFUSALS]

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unrecoverable {
    #[error("the archive holds no base backup from which WAL leads anywhere")]
    Empty,
    #[error("the archive does not lead to {target}. It holds {}", intervals.iter().format(", and "))]
    Outside { target: Target, intervals: NEVec<Interval> },
    #[error("the archive leads to {target} on more than one timeline. Name one of {}", intervals.iter().format(", or "))]
    Ambiguous { target: Target, intervals: NEVec<Interval> },
}
