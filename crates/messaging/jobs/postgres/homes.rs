use core::fmt::Display;
use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;

use super::moves::{Obstacle, Step, holder};
use super::schema::{Contents, Installation, Installed, OpenMove, QueueDefinition, QueueLocation, StoredQueue};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Reading<'reading> {
    pub installed: Result<&'reading Installed, &'reading BTreeSet<String>>,
    pub is_leaving: bool = false,
}

impl<'reading> Reading<'reading> {
    fn installation(&self) -> Option<&'reading Installation> { self.installed.ok()?.contents() }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transfer<'reading, Key> {
    New,
    Settled,
    Move { from: &'reading Key, to: &'reading Key, senders: Vec<&'reading Key>, holder: &'reading Key, obstacle: Option<Obstacle> },
    Withheld { unread: Vec<&'reading Key> },
    Divided { stores: Vec<&'reading Key> },
    Lost { senders: Vec<&'reading Key> },
    Orphaned { database: &'reading Key },
}

#[derive(Debug, Clone)]
pub struct Databases<'reading, Key> {
    readings: BTreeMap<&'reading Key, Reading<'reading>>,
    declared: BTreeMap<&'reading Key, Vec<&'reading QueueDefinition>>,
    origins: BTreeMap<Uuid, &'reading Key>,
    names: BTreeMap<String, &'reading Key>,
}

impl<'reading, Key: Ord + Display> Databases<'reading, Key> {
    // --- [CONSTRUCTION]

    pub fn new(
        readings: impl IntoIterator<Item = (&'reading Key, Reading<'reading>)>,
        declared: impl IntoIterator<Item = (&'reading Key, impl IntoIterator<Item = &'reading QueueDefinition>)>,
    ) -> Self {
        let readings = readings.into_iter().collect::<BTreeMap<_, _>>();
        let declared = declared.into_iter().map(|(key, queues)| (key, queues.into_iter().collect())).collect::<BTreeMap<_, Vec<_>>>();
        let origins = readings.iter().filter_map(|(&key, reading)| Some((reading.installation()?.origin, key))).collect();
        let names = readings.keys().chain(declared.keys()).map(|&key| (key.to_string(), key)).collect();
        Self { readings, declared, origins, names }
    }

    // --- [READINGS]

    fn installation(&self, key: &Key) -> Option<&'reading Installation> { self.readings.get(key)?.installation() }

    fn installations(&self) -> impl Iterator<Item = (&'reading Key, &'reading Installation)> { self.readings.iter().filter_map(|(&key, reading)| Some((key, reading.installation()?))) }

    fn queues(&self, key: &Key) -> impl Iterator<Item = &'reading StoredQueue> { self.installation(key).into_iter().flat_map(|installation| installation.queues.values()) }

    fn rows(&self, queue: &str) -> impl Iterator<Item = (&'reading Key, &'reading Installation, &'reading StoredQueue)> {
        self.installations().filter_map(move |(key, installation)| Some((key, installation, installation.queues.get(queue)?)))
    }

    fn destination(&self, queue: &QueueDefinition) -> Option<&'reading Key> { self.names.get(queue.destination()?).copied() }

    fn is_partly_unread(&self) -> bool { self.readings.values().any(|reading| !reading.is_leaving && reading.installed.is_err()) }

    // --- [HOMES]

    fn homes(&self) -> impl Iterator<Item = (&'reading QueueDefinition, &'reading Key)> {
        let declared = self.declared.iter().flat_map(|(&key, queues)| queues.iter().map(move |&queue| (queue, key)));
        declared.filter(|(queue, _)| queue.storage().is_some())
    }

    fn home(&self, queue: &str) -> Option<&'reading Key> { self.homes().find(|(stored, _)| stored.name == queue).map(|(_, home)| home) }

    pub fn transfers(&self) -> impl Iterator<Item = (&'reading QueueDefinition, &'reading Key, Transfer<'reading, Key>)> {
        self.homes().map(|(queue, home)| {
            let is_other_kind = |from: &Key| self.queues(from).any(|stored| stored.definition.name == queue.name && stored.has_contents() && stored.definition.is_stream() != queue.is_stream());
            let transfer = match self.transfer(&queue.name, home) {
                Transfer::Move { from, to, senders, holder, .. } if to == home && is_other_kind(from) => Transfer::Move { from, to, senders, holder, obstacle: Some(Obstacle::OtherKind) },
                transfer => transfer,
            };
            (queue, home, transfer)
        })
    }

    pub fn transfer(&self, queue: &str, home: &'reading Key) -> Transfer<'reading, Key> {
        match (self.open_move(queue), self.unread(queue, home)) {
            (_, unread) if unread.contains(&home) => Transfer::Withheld { unread },
            (Some(Ok([from, to])), _) => self.moving(queue, [from, to], home),
            (Some(Err(database)), unread) if unread.is_empty() => Transfer::Orphaned { database },
            (Some(Err(_)), unread) => Transfer::Withheld { unread },
            (None, unread) => self.placed(queue, home, unread),
        }
    }

    fn unread(&self, queue: &str, home: &Key) -> Vec<&'reading Key> {
        let is_unlocated = self.rows(queue).any(|(_, _, stored)| match stored.moving {
            Some(OpenMove::Departing { target: peer, .. } | OpenMove::Arriving { source: peer, .. }) => !self.origins.contains_key(&peer),
            None => stored.definition.receiver().is_some_and(|receiver| !self.origins.contains_key(&receiver) && self.store_of(queue, receiver).is_none()),
        });
        let unread = self.readings.iter().filter(|(key, reading)| reading.installed.is_err_and(|stores| is_unlocated || **key == home || stores.contains(queue)));
        unread.map(|(&key, _)| key).collect()
    }

    // --- [MOVES]

    fn open_move(&self, queue: &str) -> Option<Result<[&'reading Key; 2], &'reading Key>> {
        let located = |origin: Uuid| self.origins.get(&origin).copied();
        let successor = |origin: Uuid, id: Uuid| self.stores(queue).find(|(_, _, stored)| stored.former.get(&origin) == Some(&id)).map(|(key, ..)| key);
        let moves = self.rows(queue).filter_map(|(key, installation, stored)| {
            let (from, to) = match stored.moving? {
                OpenMove::Arriving { source, .. } => (located(source), Some(key)),
                OpenMove::Departing { id, target } => (Some(key), successor(installation.origin, id).or_else(|| located(target))),
            };
            Some(from.zip(to).map(<[_; 2]>::from).ok_or(key))
        });
        let is_ready = |ends: [&Key; 2]| self.obstacle(queue, ends).is_none();
        moves.min_by_key(|ends| (ends.is_err(), !ends.is_ok_and(is_ready)))
    }

    fn obstacle(&self, queue: &str, ends: [&Key; 2]) -> Option<Obstacle> {
        let empty = Installation::default();
        let [source, target] = ends.map(|end| self.installation(end).unwrap_or(&empty));
        Step::next(queue, source, target).err()
    }

    fn moving(&self, queue: &str, [from, to]: [&'reading Key; 2], home: &Key) -> Transfer<'reading, Key> {
        let is_former = |receiver: Uuid| {
            let mut ends = self.rows(queue).filter(|(key, ..)| *key == from || *key == to);
            self.origins.get(&receiver) == Some(&from) || ends.any(|(_, _, stored)| stored.former.contains_key(&receiver))
        };
        let senders = self.rows(queue).filter(|(key, _, stored)| *key != from && *key != to && stored.definition.receiver().is_some_and(is_former));
        let empty = Installation::default();
        let holder = holder(queue, [from, to].map(|end| (end, self.installation(end).unwrap_or(&empty)))).unwrap_or(to);
        let obstacle = Some(to).filter(|to| *to == home).and_then(|to| self.obstacle(queue, [from, to]));
        Transfer::Move { from, to, senders: senders.map(|(key, ..)| key).collect(), holder, obstacle }
    }

    // --- [STORES]

    fn stores(&self, queue: &str) -> impl Iterator<Item = (&'reading Key, &'reading Installation, &'reading StoredQueue)> {
        self.rows(queue).filter(|(_, _, stored)| stored.is_stored() && stored.moving.is_none())
    }

    fn store_of(&self, queue: &str, receiver: Uuid) -> Option<&'reading Key> {
        let own = self.stores(queue).find(|(_, installation, _)| installation.origin == receiver);
        own.or_else(|| self.stores(queue).find(|(_, _, stored)| stored.former.contains_key(&receiver))).map(|(key, ..)| key)
    }

    fn placed(&self, queue: &str, home: &'reading Key, unread: Vec<&'reading Key>) -> Transfer<'reading, Key> {
        let reached = |receiver: Uuid| self.store_of(queue, receiver).or_else(|| self.origins.get(&receiver).copied().filter(|&database| database == home));
        let sent = self.rows(queue).filter(|(_, _, stored)| stored.holds(Contents::Records)).filter_map(|(sender, _, stored)| Some((sender, reached(stored.definition.receiver()?))));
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

    // --- [DEFINITIONS]

    pub fn definitions(&self, key: &Key) -> Vec<QueueDefinition> {
        let moving = self.transfers().filter(|(.., transfer)| !matches!(transfer, Transfer::New | Transfer::Settled)).map(|(queue, ..)| queue.name.as_str()).collect::<BTreeSet<_>>();
        let declared = self.declared.get(key).into_iter().flatten().filter(|queue| !moving.contains(queue.name.as_str())).map(|queue| self.addressed(queue));
        let staying = self.queues(key).filter(|queue| !queue.is_retired && queue.moving.is_none() && moving.contains(queue.definition.name.as_str()));
        declared.chain(staying.map(|queue| queue.definition.clone())).collect()
    }

    fn addressed(&self, queue: &QueueDefinition) -> QueueDefinition {
        let QueueLocation::Remote { is_stream, .. } = queue.location else { return queue.clone() };
        let home = self.home(&queue.name);
        let receiver = home.and_then(|home| self.installation(home)).map(|installation| installation.receiver(&queue.name));
        QueueDefinition { location: QueueLocation::Remote { destination: home.map(ToString::to_string), receiver, is_stream }, ..queue.clone() }
    }

    pub fn receives(&self, key: &Key) -> bool {
        let stored = self.queues(key).filter(|queue| queue.is_stored()).map(|queue| queue.definition.name.as_str()).collect::<BTreeSet<_>>();
        let is_sent = |queue: &StoredQueue| queue.is_publishing() && stored.contains(queue.definition.name.as_str()) && self.destination(&queue.definition) == Some(key);
        self.homes().any(|(_, home)| home == key) || self.installations().flat_map(|(_, installation)| installation.queues.values()).any(is_sent) || !stored.is_empty() && self.is_partly_unread()
    }

    // --- [RELAYS]

    pub fn destinations(&self, key: &Key) -> BTreeSet<&'reading Key> {
        let is_reached = |key: &Key| self.readings.get(key).is_none_or(|reading| !reading.is_leaving || reading.installation().is_some());
        let sent = self.queues(key).filter(|queue| !queue.is_stored() && (!queue.is_retired || queue.holds(Contents::Records)));
        self.forwarded(key).chain(sent.filter_map(|queue| self.destination(&queue.definition))).filter(|destination| *destination != key && is_reached(destination)).collect()
    }

    pub fn sends(&self, key: &Key, to: &Key) -> bool { self.forwarded(key).any(|home| home == to) }

    fn forwarded(&self, key: &Key) -> impl Iterator<Item = &'reading Key> {
        self.declared.get(key).into_iter().flatten().filter(|queue| queue.storage().is_none()).filter_map(|queue| self.home(&queue.name))
    }

    pub fn senders(&self, key: &Key) -> impl Iterator<Item = &'reading Key> {
        let known = self.readings.keys().chain(self.declared.keys()).copied().collect::<BTreeSet<_>>();
        known.into_iter().filter(move |sender| self.destinations(sender).contains(key))
    }

    pub fn needs_relay(&self, key: &Key) -> bool {
        let is_kept = |queue: &StoredQueue| queue.holds(Contents::Work) || queue.holds(Contents::Expiring) || !queue.is_stored() && queue.holds(Contents::Records);
        self.declared.contains_key(key) || self.queues(key).any(is_kept)
    }

    // --- [DEPARTURES]

    pub fn awaited(&self) -> BTreeSet<&'reading Key> {
        let left = self.transfers().filter_map(|(.., transfer)| if let Transfer::Move { from, .. } = transfer { Some(from) } else { None });
        let sent = self.installations().flat_map(|(_, installation)| installation.queues.values()).filter(|queue| queue.holds(Contents::Undelivered));
        let is_open = |key: &Key| self.queues(key).any(|queue| queue.moving.is_some() || queue.holds(Contents::Undelivered) && !self.destinations(key).is_empty());
        let needed = left.chain(sent.filter_map(|queue| self.destination(&queue.definition))).chain(self.readings.keys().copied().filter(|key| is_open(key))).collect::<BTreeSet<_>>();
        let (is_unread, leaving) = (self.is_partly_unread(), self.readings.iter().filter(|(_, reading)| reading.is_leaving));
        leaving.filter(|(key, reading)| is_unread && reading.installation().is_some() || needed.contains(*key)).map(|(&key, _)| key).collect()
    }

    pub fn drained(&self) -> BTreeSet<&'reading Key> {
        let queues = || self.installations().flat_map(|(_, installation)| installation.queues.values());
        let receivers = queues().filter(|queue| !queue.is_retired).filter_map(|queue| queue.definition.receiver()).collect::<BTreeSet<_>>();
        let has_left = |queue: &StoredQueue| queue.is_drained() && queue.definition.receiver().is_some();
        let is_left = |installation: &Installation| !installation.queues.is_empty() && installation.queues.values().all(has_left) && !receivers.contains(&installation.origin);
        let is_read = self.readings.values().all(|reading| reading.installed.is_ok());
        self.installations().filter(|(_, installation)| is_read && is_left(installation)).map(|(key, _)| key).collect()
    }
}
