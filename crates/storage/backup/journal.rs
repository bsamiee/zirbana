use core::{fmt, slice};
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use uuid::Uuid;

use crate::archives::{Archive, Subject};
use crate::repository::RepositoryError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Extent {
    Archive,
    Subject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Revision {
    id: Uuid,
    version: Uuid,
}

impl Revision {
    pub(crate) fn new(id: Uuid, version: Option<&str>) -> Self { Self { id, version: version.map_or_default(|version| Uuid::new_v5(&id, version.as_bytes())) } }

    pub(crate) const fn unwritten(id: Uuid) -> Self { Self { id, version: Uuid::max() } }

    fn overlaps(self, other: Self) -> bool { self.id == other.id && (self.version == other.version || self.version.is_nil() || other.version.is_nil()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Entry {
    Reserved { ticket: Uuid, extent: Extent, revision: Revision },
    Deleting { ticket: Uuid, revision: Revision, successor: Option<Uuid> },
    Closed { ticket: Uuid },
    Rehearsed { id: Uuid, copy: Uuid },
}

impl Entry {
    pub(crate) fn rehearsed(Archive { id, version, sha256, .. }: &Archive) -> Self {
        Self::Rehearsed { id: *id, copy: Uuid::new_v5(id, &[version.as_deref().unwrap_or_default().as_bytes(), sha256].concat()) }
    }

    const fn ticket(&self) -> Option<Uuid> {
        match self {
            Self::Reserved { ticket, .. } | Self::Deleting { ticket, .. } | Self::Closed { ticket } => Some(*ticket),
            Self::Rehearsed { .. } => None,
        }
    }

    pub(crate) fn parse(name: &str) -> Option<Self> {
        let (kind, ids) = name.split_once('/')?;
        let ids = ids.split('/').map(Uuid::try_parse).collect::<Result<Vec<_>, _>>().ok()?;
        match (kind, ids.as_slice()) {
            ("archive-reserved", &[ticket, id, version]) => Some(Self::Reserved { ticket, extent: Extent::Archive, revision: Revision { id, version } }),
            ("subject-reserved", &[ticket, id, version]) => Some(Self::Reserved { ticket, extent: Extent::Subject, revision: Revision { id, version } }),
            ("deleting", &[ticket, id, version]) => Some(Self::Deleting { ticket, revision: Revision { id, version }, successor: None }),
            ("deleting", &[ticket, id, version, successor]) => Some(Self::Deleting { ticket, revision: Revision { id, version }, successor: Some(successor) }),
            ("closed", &[ticket]) => Some(Self::Closed { ticket }),
            ("rehearsed", &[id, copy]) => Some(Self::Rehearsed { id, copy }),
            _ => None,
        }
    }
}

impl fmt::Display for Entry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reserved { ticket, extent: Extent::Archive, revision: Revision { id, version } } => write!(formatter, "archive-reserved/{ticket}/{id}/{version}"),
            Self::Reserved { ticket, extent: Extent::Subject, revision: Revision { id, version } } => write!(formatter, "subject-reserved/{ticket}/{id}/{version}"),
            Self::Deleting { ticket, revision: Revision { id, version }, successor: None } => write!(formatter, "deleting/{ticket}/{id}/{version}"),
            Self::Deleting { ticket, revision: Revision { id, version }, successor: Some(successor) } => write!(formatter, "deleting/{ticket}/{id}/{version}/{successor}"),
            Self::Closed { ticket } => write!(formatter, "closed/{ticket}"),
            Self::Rehearsed { id, copy } => write!(formatter, "rehearsed/{id}/{copy}"),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Journal {
    pub(crate) archives: BTreeMap<Uuid, Timestamp>,
    subject: Subject,
    open: Vec<Entry>,
    closed: Vec<Entry>,
}

impl Journal {
    pub(crate) fn new(subject: Subject, archives: BTreeMap<Uuid, Timestamp>, entries: Vec<Entry>) -> Self {
        let (closings, entries): (Vec<_>, Vec<_>) = entries.into_iter().partition(|entry| matches!(entry, Entry::Closed { .. }));
        let tickets = closings.iter().filter_map(Entry::ticket).collect::<BTreeSet<_>>();
        let (mut closed, open): (Vec<_>, Vec<_>) = entries.into_iter().partition(|entry| entry.ticket().is_some_and(|ticket| tickets.contains(&ticket)));
        closed.extend(closings);
        closed.sort_by_key(Entry::ticket);
        Self { archives, subject, open, closed }
    }

    pub(crate) fn contains(&self, entry: Entry) -> bool { self.open.contains(&entry) || self.closed.contains(&entry) }

    pub(crate) fn reservations(&self) -> BTreeSet<Uuid> { self.open.iter().filter(|entry| matches!(entry, Entry::Reserved { .. })).filter_map(Entry::ticket).collect() }

    pub(crate) fn reservation(&self, revision: Revision) -> Option<Uuid> {
        self.open.iter().find_map(|entry| match *entry {
            Entry::Reserved { ticket, extent: Extent::Subject, .. } => Some(ticket),
            Entry::Reserved { ticket, extent: Extent::Archive, revision: reserved } => reserved.overlaps(revision).then_some(ticket),
            Entry::Deleting { ticket, revision: deleted, successor } => (successor == Some(revision.id) && self.archives.contains_key(&deleted.id)).then_some(ticket),
            Entry::Closed { .. } | Entry::Rehearsed { .. } => None,
        })
    }

    pub(crate) fn deletion(&self, revision: Revision) -> Option<Uuid> {
        self.open.iter().find_map(|entry| match *entry {
            Entry::Deleting { ticket, revision: deleted, .. } => deleted.overlaps(revision).then_some(ticket),
            Entry::Reserved { .. } | Entry::Closed { .. } | Entry::Rehearsed { .. } => None,
        })
    }

    pub(crate) fn deletion_requests(&self, id: Uuid) -> BTreeSet<Uuid> {
        let requests = self.open.iter().chain(&self.closed).filter(|entry| matches!(entry, Entry::Deleting { revision, .. } if revision.id == id));
        requests.filter_map(Entry::ticket).collect()
    }

    pub(crate) fn settled_by_deletion(&self, revision: Revision) -> impl Iterator<Item = Uuid> {
        let repeated = self.open.iter().filter(move |entry| matches!(entry, Entry::Deleting { revision: deleted, .. } if *deleted == revision && !revision.version.is_nil()));
        repeated.filter_map(Entry::ticket)
    }

    pub(crate) fn is_rehearsed(&self, archive: &Archive) -> bool { self.open.contains(&Entry::rehearsed(archive)) }

    pub(crate) fn admit(&self, entry: Entry) -> Result<(), RepositoryError> {
        let subject = || self.subject.clone();
        match entry {
            Entry::Reserved { ticket, .. } | Entry::Deleting { ticket, .. } if self.closed.contains(&entry) => Err(RepositoryError::Released { subject: subject(), request: ticket }),
            Entry::Reserved { revision, .. } => self.require_kept(revision),
            Entry::Deleting { revision, successor, .. } => match (self.reservation(revision), successor) {
                (Some(request), _) => Err(RepositoryError::Reserved { subject: subject(), id: revision.id, request }),
                (None, Some(newer)) => self.require_kept(Revision::new(newer, None)),
                (None, None) => Ok(()),
            },
            Entry::Closed { .. } | Entry::Rehearsed { .. } => Ok(()),
        }
    }

    pub(crate) fn require_kept(&self, revision: Revision) -> Result<(), RepositoryError> {
        let refused = |request| RepositoryError::Deleting { subject: self.subject.clone(), id: revision.id, request };
        self.deletion(revision).map_or(Ok(()), |request| Err(refused(request)))
    }

    pub(crate) fn obsolete(&self) -> impl Iterator<Item = &[Entry]> {
        let orphans = self.open.iter().filter(|entry| matches!(entry, Entry::Rehearsed { id, .. } if !self.archives.contains_key(id)));
        self.closed.chunk_by(|left, right| left.ticket() == right.ticket()).chain(orphans.map(slice::from_ref))
    }
}
