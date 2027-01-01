use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use crate::archives::{Archive, ArchiveId, Subject};
use crate::errors::{Need, Problem, RepositoryError};
use crate::keys::{Entry, Event, Extent, Item};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Journal {
    pub(crate) subject: Subject,
    pub(crate) archives: BTreeMap<Uuid, Timestamp>,
    pub(crate) entries: BTreeMap<Entry, Timestamp>,
    pub(crate) closed: BTreeSet<Uuid>,
}

impl Journal {
    pub(crate) fn new(subject: Subject, items: impl IntoIterator<Item = (Item, Timestamp)>) -> Self {
        let (archives, entries): (_, BTreeMap<_, _>) = items.into_iter().partition_map(|(item, received)| match item {
            Item::Archive(uuid) => Either::Left((uuid, received)),
            Item::Entry(entry) => Either::Right((entry, received)),
        });
        let closed = entries.keys().filter(|entry| entry.event == Event::Closing).map(|entry| entry.request).collect();
        Self { subject, archives, entries, closed }
    }

    // --- [REQUESTS]

    pub(crate) fn reservations(&self) -> impl Iterator<Item = Uuid> { self.open().filter(|(_, event, _)| matches!(event, Event::Reservation { .. })).map(|(request, ..)| request).dedup() }

    pub(crate) fn reservation(&self, archive: &ArchiveId) -> Option<Uuid> {
        let needs = |event: &Event| match event {
            Event::Reservation { extent: Extent::Subject, .. } => true,
            Event::Reservation { extent: Extent::Archive, archive: reserved } => reserved.selects(archive),
            Event::Deletion { archive: deleted, successor } => *successor == Some(archive.uuid) && self.archives.contains_key(&deleted.uuid),
            Event::Lease { .. } | Event::Rehearsal { .. } | Event::Closing => false,
        };
        self.open().find(|(_, event, _)| needs(event)).map(|(request, ..)| request)
    }

    pub(crate) fn deletions(&self) -> impl Iterator<Item = (Uuid, &ArchiveId)> { self.open().filter_map(|(request, event, _)| Some((request, event.deleted()?))) }

    pub(crate) fn leases(&self) -> impl Iterator<Item = (Uuid, Timestamp, SignedDuration)> {
        self.open().filter_map(|(request, event, received)| if let Event::Lease { term, .. } = event { Some((request, received, *term)) } else { None })
    }

    pub(crate) fn is_obsolete(&self, Entry { request, event }: &Entry) -> bool {
        self.closed.contains(request) || matches!(event, Event::Rehearsal { archive } if !self.archives.contains_key(&archive.uuid))
    }

    fn open(&self) -> impl Iterator<Item = (Uuid, &Event, Timestamp)> {
        self.entries.iter().filter(|(entry, _)| !self.closed.contains(&entry.request)).map(|(entry, received)| (entry.request, &entry.event, *received))
    }

    // --- [ARCHIVES]

    pub(crate) fn require_present(&self, archive: &ArchiveId) -> Result<(), RepositoryError> { self.require_undeleted(archive.uuid, |deleted| deleted.selects(archive)) }
    pub(crate) fn require_vacant(&self, uuid: Uuid) -> Result<(), RepositoryError> { self.require_undeleted(uuid, |deleted| *deleted == ArchiveId::from(uuid)) }
    pub(crate) fn require_unreserved(&self, archive: &ArchiveId) -> Result<(), Need> { self.reservation(archive).map_or(Ok(()), |request| Err(Need::Reserved { request })) }
    pub(crate) fn proves(&self, archive: &Archive) -> bool { self.is_rehearsed(archive) && self.require_present(&archive.id).is_ok() }

    pub(crate) fn deletion(&self, archive: &Archive, newer: Option<&Archive>, now: Timestamp) -> Result<Option<Uuid>, Need> {
        archive.hold.filter(|hold| hold.is_active(now)).map_or(Ok(()), |hold| Err(Need::Held(hold)))?;
        self.require_unreserved(&archive.id)?;
        let successor = newer.filter(|newer| newer.capture_order() > archive.capture_order() && self.proves(newer)).map(|newer| newer.id.uuid);
        if self.is_rehearsed(archive) { successor.ok_or(Need::Proven).map(Some) } else { Ok(None) }
    }

    fn require_undeleted(&self, uuid: Uuid, is_affected: impl Fn(&ArchiveId) -> bool) -> Result<(), RepositoryError> {
        let deletion = self.deletions().find(|(_, deleted)| is_affected(deleted));
        deletion.map_or(Ok(()), |(request, _)| Err(Problem::Deleting { request }.of(&self.subject, uuid)))
    }

    fn is_rehearsed(&self, archive: &Archive) -> bool { self.archives.contains_key(&archive.id.uuid) && self.entries.contains_key(&Entry::rehearsal(archive)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Event {
    pub(crate) const fn deleted(&self) -> Option<&ArchiveId> { if let Self::Deletion { archive, .. } = self { Some(archive) } else { None } }
}

impl Entry {
    pub(crate) fn rehearsal(archive: &Archive) -> Self {
        let contents = [archive.id.version.as_deref().unwrap_or_default().as_bytes(), &archive.sha256].concat();
        Self { request: Uuid::new_v5(&archive.id.uuid, &contents), event: Event::Rehearsal { archive: archive.id.clone() } }
    }
}
