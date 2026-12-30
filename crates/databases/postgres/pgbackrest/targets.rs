use core::ops::RangeInclusive;

use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use serde_json::Deserializer;

use super::{Archive, BaseBackup, Interval, Segment};
use crate::errors::PostgresError;
use crate::replication::{Lsn, Position};

// --- [TYPES] ---------------------------------------------------------------------------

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
        let leading = archive.intervals().filter_map(|interval| Some((self.base(&interval)?, interval)));
        let candidates = match self {
            Self::Newest => Vec::from_iter(leading.max_by_key(|(_, interval)| interval.is_current)),
            Self::Instant { .. } | Self::Position(_) => leading.collect(),
        };
        let is_one_line = candidates.iter().map(|(_, interval)| (interval.system, interval.followed)).all_equal();
        match candidates.last().filter(|_| is_one_line) {
            Some((backup, interval)) => Ok(Recovery { target: self, timeline: interval.followed, reaches: *interval.positions.end(), backup: (*backup).clone() }),
            None => {
                let ambiguous = NEVec::try_from_vec(candidates.iter().map(|(_, interval)| interval.into()).collect()).map(|windows| Unrecoverable::Ambiguous { target: self, windows });
                let outside = || NEVec::try_from_vec(archive.intervals().map(|interval| (&interval).into()).collect()).map(|windows| Unrecoverable::Outside { target: self, windows });
                Err(ambiguous.or_else(outside).unwrap_or(Unrecoverable::Empty))
            }
        }
    }

    fn base<'archive>(self, interval: &Interval<'archive>) -> Option<&'archive BaseBackup> {
        let mut newest_first = interval.backups.iter().copied().rev();
        match self {
            Self::Newest => newest_first.next(),
            Self::Instant { at, timeline } => {
                let is_held = interval.instants.contains(&at) && timeline.is_none_or(|timeline| timeline == interval.timeline);
                is_held.then(|| newest_first.find(|backup| backup.completed <= at))?
            }
            Self::Position(Position { system, timeline, lsn }) => {
                let is_held = (system, timeline) == (interval.system, interval.timeline) && interval.holds(lsn);
                is_held.then(|| newest_first.find(|backup| backup.position.lsn <= lsn))?
            }
        }
    }
}

impl Interval<'_> {
    fn holds(&self, position: Lsn) -> bool {
        let is_in_last_segment = self.followed == self.timeline && Segment::number_of(position) == Segment::number_of(*self.positions.end());
        self.positions.contains(&position) || is_in_last_segment && *self.positions.start() <= position
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "ServerRecovery"))]
pub struct Recovery {
    target: Target,
    timeline: u32,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    reaches: Lsn,
    backup: BaseBackup,
}

impl Recovery {
    #[must_use]
    pub const fn target(&self) -> Target { self.target }

    #[must_use]
    pub const fn backup(&self) -> &BaseBackup { &self.backup }

    #[must_use]
    pub const fn timeline(&self) -> u32 { self.timeline }

    #[must_use]
    pub const fn reaches(&self) -> Lsn { self.reaches }

    #[must_use]
    pub const fn replayed_bytes(&self) -> u64 { self.reaches.bytes_since(self.backup.position.lsn) }

    #[must_use]
    pub fn stop(&self) -> Option<[(&'static str, String); 2]> {
        match self.target {
            Target::Newest => None,
            Target::Instant { at, .. } => Some([("recovery_target_time", at.strftime("%Y-%m-%d %H:%M:%S%.6f+00").to_string()), ("recovery_target_inclusive", "on".to_owned())]),
            Target::Position(Position { lsn, .. }) => Some([("recovery_target_lsn", lsn.to_string()), ("recovery_target_inclusive", "off".to_owned())]),
        }
    }

    #[must_use]
    pub fn restore_options(&self, excluded: &[u32]) -> Vec<String> {
        let own = [format!("--set={}", self.backup.label), "--type=default".to_owned(), format!("--target-timeline={}", self.timeline), "--delta".to_owned()];
        own.into_iter().chain(excluded.iter().map(|database| format!("--db-exclude={database}"))).collect()
    }

    pub fn databases_beside(&self, description: &[u8], database: Option<&str>) -> Result<Vec<u32>, PostgresError> {
        #[derive(Deserialize)]
        struct Described {
            backup: [Contents; 1],
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "kebab-case")]
        struct Contents {
            database_ref: Vec<Named>,
            tablespace: Option<Vec<Named>>,
        }
        #[derive(Deserialize)]
        struct Named {
            name: String,
            oid: u32,
        }
        const FIRST_USER_OID: u32 = 16384;
        let [Described { backup: [Contents { database_ref, tablespace }] }] = PostgresError::decode("pgbackrest info", Deserializer::from_slice(description))?;
        let elsewhere = tablespace.into_iter().flatten().map(|tablespace| format!("holds tablespace `{}`, whose folder the running server uses", tablespace.name));
        PostgresError::unless(format_args!("base backup {}", self.backup.label), elsewhere)?;
        let others = database_ref.into_iter().filter(|other| other.oid >= FIRST_USER_OID && database.is_some_and(|database| database != other.name));
        Ok(others.map(|other| other.oid).collect())
    }
}

// --- [REFUSALS]

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unrecoverable {
    #[error("the archive holds no base backup from which WAL leads anywhere")]
    Empty,
    #[error("the archive does not lead to {target}. It holds {}", windows.iter().format(", and "))]
    Outside { target: Target, windows: NEVec<Window> },
    #[error("the archive leads to {target} on more than one timeline. Name one of {}", windows.iter().format(", or "))]
    Ambiguous { target: Target, windows: NEVec<Window> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display("timeline {timeline} of cluster {system} from {} through {}", instants.start(), instants.end())]
pub struct Window {
    pub system: u64,
    pub timeline: u32,
    pub instants: RangeInclusive<Timestamp>,
}

impl From<&Interval<'_>> for Window {
    fn from(interval: &Interval<'_>) -> Self { Self { system: interval.system, timeline: interval.timeline, instants: interval.instants.clone() } }
}
