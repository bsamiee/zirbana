use core::{iter, ops::RangeInclusive};

use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;

use super::archive::{Archive, BaseBackup, Cluster, Segment, Timeline, Writer};
use crate::replication::Lsn;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Interval<'archive> {
    pub system: u64,
    pub timeline: u32,
    pub followed: u32,
    pub instants: RangeInclusive<Timestamp>,
    pub positions: RangeInclusive<Lsn>,
    pub is_current: bool,
    pub backups: Vec<&'archive BaseBackup>,
}

struct Line<'archive> {
    timeline: u32,
    contents: &'archive Timeline,
    wal: &'archive RangeInclusive<u64>,
    backups: Vec<&'archive BaseBackup>,
    successor: Option<Successor<'archive>>,
    is_current: bool,
}

#[derive(Clone, Copy)]
struct Successor<'archive> {
    timeline: u32,
    fork: Lsn,
    contents: &'archive Timeline,
}

impl<'archive> Line<'archive> {
    const fn last(&self) -> Segment { Segment { timeline: self.timeline, number: *self.wal.end() } }

    fn inherited(&self) -> Option<&'archive BaseBackup> { self.backups.iter().copied().rfind(|backup| backup.position.timeline != self.timeline) }

    fn undated(&self) -> impl Iterator<Item = (u32, Lsn)> + use<> {
        let fork = self.contents.fork().filter(|(_, fork)| self.inherited().is_some() && self.contents.began.is_none() && !self.contents.through.contains_key(fork));
        let end = match self.successor {
            Some(Successor { timeline, fork, contents }) => (!contents.through.contains_key(&fork)).then_some((timeline, fork)),
            None => (!self.contents.through.contains_key(&self.last().end())).then_some((self.timeline, self.last().end())),
        };
        iter::chain(fork.map(|(_, fork)| (self.timeline, fork)), end)
    }

    fn interval(self, system: u64) -> Option<Interval<'archive>> {
        let (earliest, newest, last) = (*self.backups.first()?, *self.backups.last()?, self.last());
        let from = self.inherited().map_or(earliest.completed, |inherited| self.contents.began.unwrap_or(inherited.completed).max(earliest.completed));
        let start = self.contents.fork().map_or(earliest.position.lsn, |(_, fork)| earliest.position.lsn.max(fork));
        let own = self.contents.through.range(Segment { number: *self.wal.start(), ..last }.start()..=last.end()).next_back().map(|(_, through)| through);
        let forked = self.successor.and_then(|successor| successor.contents.through.get(&successor.fork));
        let until = own.max(forked).copied().unwrap_or(newest.completed);
        let (followed, end) = self.successor.map_or_else(|| (self.timeline, last.start()), |successor| (successor.timeline, successor.fork));
        Some(Interval { system, timeline: self.timeline, followed, instants: from..=until.max(from), positions: start..=end.max(start), is_current: self.is_current, backups: self.backups })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Archive {
    pub fn intervals(&self) -> impl Iterator<Item = Interval<'_>> { self.with_writer().flat_map(|(cluster, writer)| cluster.lines(writer).filter_map(move |line| line.interval(cluster.system))) }
}

impl Cluster {
    fn lines(&self, writer: Option<Writer>) -> impl Iterator<Item = Line<'_>> {
        let stretches = self.timelines.iter().flat_map(|(&timeline, contents)| contents.wal.iter().map(move |wal| (timeline, contents, wal)));
        stretches.filter_map(move |(timeline, contents, wal)| {
            let backups = self.backups.iter().filter(|backup| self.leads(backup, timeline, wal)).collect_vec();
            let is_current = contents.wal.last() == Some(wal) && writer.is_some_and(|writer| writer.timeline == timeline && writer.reaches(self).is_some());
            let successor = if is_current { None } else { self.successor(timeline, wal) };
            (!backups.is_empty()).then_some(Line { timeline, contents, wal, backups, successor, is_current })
        })
    }

    fn leads(&self, backup: &BaseBackup, timeline: u32, wal: &RangeInclusive<u64>) -> bool {
        let forks = self.timelines.get(&timeline).and_then(|contents| contents.forks.as_ref());
        let is_connected = match forks.and_then(|forks| Some((forks, forks.get(&backup.position.timeline)?))) {
            _ if backup.position.timeline == timeline => wal.contains(&backup.first.number) && wal.contains(&backup.last.number),
            Some((forks, fork)) => {
                let path = forks.range(backup.position.timeline..).map(|(&ancestor, &fork)| (ancestor, Segment::number_of(fork))).collect_vec();
                let entries = iter::chain([backup.first.number], path.iter().map(|&(_, entry)| entry)).collect_vec();
                let is_whole = iter::zip(&entries, &path).all(|(&first, &(ancestor, fork))| first >= fork || self.segments(ancestor, first).is_some_and(|wal| wal.contains(&(fork - 1))));
                backup.position.lsn <= *fork && is_whole && entries.last().is_some_and(|entry| wal.contains(entry))
            }
            None => false,
        };
        is_connected && !backup.is_damaged
    }

    fn successor(&self, timeline: u32, wal: &RangeInclusive<u64>) -> Option<Successor<'_>> {
        let successors = self.timelines.iter().filter_map(|(&child, contents)| {
            let (parent, fork) = contents.fork()?;
            let entry = Segment::number_of(fork);
            (parent == timeline && wal.end() + 1 == entry && self.segments(child, entry).is_some()).then_some(Successor { timeline: child, fork, contents })
        });
        successors.max_by_key(|successor| successor.fork)
    }

    // --- [TIMES]

    pub(super) fn undated(&self) -> impl Iterator<Item = (u32, Lsn)> { self.lines(None).flat_map(|line| line.undated()).unique() }

    pub(super) fn segments_before(&self, timeline: u32, position: Lsn) -> impl Iterator<Item = Segment> {
        let forks = self.timelines.get(&timeline).and_then(|contents| contents.forks.as_ref());
        let path = iter::chain([timeline], forks.into_iter().flat_map(|forks| forks.keys().rev().copied())).collect_vec();
        let backups = self.backups.iter().filter(|backup| path.contains(&backup.position.timeline) && backup.position.lsn < position);
        let (entry, settled) = (Segment::number_of(position), backups.map(|backup| backup.last.number).max());
        let earlier = iter::successors(Some(1_u64), |back| back.checked_mul(2)).map_while(move |back| entry.checked_sub(back));
        let numbers = iter::chain([entry], earlier.take_while(move |&number| Some(number) > settled));
        numbers.filter_map(move |number| path.iter().copied().find(|&timeline| self.segments(timeline, number).is_some()).map(|timeline| Segment { timeline, number }))
    }
}
