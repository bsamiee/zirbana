use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;

use super::moves::Step;
use super::schema::{Contents, Installation, Residence, StoredQueue};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [READINGS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading<'reading> {
    Read(&'reading Installation),
    Unread { stores: &'reading BTreeSet<String> },
}

// --- [TRANSFERS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transfer<'reading, Key> {
    New,
    Settled,
    Move { from: &'reading Key, senders: Vec<&'reading Key> },
    Unfinished { from: &'reading Key, to: &'reading Key, senders: Vec<&'reading Key> },
    Withheld { unread: Vec<&'reading Key> },
    Divided { stores: Vec<&'reading Key> },
    Lost { senders: Vec<&'reading Key> },
    Orphaned { database: &'reading Key },
}

#[derive(Debug, Clone)]
pub struct Databases<'reading, Key> {
    readings: BTreeMap<&'reading Key, Reading<'reading>>,
    origins: BTreeMap<Uuid, &'reading Key>,
}

impl<'reading, Key: Ord> FromIterator<(&'reading Key, Reading<'reading>)> for Databases<'reading, Key> {
    fn from_iter<Readings: IntoIterator<Item = (&'reading Key, Reading<'reading>)>>(readings: Readings) -> Self {
        let readings = readings.into_iter().collect::<BTreeMap<_, _>>();
        let origins = readings.iter().filter_map(|(&key, reading)| match reading {
            Reading::Read(installation) => Some((installation.origin, key)),
            Reading::Unread { .. } => None,
        });
        let origins = origins.collect();
        Self { readings, origins }
    }
}

impl<'reading, Key: Ord> Databases<'reading, Key> {
    #[must_use]
    pub fn transfer(&self, queue: &str, home: &'reading Key) -> Transfer<'reading, Key> {
        match (self.open_move(queue), self.unread(queue, home)) {
            (_, unread) if unread.contains(&home) => Transfer::Withheld { unread },
            (Some(Ok([from, to])), _) => self.moving(queue, [from, to], home),
            (Some(Err(database)), unread) if unread.is_empty() => Transfer::Orphaned { database },
            (Some(Err(_)), unread) => Transfer::Withheld { unread },
            (None, unread) => self.placed(queue, home, unread),
        }
    }

    fn installation(&self, key: &Key) -> Option<&'reading Installation> {
        match *self.readings.get(key)? {
            Reading::Read(installation) => Some(installation),
            Reading::Unread { .. } => None,
        }
    }

    fn rows(&self, queue: &str) -> impl Iterator<Item = (&'reading Key, &'reading Installation, &'reading StoredQueue)> {
        self.readings.keys().filter_map(move |&key| self.installation(key).and_then(|installation| Some((key, installation, installation.queues.get(queue)?))))
    }

    // --- [SILENCE]

    fn unread(&self, queue: &str, home: &Key) -> Vec<&'reading Key> {
        let is_unlocated = self.rows(queue).any(|(_, _, stored)| match &stored.residence {
            Residence::Stored { .. } | Residence::Remote { receiver: None, .. } => false,
            Residence::Remote { receiver: Some(receiver), .. } => !self.origins.contains_key(receiver) && self.store_of(queue, receiver).is_none(),
            Residence::Closing { target: peer, .. } | Residence::Frozen { target: peer, .. } | Residence::Reserved { source: peer, .. } | Residence::Copied { source: peer, .. } =>
                !self.origins.contains_key(peer),
        });
        let unread = self.readings.iter().filter(|(key, reading)| match reading {
            Reading::Read(_) => false,
            Reading::Unread { stores } => is_unlocated || **key == home || stores.contains(queue),
        });
        unread.map(|(&key, _)| key).collect()
    }

    // --- [MOVES]

    fn open_move(&self, queue: &str) -> Option<Result<[&'reading Key; 2], &'reading Key>> {
        let successor = |origin: &Uuid, id: &Uuid| self.stores(queue).find(|(_, _, stored)| stored.former.get(origin) == Some(id)).map(|(key, ..)| key);
        let moves = self.rows(queue).filter_map(|(key, installation, stored)| {
            let (from, to) = match &stored.residence {
                Residence::Reserved { source, .. } | Residence::Copied { source, .. } => (self.origins.get(source).copied(), Some(key)),
                Residence::Closing { id, target, .. } | Residence::Frozen { id, target, .. } => (Some(key), successor(&installation.origin, id).or_else(|| self.origins.get(target).copied())),
                Residence::Stored { .. } | Residence::Remote { .. } => return None,
            };
            Some(from.zip(to).map(<[_; 2]>::from).ok_or(key))
        });
        let is_ready = |[from, to]: [&Key; 2]| self.installation(from).zip(self.installation(to)).is_some_and(|(source, target)| Step::next(queue, source, target).is_ok());
        moves.min_by_key(|ends| (ends.is_err(), !ends.is_ok_and(is_ready)))
    }

    fn moving(&self, queue: &str, [from, to]: [&'reading Key; 2], home: &Key) -> Transfer<'reading, Key> {
        let is_former = |receiver: &Uuid| {
            let mut ends = self.rows(queue).filter(|(key, ..)| *key == from || *key == to);
            self.origins.get(receiver) == Some(&from) || ends.any(|(_, _, stored)| stored.former.contains_key(receiver))
        };
        let senders = self.rows(queue).filter(|(key, _, stored)| *key != from && *key != to && matches!(&stored.residence, Residence::Remote { receiver: Some(receiver), .. } if is_former(receiver)));
        let senders = senders.map(|(key, ..)| key).collect();
        if to == home { Transfer::Move { from, senders } } else { Transfer::Unfinished { from, to, senders } }
    }

    // --- [STORES]

    fn stores(&self, queue: &str) -> impl Iterator<Item = (&'reading Key, &'reading Installation, &'reading StoredQueue)> {
        self.rows(queue).filter(|(_, _, stored)| matches!(stored.residence, Residence::Stored { .. }))
    }

    fn store_of(&self, queue: &str, receiver: &Uuid) -> Option<&'reading Key> {
        let own = self.stores(queue).find(|(_, installation, _)| installation.origin == *receiver);
        own.or_else(|| self.stores(queue).find(|(_, _, stored)| stored.former.contains_key(receiver))).map(|(key, ..)| key)
    }

    fn placed(&self, queue: &str, home: &'reading Key, unread: Vec<&'reading Key>) -> Transfer<'reading, Key> {
        let reached = |receiver: &Uuid| self.store_of(queue, receiver).or_else(|| self.origins.get(receiver).copied().filter(|&database| database == home));
        let sent = self.rows(queue).filter(|(_, _, stored)| stored.holds(Contents::Records)).filter_map(|(sender, _, stored)| match &stored.residence {
            Residence::Remote { receiver: Some(receiver), .. } => Some((sender, reached(receiver))),
            Residence::Remote { receiver: None, .. } | Residence::Stored { .. } | Residence::Closing { .. } | Residence::Frozen { .. } | Residence::Reserved { .. } | Residence::Copied { .. } => None,
        });
        let sent = sent.filter(|&(_, store)| store != Some(home)).collect::<Vec<_>>();
        let is_in_use = |key: &Key, stored: &StoredQueue| stored.holds(Contents::Records) || sent.iter().any(|&(_, store)| store == Some(key));
        let used = self.stores(queue).filter(|(key, _, stored)| is_in_use(key, stored)).map(|(key, ..)| key).collect::<Vec<_>>();
        let lost = sent.iter().filter(|(_, store)| store.is_none()).map(|&(sender, _)| sender).collect::<Vec<_>>();
        match (used.as_slice(), lost.as_slice()) {
            (&[store], []) if store == home => Transfer::Settled,
            _ if !unread.is_empty() => Transfer::Withheld { unread },
            ([_, _, ..], _) => Transfer::Divided { stores: used },
            (_, [_, ..]) => Transfer::Lost { senders: lost },
            (&[from], []) if from != home => self.moving(queue, [from, home], home),
            ([] | [_], []) if self.stores(queue).any(|(key, ..)| key == home) => Transfer::Settled,
            ([] | [_], []) => Transfer::New,
        }
    }
}
