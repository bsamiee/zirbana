use core::fmt::Display;
use std::collections::{BTreeMap, BTreeSet};

use itertools::chain;
use uuid::Uuid;

use super::moves::{Obstacle, Step};
use super::schema::{Contents, Installation, QueueDefinition, QueueLocation, Stage, StoredQueue};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Reading<'reading> {
    pub installed: Result<Option<&'reading Installation>, &'reading BTreeSet<String>>,
    pub is_leaving: bool = false,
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
    declared: Vec<(&'reading QueueDefinition, &'reading Key)>,
    origins: BTreeMap<Uuid, &'reading Key>,
    names: BTreeMap<String, &'reading Key>,
}

impl<'reading, Key: Ord + Display> Databases<'reading, Key> {
    pub fn new(
        readings: impl IntoIterator<Item = (&'reading Key, Reading<'reading>)>,
        declared: impl IntoIterator<Item = (&'reading Key, impl IntoIterator<Item = &'reading QueueDefinition>)>,
    ) -> Self {
        let readings = readings.into_iter().collect::<BTreeMap<_, _>>();
        let declared = declared.into_iter().flat_map(|(key, queues)| queues.into_iter().map(move |queue| (queue, key))).collect::<Vec<_>>();
        let origins = readings.iter().filter_map(|(&key, reading)| Some((reading.installed.ok()??.origin, key))).collect();
        let names = chain!(readings.keys().copied(), declared.iter().map(|&(_, key)| key)).map(|key| (key.to_string(), key)).collect();
        Self { readings, declared, origins, names }
    }

    // --- [READINGS]

    fn installation(&self, key: &Key) -> Option<&'reading Installation> { self.readings.get(key)?.installed.ok()? }
    fn installations(&self) -> impl Iterator<Item = (&'reading Key, &'reading Installation)> { self.readings.iter().filter_map(|(&key, reading)| Some((key, reading.installed.ok()??))) }
    fn queues(&self) -> impl Iterator<Item = (&'reading Key, &'reading StoredQueue)> {
        self.installations().flat_map(|(key, installation)| installation.queues.values().map(move |queue| (key, queue)))
    }
    fn queues_in(&self, key: &Key) -> impl Iterator<Item = &'reading StoredQueue> { self.installation(key).into_iter().flat_map(|installation| installation.queues.values()) }

    fn rows(&self, queue: &str) -> impl Iterator<Item = (&'reading Key, &'reading Installation, &'reading StoredQueue)> {
        self.installations().filter_map(move |(key, installation)| Some((key, installation, installation.queues.get(queue)?)))
    }

    fn destination(&self, queue: &QueueDefinition) -> Option<&'reading Key> { self.names.get(queue.destination()?).copied() }
    fn is_partly_unread(&self) -> bool { self.readings.values().any(|reading| !reading.is_leaving && reading.installed.is_err()) }

    // --- [TRANSFERS]

    pub fn transfers(&self) -> impl Iterator<Item = (&'reading QueueDefinition, &'reading Key, Transfer<'reading, Key>)> {
        self.homes().map(|(queue, home)| (queue, home, self.transfer(&queue.name, queue.is_stream(), home)))
    }

    pub fn transfer(&self, queue: &str, is_stream: bool, home: &'reading Key) -> Transfer<'reading, Key> {
        match (self.open_move(queue, is_stream), self.unread(queue, home)) {
            (_, unread) if unread.contains(&home) => Transfer::Withheld { unread },
            (Some(Ok((ends, next))), _) => self.moving(queue, ends, next, home),
            (Some(Err(database)), unread) if unread.is_empty() => Transfer::Orphaned { database },
            (Some(Err(_)), unread) => Transfer::Withheld { unread },
            (None, unread) => self.placed(queue, is_stream, home, unread),
        }
    }

    fn homes(&self) -> impl Iterator<Item = (&'reading QueueDefinition, &'reading Key)> { self.declared.iter().copied().filter(|(queue, _)| queue.storage().is_some()) }
    fn home(&self, queue: &str) -> Option<&'reading Key> { self.homes().find(|(stored, _)| stored.name == queue).map(|(_, home)| home) }

    fn unread(&self, queue: &str, home: &Key) -> Vec<&'reading Key> {
        let is_unlocated = self.rows(queue).any(|(_, _, stored)| match stored.stage {
            Stage::Serving => false,
            Stage::Sending(receiver) => receiver.is_some_and(|receiver| !self.origins.contains_key(&receiver) && self.store_of(queue, receiver).is_none()),
            Stage::Reserved(peer) | Stage::Frozen(peer) | Stage::Closing(peer) | Stage::Arrived(peer) => !self.origins.contains_key(&peer),
        });
        let unread = self.readings.iter().filter(|(key, reading)| reading.installed.is_err_and(|stores| is_unlocated || **key == home || stores.contains(queue)));
        unread.map(|(&key, _)| key).collect()
    }

    // --- [MOVES]

    fn open_move(&self, queue: &str, is_stream: bool) -> Option<Result<([&'reading Key; 2], Result<Step, Obstacle>), &'reading Key>> {
        let located = |origin: Uuid| self.origins.get(&origin).copied();
        let successor = |origin: Uuid, id: Uuid| self.stores(queue).find(|(_, _, stored)| stored.former.get(&origin) == Some(&id)).map(|(key, ..)| key);
        let moves = self.rows(queue).filter_map(|(key, installation, stored)| {
            let (from, to) = match stored.stage {
                Stage::Sending(_) | Stage::Serving => return None,
                Stage::Reserved(source) | Stage::Arrived(source) => (located(source), Some(key)),
                Stage::Closing(target) | Stage::Frozen(target) => (Some(key), successor(installation.origin, stored.route).or_else(|| located(target))),
            };
            Some(from.zip(to).map(|(from, to)| ([from, to], self.next(queue, is_stream, [from, to]))).ok_or(key))
        });
        moves.min_by_key(|open| (open.is_err(), open.is_ok_and(|(_, next)| next.is_err())))
    }

    fn next(&self, queue: &str, is_stream: bool, [from, to]: [&Key; 2]) -> Result<Step, Obstacle> { Step::next(queue, is_stream, self.end(from), self.end(to)) }

    fn end(&self, key: &Key) -> &'reading Installation { self.installation(key).unwrap_or(const { &Installation { origin: Uuid::nil(), queues: BTreeMap::new(), .. } }) }

    fn moving(&self, queue: &str, [from, to]: [&'reading Key; 2], next: Result<Step, Obstacle>, home: &Key) -> Transfer<'reading, Key> {
        let former = [from, to].map(|end| self.end(end).receiver(queue).former);
        let is_former = |receiver: Uuid| self.origins.get(&receiver) == Some(&from) || former.iter().any(|former| former.contains(&receiver));
        let senders = self.rows(queue).filter(|(key, _, stored)| *key != from && *key != to && stored.receiver().is_some_and(is_former));
        let has_left = matches!(next, Ok(Step::Withdraw(_) | Step::Release(_) | Step::Open | Step::Settled) | Err(Obstacle::NotStored));
        let (holder, obstacle) = (if has_left { to } else { from }, next.err().filter(|_| to == home));
        Transfer::Move { from, to, senders: senders.map(|(key, ..)| key).collect(), holder, obstacle }
    }

    // --- [STORES]

    fn stores(&self, queue: &str) -> impl Iterator<Item = (&'reading Key, &'reading Installation, &'reading StoredQueue)> { self.rows(queue).filter(|(_, _, stored)| stored.stage == Stage::Serving) }

    fn store_of(&self, queue: &str, receiver: Uuid) -> Option<&'reading Key> {
        let own = self.stores(queue).find(|(_, installation, _)| installation.origin == receiver);
        own.or_else(|| self.stores(queue).find(|(_, _, stored)| stored.former.contains_key(&receiver))).map(|(key, ..)| key)
    }

    fn placed(&self, queue: &str, is_stream: bool, home: &'reading Key, unread: Vec<&'reading Key>) -> Transfer<'reading, Key> {
        let reached = |receiver: Uuid| self.store_of(queue, receiver).or_else(|| self.origins.get(&receiver).copied().filter(|&database| database == home));
        let sent = self.rows(queue).filter(|(_, _, stored)| stored.holds(Contents::Records)).filter_map(|(sender, _, stored)| Some((sender, reached(stored.receiver()?))));
        let sent = sent.filter(|&(_, store)| store != Some(home)).collect::<Vec<_>>();
        let is_in_use = |key: &Key, stored: &StoredQueue| stored.holds(Contents::Records) || sent.iter().any(|&(_, store)| store == Some(key));
        let used = self.stores(queue).filter(|(key, _, stored)| is_in_use(key, stored)).map(|(key, ..)| key).collect::<Vec<_>>();
        let lost = sent.iter().filter(|(_, store)| store.is_none()).map(|&(sender, _)| sender).collect::<Vec<_>>();
        match (used.as_slice(), lost.as_slice()) {
            (&[store], []) if store == home => Transfer::Settled,
            _ if !unread.is_empty() => Transfer::Withheld { unread },
            ([_, _, ..], _) => Transfer::Divided { stores: used },
            (_, [_, ..]) => Transfer::Lost { senders: lost },
            (&[from], []) => self.moving(queue, [from, home], self.next(queue, is_stream, [from, home]), home),
            ([], []) if self.stores(queue).any(|(key, ..)| key == home) => Transfer::Settled,
            ([], []) => Transfer::New,
        }
    }

    // --- [DEFINITIONS]

    pub fn definitions(&self, key: &Key) -> Vec<QueueDefinition> {
        let moving = self.transfers().filter(|(.., transfer)| !matches!(transfer, Transfer::New | Transfer::Settled)).map(|(queue, ..)| queue.name.as_str()).collect::<BTreeSet<_>>();
        let declared = self.declared.iter().filter(|(queue, database)| *database == key && !moving.contains(queue.name.as_str())).map(|(queue, _)| self.addressed(queue));
        let staying = self.queues_in(key).filter(|queue| !queue.is_retired && !queue.is_moving() && moving.contains(queue.definition.name.as_str()));
        declared.chain(staying.map(|queue| queue.definition.clone())).collect()
    }

    pub fn receives(&self, key: &Key) -> bool {
        let stored = self.queues_in(key).filter(|queue| queue.is_stored()).map(|queue| queue.definition.name.as_str()).collect::<BTreeSet<_>>();
        let is_sent = |(_, queue): (&Key, &StoredQueue)| queue.is_publishing() && stored.contains(queue.definition.name.as_str()) && self.destination(&queue.definition) == Some(key);
        self.homes().any(|(_, home)| home == key) || self.queues().any(is_sent) || !stored.is_empty() && self.is_partly_unread()
    }

    fn addressed(&self, queue: &QueueDefinition) -> QueueDefinition {
        let QueueLocation::Remote { is_stream, .. } = queue.location else { return queue.clone() };
        let home = self.home(&queue.name);
        let receiver = home.and_then(|home| self.installation(home)).map(|installation| installation.receiver(&queue.name));
        QueueDefinition { location: QueueLocation::Remote { destination: home.map(ToString::to_string), receiver, is_stream }, ..queue.clone() }
    }

    // --- [RELAYS]

    pub fn destinations(&self, key: &Key) -> BTreeSet<&'reading Key> { chain!(self.declared_routes(), self.recorded_routes()).filter(|[from, _]| *from == key).map(|[_, to]| to).collect() }
    pub fn senders(&self, key: &Key) -> BTreeSet<&'reading Key> { chain!(self.declared_routes(), self.recorded_routes()).filter(|[_, to]| *to == key).map(|[from, _]| from).collect() }
    pub fn sends(&self, key: &Key, to: &Key) -> bool { self.declared_routes().any(|route| route == [key, to]) }

    pub fn needs_relay(&self, key: &Key) -> bool {
        let is_kept = |queue: &StoredQueue| queue.holds(Contents::Work) || queue.holds(Contents::Expiring) || !queue.is_stored() && queue.holds(Contents::Records);
        self.declared.iter().any(|(_, database)| *database == key) || self.queues_in(key).any(is_kept)
    }

    fn declared_routes(&self) -> impl Iterator<Item = [&'reading Key; 2]> {
        let sending = self.declared.iter().filter(|(queue, _)| queue.storage().is_none());
        sending.filter_map(|(queue, from)| Some([*from, self.home(&queue.name)?])).filter(|route| self.is_reached(route))
    }

    fn recorded_routes(&self) -> impl Iterator<Item = [&'reading Key; 2]> {
        let sending = self.queues().filter(|(_, queue)| !queue.is_stored() && (!queue.is_retired || queue.holds(Contents::Records)));
        sending.filter_map(|(from, queue)| Some([from, self.destination(&queue.definition)?])).filter(|route| self.is_reached(route))
    }

    fn is_reached(&self, [from, to]: &[&Key; 2]) -> bool { from != to && self.readings.get(to).is_none_or(|reading| !reading.is_leaving || matches!(reading.installed, Ok(Some(_)))) }

    // --- [DEPARTURES]

    pub fn awaited(&self) -> BTreeSet<&'reading Key> {
        let left = self.transfers().filter_map(|(.., transfer)| if let Transfer::Move { from, .. } = transfer { Some(from) } else { None });
        let sent = self.queues().filter(|(_, queue)| queue.holds(Contents::Undelivered));
        let is_open = |key: &Key| self.queues_in(key).any(|queue| queue.is_moving() || queue.holds(Contents::Undelivered) && !self.destinations(key).is_empty());
        let needed = left.chain(sent.filter_map(|(_, queue)| self.destination(&queue.definition))).chain(self.readings.keys().copied().filter(|key| is_open(key))).collect::<BTreeSet<_>>();
        let (is_unread, leaving) = (self.is_partly_unread(), self.readings.iter().filter(|(_, reading)| reading.is_leaving));
        leaving.filter(|(key, reading)| is_unread && matches!(reading.installed, Ok(Some(_))) || needed.contains(*key)).map(|(&key, _)| key).collect()
    }

    pub fn drained(&self) -> BTreeSet<&'reading Key> {
        let receivers = self.queues().filter(|(_, queue)| !queue.is_retired).filter_map(|(_, queue)| queue.receiver()).collect::<BTreeSet<_>>();
        let has_left = |queue: &StoredQueue| queue.is_drained() && queue.receiver().is_some();
        let is_left = |installation: &Installation| !installation.queues.is_empty() && installation.queues.values().all(has_left) && !receivers.contains(&installation.origin);
        let is_read = self.readings.values().all(|reading| reading.installed.is_ok());
        self.installations().filter(|(_, installation)| is_read && is_left(installation)).map(|(key, _)| key).collect()
    }
}
