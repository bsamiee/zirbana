use core::{iter, ops::RangeInclusive};

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::archive::{Archive, BaseBackup, Cluster, Segment, Timeline, Writer};
use crate::replication::{Lsn, Position};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "RecoverableInterval"))]
#[serde(rename_all = "camelCase")]
#[display("timeline {timeline} of cluster {system} from {from} through {until}")]
pub struct Interval {
    pub system: u64,
    pub timeline: u32,
    pub followed: u32,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub from: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub until: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub start: Lsn,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub end: Lsn,
    pub is_current: bool,
    pub backups: Vec<BaseBackup>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Archive {
    pub fn intervals(&self) -> impl Iterator<Item = Interval> { self.with_writer().flat_map(|(cluster, writer)| cluster.intervals(writer).map(|(interval, _)| interval)) }
}

impl Cluster {
    pub(super) fn undated(&self) -> impl Iterator<Item = (u32, Lsn)> { self.intervals(None).flat_map(|(_, undated)| undated).unique() }

    pub(super) fn segments_before(&self, timeline: u32, position: Lsn) -> impl Iterator<Item = Segment> {
        let forks = self.timelines.get(&timeline).and_then(|contents| contents.forks.as_ref());
        let path = iter::chain([timeline], forks.into_iter().flat_map(|forks| forks.keys().rev().copied())).collect_vec();
        let backups = self.backups.iter().filter(|backup| path.contains(&backup.position.timeline) && backup.position.lsn < position);
        let (entry, settled) = (Segment::number_of(position), backups.map(|backup| backup.last.number).max());
        let earlier = iter::successors(Some(1_u64), |back| back.checked_mul(2)).map_while(move |back| entry.checked_sub(back));
        let numbers = iter::chain([entry], earlier.take_while(move |&number| Some(number) > settled));
        numbers.filter_map(move |number| path.iter().copied().find(|&timeline| self.segments(timeline, number).is_some()).map(|timeline| Segment { timeline, number }))
    }

    fn intervals(&self, writer: Option<Writer>) -> impl Iterator<Item = (Interval, Vec<(u32, Lsn)>)> {
        let stretches = self.timelines.iter().flat_map(|(&timeline, contents)| contents.wal.iter().map(move |wal| (timeline, contents, wal)));
        stretches.filter_map(move |(timeline, contents, wal)| {
            let replayable = self.unbroken_from(contents, *wal.start())..=*wal.end();
            let is_before_fork = |Position { timeline, lsn, .. }: Position| contents.forks.as_ref().and_then(|forks| forks.get(&timeline)).is_some_and(|fork| lsn <= *fork);
            let leads = |backup: &&BaseBackup| {
                let is_replayable = replayable.contains(&backup.first.number) && replayable.contains(&backup.last.number);
                !backup.is_damaged && is_replayable && (backup.position.timeline == timeline || is_before_fork(backup.position))
            };
            let backups = self.backups.iter().filter(leads).cloned().collect_vec();
            let (earliest, newest) = (backups.first()?, backups.last()?);

            let (first, last) = (Segment { timeline, number: *wal.start() }, Segment { timeline, number: *wal.end() });
            let is_current = contents.wal.last() == Some(wal) && writer.is_some_and(|writer| writer.timeline == timeline && writer.reaches(self).is_some());
            let (followed, reached) = self.successor(timeline, wal).filter(|_| !is_current).unwrap_or((timeline, last.end()));
            let through = self.timelines.get(&followed).and_then(|followed| followed.through.get(&reached)).copied();
            let fork = contents.fork().map(|(_, fork)| fork);
            let inherited = backups.iter().rfind(|backup| backup.position.timeline != timeline);
            let undated_fork = fork.filter(|fork| inherited.is_some() && contents.began.is_none() && !contents.through.contains_key(fork));
            let undated = iter::chain(undated_fork.map(|fork| (timeline, fork)), through.is_none().then_some((followed, reached))).collect();

            let from = inherited.map_or(earliest.completed, |inherited| contents.began.unwrap_or(inherited.completed).max(earliest.completed));
            let own = contents.through.range(first.start()..=last.end()).next_back().map(|(_, &through)| through);
            let until = own.max(through).unwrap_or(newest.completed).max(from);
            let start = fork.map_or(earliest.position.lsn, |fork| earliest.position.lsn.max(fork));
            let end = if followed == timeline { last.start() } else { reached }.max(start);
            Some((Interval { system: self.system, timeline, followed, from, until, start, end, is_current, backups }, undated))
        })
    }

    fn unbroken_from(&self, contents: &Timeline, first: u64) -> u64 {
        let forks = contents.forks.iter().flatten().rev().map(|(&ancestor, &fork)| (ancestor, Segment::number_of(fork)));
        forks.fold(first, |first, (ancestor, entry)| {
            let before = self.segments(ancestor, entry.saturating_sub(1)).filter(|_| first <= entry);
            before.map_or(first, |wal| first.min(*wal.start()))
        })
    }

    fn successor(&self, timeline: u32, wal: &RangeInclusive<u64>) -> Option<(u32, Lsn)> {
        let successors = self.timelines.iter().filter_map(|(&child, contents)| {
            let (parent, fork) = contents.fork()?;
            let entry = Segment::number_of(fork);
            (parent == timeline && wal.end() + 1 == entry && self.segments(child, entry).is_some()).then_some((child, fork))
        });
        successors.max_by_key(|&(_, fork)| fork)
    }
}
