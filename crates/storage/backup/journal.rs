use core::fmt;
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use crate::archives::{Archive, ArchiveId, Subject};
use crate::errors::{Need, Problem, RepositoryError};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ENTRIES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::Display, strum::EnumString)]
#[strum(serialize_all = "lowercase")]
pub enum Extent {
    Archive,
    Subject,
}

macro_rules! events {
    ($($word:literal => $event:ident $({ $($field:ident: $type:ty),+ })?),+ $(,)?) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
        pub(crate) enum Event {
            $($event $({ $($field: $type),+ })?),+
        }

        impl Event {
            fn parse(text: &str) -> Option<Self> {
                let mut parts = text.split('/');
                let event = match parts.next()? {
                    $($word => Self::$event $({ $($field: parts.next()?.parse().ok()?),+ })?,)+
                    _ => return None,
                };
                parts.next().is_none().then_some(event)
            }
        }

        impl fmt::Display for Event {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self {
                    $(Self::$event $({ $($field),+ })? => {
                        formatter.write_str($word)?;
                        $($(write!(formatter, "/{}", $field)?;)+)?
                        Ok(())
                    })+
                }
            }
        }
    };
}

events! {
    "reservation" => Reservation { extent: Extent, archive: ArchiveId },
    "deletion" => Deletion { archive: ArchiveId },
    "succession" => Succession { archive: ArchiveId, successor: Uuid },
    "lease" => Lease { renewal: u32, term: SignedDuration },
    "rehearsal" => Rehearsal { archive: ArchiveId },
    "closing" => Closing,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display("{request}/{event}")]
pub(crate) struct Entry {
    pub(crate) request: Uuid,
    pub(crate) event: Event,
}

impl Entry {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        let (request, event) = name.split_once('/')?;
        Some(Self { request: request.parse().ok()?, event: Event::parse(event)? })
    }

    pub(crate) fn rehearsal(archive: &Archive) -> Self {
        let contents = [archive.version.as_deref().unwrap_or_default().as_bytes(), &archive.sha256].concat();
        Self { request: Uuid::new_v5(&archive.id, &contents), event: Event::Rehearsal { archive: archive.into() } }
    }

    pub(crate) const fn deleted(&self) -> Option<&ArchiveId> {
        match &self.event {
            Event::Deletion { archive } | Event::Succession { archive, .. } => Some(archive),
            Event::Reservation { .. } | Event::Lease { .. } | Event::Rehearsal { .. } | Event::Closing => None,
        }
    }
}

// --- [JOURNAL]

#[derive(Debug)]
pub(crate) struct Journal {
    pub(crate) subject: Subject,
    pub(crate) archives: BTreeMap<Uuid, Timestamp>,
    pub(crate) entries: BTreeMap<Entry, Timestamp>,
}

impl Journal {
    fn is_closed(&self, request: Uuid) -> bool { self.entries.contains_key(&Entry { request, event: Event::Closing }) }

    fn open(&self) -> impl Iterator<Item = (&Entry, Timestamp)> { self.entries.iter().filter(|(entry, _)| !self.is_closed(entry.request)).map(|(entry, received)| (entry, *received)) }

    // --- [REQUESTS]

    pub(crate) fn reservations(&self) -> impl Iterator<Item = Uuid> { self.open().filter(|(entry, _)| matches!(entry.event, Event::Reservation { .. })).map(|(entry, _)| entry.request).dedup() }

    pub(crate) fn reservation(&self, archive: &ArchiveId) -> Option<Uuid> {
        let is_reserving = |entry: &Entry| match &entry.event {
            Event::Reservation { extent: Extent::Subject, .. } => true,
            Event::Reservation { extent: Extent::Archive, archive: reserved } => reserved.overlaps(archive),
            Event::Succession { archive: deleted, successor } => *successor == archive.id && self.archives.contains_key(&deleted.id),
            Event::Deletion { .. } | Event::Lease { .. } | Event::Rehearsal { .. } | Event::Closing => false,
        };
        self.open().find(|(entry, _)| is_reserving(entry)).map(|(entry, _)| entry.request)
    }

    pub(crate) fn deletions(&self) -> impl Iterator<Item = (Uuid, &ArchiveId)> { self.open().filter_map(|(entry, _)| Some((entry.request, entry.deleted()?))) }

    pub(crate) fn leases(&self) -> impl Iterator<Item = (Uuid, Timestamp, SignedDuration)> {
        self.open().filter_map(|(entry, received)| if let Event::Lease { term, .. } = entry.event { Some((entry.request, received, term)) } else { None })
    }

    pub(crate) fn has_deleted(&self, id: Uuid) -> bool { self.entries.keys().filter_map(Entry::deleted).any(|deleted| deleted.id == id) }

    pub(crate) fn is_obsolete(&self, entry: &Entry) -> bool {
        match &entry.event {
            Event::Rehearsal { archive } => !self.archives.contains_key(&archive.id),
            Event::Reservation { .. } | Event::Deletion { .. } | Event::Succession { .. } | Event::Lease { .. } | Event::Closing => self.is_closed(entry.request),
        }
    }

    // --- [ARCHIVES]

    pub(crate) fn is_present(&self, archive: &ArchiveId) -> bool { !self.deletions().any(|(_, deleted)| deleted.overlaps(archive)) }

    pub(crate) fn is_rehearsed(&self, archive: &Archive) -> bool { self.archives.contains_key(&archive.id) && self.entries.contains_key(&Entry::rehearsal(archive)) }

    pub(crate) fn proves(&self, archive: &Archive) -> bool { self.is_rehearsed(archive) && self.is_present(&archive.into()) }

    pub(crate) fn deletion(&self, archive: &Archive, newer: Option<&Archive>, now: Timestamp) -> Result<Event, Need> {
        let selected = ArchiveId::from(archive);
        let need = archive.hold.filter(|hold| hold.is_active(now)).map(Need::Held).or_else(|| self.reservation(&selected).map(|request| Need::Reserved { request }));
        let successor = newer.filter(|newer| newer.capture_order() > archive.capture_order() && self.proves(newer));
        match (need, successor) {
            (Some(need), _) => Err(need),
            (None, _) if !self.is_rehearsed(archive) => Ok(Event::Deletion { archive: selected }),
            (None, Some(newer)) => Ok(Event::Succession { archive: selected, successor: newer.id }),
            (None, None) => Err(Need::Proven),
        }
    }

    // --- [ADMISSION]

    pub(crate) fn require_present(&self, archive: &ArchiveId) -> Result<(), RepositoryError> { self.refuse_deleted(archive.id, |deleted| deleted.overlaps(archive)) }

    pub(crate) fn refuse_deleted(&self, id: Uuid, is_selected: impl Fn(&ArchiveId) -> bool) -> Result<(), RepositoryError> {
        self.deletions().find(|(_, deleted)| is_selected(deleted)).map_or(Ok(()), |(request, _)| Err(Problem::Deleting { request }.of(&self.subject, id)))
    }

    pub(crate) fn admit(&self, Entry { request, event }: &Entry, received: Timestamp) -> Result<(), RepositoryError> {
        let subject = || self.subject.clone();
        match event {
            Event::Lease { renewal, .. } => {
                let own = self.leases().filter(|(by, ..)| by == request);
                let is_continuous = own.tuple_windows().all(|((_, former, term), (_, next, _))| next.duration_since(former) < term);
                (is_continuous && !self.is_closed(*request)).ok_or_else(|| RepositoryError::Lapsed { subject: subject(), source: None })?;
                match self.leases().find(|(by, began, term)| by != request && received.duration_since(*began) < *term) {
                    Some((request, ..)) if *renewal == 0 => Err(RepositoryError::Leased { subject: subject(), request }),
                    Some(_) | None => Ok(()),
                }
            }
            _ if self.is_closed(*request) => Err(RepositoryError::Released { subject: subject(), request: *request }),
            Event::Reservation { archive, .. } | Event::Rehearsal { archive } => self.require_present(archive),
            Event::Deletion { archive } | Event::Succession { archive, .. } =>
                self.reservation(archive).map_or(Ok(()), |request| Err(Problem::Needed(Need::Reserved { request }).of(&self.subject, archive.id))),
            Event::Closing => Ok(()),
        }
    }
}
