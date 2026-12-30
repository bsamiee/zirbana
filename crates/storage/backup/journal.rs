use core::{fmt, slice, str::FromStr};
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use uuid::Uuid;

use crate::archives::{Archive, ArchiveId, InvalidArchiveId, Subject, escape, unescape};
use crate::repository::{Problem, RepositoryError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display, strum::EnumString)]
#[strum(serialize_all = "lowercase")]
pub enum Extent {
    Archive,
    Subject,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Revision(ArchiveId);

impl From<ArchiveId> for Revision {
    fn from(archive: ArchiveId) -> Self { Self(archive) }
}

impl fmt::Display for Revision {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self(ArchiveId { id, version }) = self;
        write!(formatter, "{}", ArchiveId { id: *id, version: version.as_deref().map(escape) })
    }
}

impl FromStr for Revision {
    type Err = InvalidArchiveId;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let ArchiveId { id, version } = text.parse()?;
        Ok(Self(ArchiveId { id, version: version.as_deref().and_then(unescape) }))
    }
}

macro_rules! entries {
    ($($word:literal => $entry:ident { $($field:ident: $type:ty),+ }),+ $(,)?) => {
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub(crate) enum Entry {
            $($entry { $($field: $type),+ }),+
        }

        impl Entry {
            pub(crate) fn parse(name: &str) -> Option<Self> {
                let mut parts = name.split('/');
                let entry = match parts.next()? {
                    $($word => Self::$entry { $($field: parts.next()?.parse().ok()?),+ },)+
                    _ => return None,
                };
                parts.next().is_none().then_some(entry)
            }
        }

        impl fmt::Display for Entry {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self {
                    $(Self::$entry { $($field),+ } => {
                        formatter.write_str($word)?;
                        $(write!(formatter, "/{}", $field)?;)+
                        Ok(())
                    })+
                }
            }
        }
    };
}

entries! {
    "reservation" => Reservation { ticket: Uuid, extent: Extent, revision: Revision },
    "deletion" => Deletion { ticket: Uuid, revision: Revision },
    "succession" => Succession { ticket: Uuid, revision: Revision, successor: Uuid },
    "closing" => Closing { ticket: Uuid },
    "lease" => Lease { ticket: Uuid, renewal: u32 },
    "rehearsal" => Rehearsal { id: Uuid, copy: Uuid },
}

impl Entry {
    pub(crate) fn deletion(ticket: Uuid, archive: &ArchiveId, successor: Option<Uuid>) -> Self {
        let revision = Revision(archive.clone());
        match successor {
            Some(successor) => Self::Succession { ticket, revision, successor },
            None => Self::Deletion { ticket, revision },
        }
    }

    pub(crate) fn rehearsal(Archive { id, version, sha256, .. }: &Archive) -> Self {
        Self::Rehearsal { id: *id, copy: Uuid::new_v5(id, &[version.as_deref().unwrap_or_default().as_bytes(), sha256].concat()) }
    }

    const fn ticket(&self) -> Option<Uuid> {
        match self {
            Self::Reservation { ticket, .. } | Self::Deletion { ticket, .. } | Self::Succession { ticket, .. } | Self::Closing { ticket } | Self::Lease { ticket, .. } => Some(*ticket),
            Self::Rehearsal { .. } => None,
        }
    }

    const fn deleted(&self) -> Option<(Uuid, &ArchiveId)> {
        match self {
            Self::Deletion { ticket, revision: Revision(archive) } | Self::Succession { ticket, revision: Revision(archive), .. } => Some((*ticket, archive)),
            Self::Reservation { .. } | Self::Closing { .. } | Self::Lease { .. } | Self::Rehearsal { .. } => None,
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
        let (closings, entries): (Vec<_>, Vec<_>) = entries.into_iter().partition(|entry| matches!(entry, Entry::Closing { .. }));
        let tickets = closings.iter().filter_map(Entry::ticket).collect::<BTreeSet<_>>();
        let (mut closed, open): (Vec<_>, Vec<_>) = entries.into_iter().partition(|entry| entry.ticket().is_some_and(|ticket| tickets.contains(&ticket)));
        closed.extend(closings);
        closed.sort_by_key(Entry::ticket);
        Self { archives, subject, open, closed }
    }

    pub(crate) fn contains(&self, entry: &Entry) -> bool { self.open.contains(entry) || self.closed.contains(entry) }

    // --- [RESERVATIONS]

    pub(crate) fn reservations(&self) -> BTreeSet<Uuid> { self.open.iter().filter(|entry| matches!(entry, Entry::Reservation { .. })).filter_map(Entry::ticket).collect() }

    pub(crate) fn reservation(&self, archive: &ArchiveId) -> Option<Uuid> {
        self.open.iter().find_map(|entry| match entry {
            Entry::Reservation { ticket, extent: Extent::Subject, .. } => Some(*ticket),
            Entry::Reservation { ticket, extent: Extent::Archive, revision: Revision(reserved) } => reserved.overlaps(archive).then_some(*ticket),
            Entry::Succession { ticket, revision: Revision(deleted), successor } => (*successor == archive.id && self.archives.contains_key(&deleted.id)).then_some(*ticket),
            Entry::Deletion { .. } | Entry::Closing { .. } | Entry::Lease { .. } | Entry::Rehearsal { .. } => None,
        })
    }

    // --- [DELETIONS]

    pub(crate) fn deletion(&self, archive: &ArchiveId) -> Option<Uuid> { self.open_deletion(|deleted| deleted.overlaps(archive)) }

    pub(crate) fn deletions(&self, id: Uuid) -> BTreeSet<Uuid> {
        let deletions = self.open.iter().chain(&self.closed).filter_map(Entry::deleted);
        deletions.filter(|(_, deleted)| deleted.id == id).map(|(ticket, _)| ticket).collect()
    }

    pub(crate) fn interrupted_deletions(&self) -> BTreeSet<&ArchiveId> {
        let deletions = self.open.iter().filter_map(Entry::deleted).map(|(_, deleted)| deleted);
        deletions.filter(|deleted| deleted.version.is_some() && !self.archives.contains_key(&deleted.id)).collect()
    }

    pub(crate) fn settled_by_deletion(&self, archive: &ArchiveId) -> impl Iterator<Item = Uuid> {
        let deletions = self.open.iter().filter_map(Entry::deleted);
        deletions.filter(move |(_, deleted)| *deleted == archive && archive.version.is_some()).map(|(ticket, _)| ticket)
    }

    pub(crate) fn require_present(&self, archive: &ArchiveId) -> Result<(), RepositoryError> { self.refuse_deleted(archive.id, self.deletion(archive)) }

    pub(crate) fn require_vacant(&self, id: Uuid) -> Result<(), RepositoryError> { self.refuse_deleted(id, self.open_deletion(|deleted| *deleted == ArchiveId::from(id))) }

    fn open_deletion(&self, is_selected: impl Fn(&ArchiveId) -> bool) -> Option<Uuid> {
        self.open.iter().filter_map(Entry::deleted).find(|(_, deleted)| is_selected(deleted)).map(|(ticket, _)| ticket)
    }

    fn refuse_deleted(&self, id: Uuid, deletion: Option<Uuid>) -> Result<(), RepositoryError> { deletion.map_or(Ok(()), |request| Err(Problem::Deleting { request }.of(&self.subject, id))) }

    // --- [REHEARSALS]

    pub(crate) fn is_rehearsed(&self, archive: &Archive) -> bool { self.open.contains(&Entry::rehearsal(archive)) }

    // --- [ADMISSION]

    pub(crate) fn admit(&self, entry: &Entry) -> Result<(), RepositoryError> {
        match entry {
            Entry::Reservation { ticket, .. } | Entry::Deletion { ticket, .. } | Entry::Succession { ticket, .. } if self.closed.contains(entry) =>
                Err(RepositoryError::Released { subject: self.subject.clone(), request: *ticket }),
            Entry::Reservation { revision: Revision(archive), .. } => self.require_present(archive),
            Entry::Deletion { revision: Revision(archive), .. } => self.require_unreserved(archive),
            Entry::Succession { revision: Revision(archive), successor, .. } => {
                self.require_unreserved(archive)?;
                self.require_present(&ArchiveId::from(*successor))
            }
            Entry::Closing { .. } | Entry::Lease { .. } | Entry::Rehearsal { .. } => Ok(()),
        }
    }

    fn require_unreserved(&self, archive: &ArchiveId) -> Result<(), RepositoryError> {
        self.reservation(archive).map_or(Ok(()), |request| Err(Problem::Reserved { request }.of(&self.subject, archive.id)))
    }

    // --- [CLEANUP]

    pub(crate) fn obsolete(&self) -> impl Iterator<Item = &[Entry]> {
        let orphans = self.open.iter().filter(|entry| matches!(entry, Entry::Rehearsal { id, .. } if !self.archives.contains_key(id)));
        self.closed.chunk_by(|left, right| left.ticket() == right.ticket()).chain(orphans.map(slice::from_ref))
    }
}
