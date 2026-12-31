use core::{ops::RangeInclusive, str::FromStr};
use std::collections::BTreeMap;

use itertools::chain;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use super::Policy;
use crate::replication::{Lsn, Position};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONTENTS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Archive {
    pub clusters: Vec<Cluster>,
    pub writer: Option<Writer>,
}

impl Archive {
    pub(super) fn with_writer(&self) -> impl Iterator<Item = (&Cluster, Option<Writer>)> {
        let own = self.writer.and_then(|writer| self.clusters.iter().rposition(|cluster| cluster.system == writer.system));
        self.clusters.iter().enumerate().map(move |(index, cluster)| (cluster, self.writer.filter(|_| own == Some(index))))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cluster {
    pub id: String,
    pub system: u64,
    pub version: String,
    pub timelines: BTreeMap<u32, Timeline>,
    pub backups: Vec<BaseBackup>,
}

impl Cluster {
    pub(super) fn segments(&self, timeline: u32, segment: u64) -> Option<&RangeInclusive<u64>> { self.timelines.get(&timeline)?.wal.iter().find(|range| range.contains(&segment)) }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timeline {
    pub forks: Option<BTreeMap<u32, Lsn>>,
    pub began: Option<Timestamp>,
    pub wal: Vec<RangeInclusive<u64>>,
    pub through: BTreeMap<Lsn, Timestamp>,
}

impl Timeline {
    pub(super) fn fork(&self) -> Option<(u32, Lsn)> { self.forks.as_ref()?.last_key_value().map(|(&parent, &fork)| (parent, fork)) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Writer {
    pub system: u64,
    pub timeline: u32,
    pub archived: Option<Segment>,
    pub archived_through: Option<Timestamp>,
}

impl Writer {
    fn missing_in(&self, cluster: &Cluster) -> Option<Segment> {
        let end = cluster.timelines.get(&self.timeline).and_then(|timeline| timeline.wal.last()).map(|wal| *wal.end());
        self.archived.filter(|segment| segment.timeline == self.timeline && Some(segment.number) > end)
    }

    pub(super) fn reaches(&self, cluster: &Cluster) -> Option<Timestamp> { self.archived_through.filter(|_| self.missing_in(cluster).is_none()) }
}

// --- [SEGMENTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr, derive_more::Display)]
#[display("{timeline:08X}{:08X}{:08X}", number / Self::PER_DIRECTORY, number % Self::PER_DIRECTORY)]
pub struct Segment {
    pub timeline: u32,
    pub number: u64,
}

impl Segment {
    const BYTES: u64 = 16 << 20;

    pub(super) const PER_DIRECTORY: u64 = (1 << 32) / Self::BYTES;

    pub const fn number_of(position: Lsn) -> u64 { position.0 / Self::BYTES }

    pub const fn start(self) -> Lsn { Lsn(self.number * Self::BYTES) }

    pub const fn end(self) -> Lsn { Self { number: self.number + 1, ..self }.start() }

    pub(super) fn first_in(directory: &str) -> Option<Self> { format!("{directory}{:08}", 0).parse().ok() }

    pub(super) fn directory(self) -> String { format!("{:.16}", self.to_string()) }
}

impl FromStr for Segment {
    type Err = InvalidSegment;

    fn from_str(name: &str) -> Result<Self, InvalidSegment> {
        let is_name = name.len() == 24 && name.bytes().all(|digit| digit.is_ascii_hexdigit());
        let digits = is_name.then(|| u128::from_str_radix(name, 16).ok()).flatten().map(u128::to_be_bytes);
        let segment = digits.map(|[_, _, _, _, timeline @ .., l0, l1, l2, l3, s0, s1, s2, s3]: [u8; 16]| {
            let [log, segment] = [[l0, l1, l2, l3], [s0, s1, s2, s3]].map(u32::from_be_bytes).map(u64::from);
            Self { timeline: u32::from_be_bytes(timeline), number: log * Self::PER_DIRECTORY + segment }
        });
        segment.ok_or_else(|| InvalidSegment(name.to_owned()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` names no segment of the WAL")]
pub struct InvalidSegment(String);

// --- [BASE_BACKUPS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct BaseBackup {
    pub label: String,
    pub kind: BackupKind,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub position: Position,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub first: Segment,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub last: Segment,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub started: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub completed: Timestamp,
    pub bytes: u64,
    pub stored_bytes: u64,
    pub image: Option<String>,
    pub settings: BTreeMap<String, String>,
    pub is_damaged: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum BackupKind {
    Full,
    #[serde(alias = "diff")]
    Differential,
    #[serde(alias = "incr")]
    Incremental,
}

// --- [PROBLEMS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Problem<'archive> {
    #[display("The server archives nothing, as `archive_mode` is off there. It turns on once the server starts with the settings of its archive")]
    SwitchedOff,
    #[display("No usable WAL between {after} and {before}, so nothing can be replayed across it")]
    Gap { after: Segment, before: Segment },
    #[display("The server counts {_0} as archived, and the archive does not hold it. Compare the store and path of both")]
    Elsewhere(Segment),
    #[display("Timeline {timeline} has no history file, so no base backup of an earlier timeline leads to it")]
    MissingHistory { timeline: u32 },
    #[display("The newest cluster has no base backup, so nothing of it can be recovered")]
    NoBaseBackup,
    #[display("No base backup completed after {}, so each recovery has more WAL to replay", _0.completed)]
    Overdue(&'archive BaseBackup),
    #[display("Base backup {} holds damaged pages", _0.label)]
    Damaged(&'archive BaseBackup),
    #[display("Base backup {} is older than the archive is kept. Nothing expires it", _0.label)]
    Unexpired(&'archive BaseBackup),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Archive {
    pub fn expiring(&self, policy: &Policy, now: Timestamp) -> impl Iterator<Item = &BaseBackup> {
        let backups = move || self.clusters.iter().flat_map(|cluster| &cluster.backups);
        let cutoff = now.saturating_sub(policy.retention()).unwrap_or(Timestamp::MIN);
        let retained = backups().filter(|backup| backup.kind == BackupKind::Full && backup.completed <= cutoff).map(|backup| backup.label.as_str()).max();
        backups().filter(move |backup| retained.is_some_and(|retained| backup.label.as_str() < retained))
    }

    pub fn problems(&self, policy: &Policy, now: Timestamp) -> impl Iterator<Item = Problem<'_>> {
        let late = now.saturating_sub(policy.every.saturating_add(policy.every / 2)).unwrap_or(Timestamp::MIN);
        let newest = self.clusters.last().and_then(|cluster| cluster.backups.iter().rfind(|backup| !backup.is_damaged));
        let interruption = match newest {
            None => Some(Problem::NoBaseBackup),
            Some(backup) => (backup.completed < late).then_some(Problem::Overdue(backup)),
        };
        chain!(
            self.writer.is_some_and(|writer| writer.archived_through.is_none()).then_some(Problem::SwitchedOff),
            interruption,
            self.with_writer().filter_map(|(cluster, writer)| writer?.missing_in(cluster)).map(Problem::Elsewhere),
            self.clusters.iter().flat_map(Cluster::gaps),
            self.clusters.iter().flat_map(|cluster| cluster
                .timelines
                .iter()
                .filter(|(timeline, Timeline { forks, .. })| **timeline > 1 && forks.is_none())
                .map(|(&timeline, _)| Problem::MissingHistory { timeline })),
            self.clusters.iter().flat_map(|cluster| &cluster.backups).filter(|backup| backup.is_damaged).map(Problem::Damaged),
            self.expiring(policy, now.saturating_sub(policy.every).unwrap_or(Timestamp::MIN)).map(Problem::Unexpired),
        )
    }
}

impl Cluster {
    fn gaps(&self) -> impl Iterator<Item = Problem<'_>> {
        let within = self.timelines.iter().flat_map(|(&timeline, Timeline { wal, .. })| {
            let segment = move |number: &u64| Segment { timeline, number: *number };
            wal.array_windows().map(move |[left, right]| Problem::Gap { after: segment(left.end()), before: segment(right.start()) })
        });
        let before_forks = self.timelines.iter().filter_map(move |(&timeline, contents)| {
            let (parent, fork) = contents.fork()?;
            let (entry, last) = (Segment::number_of(fork), *self.timelines.get(&parent)?.wal.last()?.end());
            (last + 1 < entry).then_some(Problem::Gap { after: Segment { timeline: parent, number: last }, before: Segment { timeline, number: entry } })
        });
        within.chain(before_forks)
    }
}
