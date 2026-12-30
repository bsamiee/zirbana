use core::iter::once;
use core::ops::RangeInclusive;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Itertools, chain};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, types::Json};
use uuid::Uuid;

use super::schema::Schema;
use crate::JobsError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROGRESS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct RelayProgress {
    pub origin: Uuid,
    pub stored: BTreeMap<String, BTreeSet<Uuid>>,
    pub frozen: BTreeSet<String>,
    pub incoming: BTreeMap<Uuid, BTreeMap<String, Receipts>>,
    pub outgoing: BTreeMap<String, Outgoing>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
pub struct Receipts {
    pub accepted: i64,
    pub pruned: i64,
    pub positions: Vec<[i64; 2]>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
pub struct Outgoing {
    pub receiver: Option<Uuid>,
    pub pruned: i64,
    pub pruned_accepted: i64,
    pub pending: Option<i64>,
    pub positions: Vec<[i64; 2]>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct SentMessage {
    pub id: Uuid,
    pub queue: String,
    pub position: i64,
}

impl RelayProgress {
    fn holds(&self, queue: &str) -> bool { self.stored.contains_key(queue) || self.frozen.contains(queue) }

    fn receipts(&self, sender: &Uuid, queue: &str) -> Option<&Receipts> { self.incoming.get(sender)?.get(queue) }
}

impl Outgoing {
    fn last(&self) -> i64 { self.positions.last().map_or(self.pruned, |&[_, last]| last.max(self.pruned)) }

    fn is_unused(&self) -> bool { self.last() == 0 }
}

impl Receipts {
    fn unsent_by(&self, sent: Option<&Outgoing>) -> Vec<RangeInclusive<i64>> {
        let unused = Outgoing::default();
        let sent = sent.unwrap_or(&unused);
        let forgotten = Some(sent.last() + 1..=self.pruned).filter(|positions| !positions.is_empty());
        let held = self.positions.iter().flat_map(|&[first, last]| {
            let first = first.max(sent.pruned + 1);
            let next = sent.positions.partition_point(|&[_, end]| end < first);
            let covering = sent.positions.iter().skip(next).take_while(move |&&[start, _]| start <= last);
            let starts = chain!(once(first), covering.clone().map(|&[_, end]| end + 1));
            let ends = chain!(covering.map(|&[start, _]| start - 1), once(last));
            starts.zip(ends).map(|(start, end)| start..=end).filter(|positions| !positions.is_empty())
        });
        chain!(forgotten, held).collect()
    }
}

// --- [DATABASES]

#[derive(Debug, Clone)]
pub enum Participant<'copy> {
    Serving(RelayProgress),
    Restored { former: Option<RelayProgress>, copy: Option<&'copy RelayProgress> },
}

impl Participant<'_> {
    const fn live(&self) -> Option<&RelayProgress> {
        match self {
            Self::Serving(progress) => Some(progress),
            Self::Restored { former, .. } => former.as_ref(),
        }
    }

    const fn proposed(&self) -> Option<&RelayProgress> {
        match self {
            Self::Serving(progress) => Some(progress),
            Self::Restored { copy, .. } => *copy,
        }
    }

    const fn is_restored(&self) -> bool {
        match self {
            Self::Serving(_) => false,
            Self::Restored { .. } => true,
        }
    }

    fn origins(&self) -> impl Iterator<Item = Uuid> { chain!(self.live(), self.proposed()).map(|progress| progress.origin).dedup() }

    fn receives(&self, queue: &str, receiver: &Uuid) -> bool {
        chain!(self.live(), self.proposed()).any(|progress| progress.origin == *receiver || progress.stored.get(queue).is_some_and(|former| former.contains(receiver)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Conflict<'databases, Key> {
    #[display("the archive holds {queue}, which is stored in {home} now")]
    Elsewhere { queue: &'databases str, home: &'databases Key },
    #[display("the archive was taken before {queue} was stored in this database")]
    Missing { queue: &'databases str },
    #[display("{sender} no longer has messages for {queue} that the archive lacks")]
    Lost { queue: &'databases str, sender: &'databases Key },
    #[display("{receiver} no longer knows whether it accepted messages for {queue} that the archive would send again")]
    Unrecognized { queue: &'databases str, receiver: &'databases Key },
    #[display("{receiver} accepted messages for {queue} that the archive never sent ({})", positions.iter().map(|positions| format!("{} to {}", positions.start(), positions.end())).join(", "))]
    Unsent { queue: &'databases str, receiver: &'databases Key, positions: Vec<RangeInclusive<i64>> },
    #[display("nobody read the database that receives {queue}")]
    UnreadReceiver { queue: &'databases str },
    #[display("nobody read the database {sender}, whose messages the archive lacks")]
    UnreadSender { sender: Uuid },
}

struct Exchange<'databases, 'copy, Key> {
    databases: &'databases BTreeMap<Key, Participant<'copy>>,
    origins: BTreeMap<Uuid, (&'databases Key, &'databases Participant<'copy>)>,
    homes: BTreeMap<&'databases str, &'databases Key>,
}

impl<'databases, 'copy, Key: Ord> Exchange<'databases, 'copy, Key> {
    fn new(databases: &'databases BTreeMap<Key, Participant<'copy>>, declared: &'databases BTreeMap<String, Key>) -> Self {
        let origins = databases.iter().flat_map(|(key, participant)| participant.origins().map(move |origin| (origin, (key, participant)))).collect();
        let live = databases.iter().filter_map(|(key, participant)| participant.live().map(|progress| (key, progress)));
        let frozen = live.clone().flat_map(|(key, progress)| progress.frozen.iter().map(move |queue| (queue.as_str(), key)));
        let stored = live.flat_map(|(key, progress)| progress.stored.keys().map(move |queue| (queue.as_str(), key)));
        let homes = chain!(declared.iter().map(|(queue, key)| (queue.as_str(), key)), frozen, stored).collect();
        Self { databases, origins, homes }
    }

    fn moved(&self, key: &'databases Key, participant: &'databases Participant<'copy>) -> impl Iterator<Item = (&'databases Key, Conflict<'databases, Key>)> {
        let restored = participant.is_restored().then(|| participant.proposed());
        let copy = restored.flatten();
        let elsewhere = copy.into_iter().flat_map(|copy| chain!(copy.stored.keys(), &copy.frozen)).filter_map(move |queue| {
            let home = *self.homes.get(queue.as_str())?;
            (home != key).then_some((key, Conflict::Elsewhere { queue, home }))
        });
        let is_receiving = move |queue: &str| {
            let sends = |sender: &Participant<'_>| sender.proposed().and_then(|progress| progress.outgoing.get(queue)).filter(|sent| !sent.is_unused()).and_then(|sent| sent.receiver);
            self.databases.values().filter_map(sends).any(|receiver| participant.receives(queue, &receiver))
        };
        let missing = self.homes.iter().filter(move |&(queue, &home)| {
            restored.is_some() && home == key && !copy.is_some_and(|copy| copy.holds(queue)) && (participant.live().is_some_and(|live| live.holds(queue)) || is_receiving(queue))
        });
        chain!(elsewhere, missing.map(move |(&queue, _)| (key, Conflict::Missing { queue })))
    }

    fn sent(&self, key: &'databases Key, participant: &'databases Participant<'copy>) -> impl Iterator<Item = (&'databases Key, Conflict<'databases, Key>)> {
        let outgoing = participant.proposed().into_iter().flat_map(|progress| progress.outgoing.iter().map(move |(queue, sent)| (progress.origin, queue.as_str(), sent)));
        outgoing
            .filter(|(.., sent)| !sent.is_unused())
            .flat_map(move |(origin, queue, sent)| {
                let home = match self.homes.get(queue) {
                    Some(home) => self.databases.get_key_value(*home),
                    None => sent.receiver.and_then(|receiver| self.origins.get(&receiver).copied()),
                };
                match home {
                    None => [participant.is_restored().then_some((key, Conflict::UnreadReceiver { queue })), None],
                    Some((_, receiving)) if !participant.is_restored() && !receiving.is_restored() => [None, None],
                    Some((receiver, receiving)) => {
                        let receipts = receiving.proposed().and_then(|progress| progress.receipts(&origin, queue));
                        let is_lost = receiving.is_restored()
                            && sent.receiver.is_some_and(|expected| receiving.receives(queue, &expected))
                            && sent.pruned_accepted > receipts.map_or(0, |receipts| receipts.accepted);
                        let is_unrecognized = sent.pending.is_some_and(|pending| pending <= receipts.map_or(0, |receipts| receipts.pruned));
                        [is_lost.then_some((receiver, Conflict::Lost { queue, sender: key })), is_unrecognized.then_some((key, Conflict::Unrecognized { queue, receiver }))]
                    }
                }
            })
            .flatten()
    }

    fn received(&self, key: &'databases Key, participant: &'databases Participant<'copy>) -> impl Iterator<Item = (&'databases Key, Conflict<'databases, Key>)> {
        let progress = participant.proposed();
        let incoming = progress.into_iter().flat_map(|progress| &progress.incoming).filter_map(|(origin, incoming)| Some((origin, incoming, *self.origins.get(origin)?)));
        let unsent = incoming.filter(|(.., (_, sending))| participant.is_restored() || sending.is_restored()).flat_map(move |(origin, incoming, (sender, sending))| {
            let copy = sending.proposed().filter(|copy| copy.origin == *origin);
            incoming.iter().filter_map(move |(queue, receipts)| {
                let positions = receipts.unsent_by(copy.and_then(|copy| copy.outgoing.get(queue)));
                (!positions.is_empty()).then_some((sender, Conflict::Unsent { queue, receiver: key, positions }))
            })
        });
        let former = participant.is_restored().then(|| participant.live()).flatten();
        let unread = former.into_iter().flat_map(|former| &former.incoming).filter(move |&(origin, incoming)| {
            let is_newer = |(queue, receipts): (&String, &Receipts)| receipts.accepted > progress.and_then(|progress| progress.receipts(origin, queue)).map_or(0, |copied| copied.accepted);
            !self.origins.contains_key(origin) && incoming.iter().any(is_newer)
        });
        chain!(unsent, unread.map(move |(&sender, _)| (key, Conflict::UnreadSender { sender })))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn conflicts<'databases, Key: Ord>(databases: &'databases BTreeMap<Key, Participant<'_>>, homes: &'databases BTreeMap<String, Key>) -> Vec<(&'databases Key, Conflict<'databases, Key>)> {
    let exchange = &Exchange::new(databases, homes);
    databases.iter().flat_map(|(key, participant)| chain!(exchange.moved(key, participant), exchange.sent(key, participant), exchange.received(key, participant))).collect()
}

impl Schema {
    #[must_use]
    pub fn relay_progress_statement(&self) -> String { self.sql(include_str!("restoration.sql")).as_str().to_owned() }

    #[must_use]
    pub fn sent_since_statement(&self, transactions: &[u32]) -> String {
        const SENT: &str = "
            select json_build_object('id', o.id, 'queue', o.queue, 'position', o.position) from jobs.outbox o
            where age(o.xmin) <= (select max(age(oldest)) from unnest('{transactions}'::xid[]) oldest) order by o.position";
        self.sql(SENT).as_str().replace("transactions", &transactions.iter().join(","))
    }

    pub async fn known_messages(&self, connection: &mut PgConnection, owner: Option<&str>, origin: Uuid, messages: &[Uuid]) -> Result<Option<BTreeSet<Uuid>>, JobsError> {
        const KNOWN: &str = "
            select o.id from jobs.outbox o cross join jobs.installation i where o.id = any($1) and i.origin = $2
            union select r.id from jobs.inbox r where r.id = any($1) and r.origin = $2";
        let known = async |connection: &mut PgConnection| Ok(sqlx::query_scalar::<_, Uuid>(self.sql(KNOWN)).bind(messages).bind(origin).fetch_all(connection).await?.into_iter().collect());
        Ok(self.read(connection, owner, known).await?.contents())
    }

    pub async fn relay_progress(&self, connection: &mut PgConnection, owner: Option<&str>) -> Result<Option<RelayProgress>, JobsError> {
        let progress = async |connection: &mut PgConnection| {
            let Json(progress) = sqlx::query_scalar(self.sql(include_str!("restoration.sql"))).fetch_one(connection).await?;
            Ok(progress)
        };
        Ok(self.read(connection, owner, progress).await?.contents())
    }
}
