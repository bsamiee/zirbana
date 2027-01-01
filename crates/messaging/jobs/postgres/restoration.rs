use core::iter::once;
use core::ops::RangeInclusive;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Itertools, chain};
use rangemap::RangeInclusiveSet;
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, types::Json};
use uuid::Uuid;

use super::ask;
use super::schema::{Installed, Schema};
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

impl RelayProgress {
    fn queues(&self) -> impl Iterator<Item = &str> { chain!(self.stored.keys(), &self.frozen).map(String::as_str) }
    fn former(&self) -> impl Iterator<Item = (&str, &Uuid)> { self.stored.iter().flat_map(|(queue, homes)| homes.iter().map(move |home| (queue.as_str(), home))) }
    fn receipts(&self, sender: &Uuid, queue: &str) -> Option<&Receipts> { self.incoming.get(sender)?.get(queue) }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
pub struct Receipts {
    pub accepted: i64,
    pub pruned: i64,
    pub positions: RangeInclusiveSet<i64>,
}

impl Receipts {
    fn unsent_by(&self, sent: Option<&Outgoing>) -> Vec<RangeInclusive<i64>> {
        let (last, mut known) = sent.map_or_default(|sent| (sent.last(), sent.positions.clone()));
        known.insert(0..=sent.map_or_default(|sent| sent.pruned));
        let received = chain!(once(last + 1..=self.pruned).filter(|positions| !positions.is_empty()), self.positions.iter().cloned());
        received.flat_map(|positions| known.gaps(&positions).collect::<Vec<_>>()).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
pub struct Outgoing {
    pub receiver: Option<Uuid>,
    pub pruned: i64,
    pub pruned_accepted: i64,
    pub pending: Option<i64>,
    pub positions: RangeInclusiveSet<i64>,
}

impl Outgoing {
    fn last(&self) -> i64 { self.positions.last().map_or(self.pruned, |positions| self.pruned.max(*positions.end())) }
    fn is_unused(&self) -> bool { self.last() == 0 }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct SentMessage {
    pub id: Uuid,
    pub queue: String,
    pub position: i64,
}

// --- [DATABASES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replacement {
    pub before: Option<RelayProgress>,
    pub after: Option<RelayProgress>,
}

#[derive(Clone, Copy)]
struct Participant<'progress> {
    before: Option<&'progress RelayProgress>,
    after: Option<&'progress RelayProgress>,
    is_replaced: bool,
}

impl<'progress> Participant<'progress> {
    fn states(&self) -> impl Iterator<Item = &'progress RelayProgress> + use<'progress> { chain!(self.before, self.after) }

    fn receives(&self, queue: &str, receiver: &Uuid) -> bool {
        self.states().any(|progress| progress.origin == *receiver || progress.stored.get(queue).is_some_and(|former| former.contains(receiver)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Conflict<'databases, Key> {
    #[display("the archive holds {queue}, which is stored in {home} now")]
    Elsewhere { queue: &'databases str, home: &'databases Key },
    #[display("the archive is older than the last arrival of {queue} in this database")]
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

struct Exchange<'databases, Key> {
    databases: BTreeMap<&'databases Key, Participant<'databases>>,
    origins: BTreeMap<Uuid, (&'databases Key, Participant<'databases>)>,
    homes: BTreeMap<&'databases str, &'databases Key>,
}

impl<'databases, Key: Ord> Exchange<'databases, Key> {
    fn new(replaced: &'databases BTreeMap<Key, Replacement>, serving: &'databases BTreeMap<Key, RelayProgress>, declared: &'databases BTreeMap<&'databases str, Key>) -> Self {
        let serving = serving.iter().map(|(key, progress)| (key, Participant { before: Some(progress), after: Some(progress), is_replaced: false }));
        let replaced = replaced.iter().map(|(key, Replacement { before, after })| (key, Participant { before: before.as_ref(), after: after.as_ref(), is_replaced: true }));
        let databases = chain!(serving, replaced).collect::<BTreeMap<_, _>>();
        let origins = databases.iter().flat_map(|(&key, &participant)| participant.states().map(move |progress| (progress.origin, (key, participant)))).collect();
        let current = databases.iter().filter_map(|(&key, participant)| Some((key, participant.before?)));
        let frozen = current.clone().flat_map(|(key, progress)| progress.frozen.iter().map(move |queue| (queue.as_str(), key)));
        let stored = current.flat_map(|(key, progress)| progress.stored.keys().map(move |queue| (queue.as_str(), key)));
        let homes = chain!(declared.iter().map(|(&queue, key)| (queue, key)), frozen, stored).collect();
        Self { databases, origins, homes }
    }

    fn replaced(&self, key: &'databases Key, participant: Participant<'databases>) -> impl Iterator<Item = (&'databases Key, Conflict<'databases, Key>)> {
        let Participant { before, after, .. } = participant;
        let elsewhere = after.into_iter().flat_map(RelayProgress::queues).filter_map(move |queue| {
            let home = *self.homes.get(queue)?;
            (home != key).then_some(Conflict::Elsewhere { queue, home })
        });
        let outgoing = self.databases.values().filter_map(|sender| sender.after).flat_map(|progress| &progress.outgoing).filter(|(_, sent)| !sent.is_unused());
        let received = outgoing.filter(|(queue, sent)| sent.receiver.is_some_and(|receiver| participant.receives(queue, &receiver))).map(|(queue, _)| queue.as_str());
        let arrived = chain!(before.into_iter().flat_map(RelayProgress::queues), received).collect::<BTreeSet<_>>();
        let kept = after.into_iter().flat_map(RelayProgress::queues).collect::<BTreeSet<_>>();
        let [current, archived] = [before, after].map(|state| state.into_iter().flat_map(RelayProgress::former).collect::<BTreeSet<_>>());
        let returned = (&current - &archived).into_iter().map(|(queue, _)| queue);
        let missing = chain!(&arrived - &kept, returned).filter(|queue| self.homes.get(queue) == Some(&key)).collect::<BTreeSet<_>>();
        let missing = missing.into_iter().map(|queue| Conflict::Missing { queue });
        let unread = before.into_iter().flat_map(|before| &before.incoming).filter(move |&(origin, incoming)| {
            let is_newer = |(queue, receipts): (&String, &Receipts)| receipts.accepted > after.and_then(|after| after.receipts(origin, queue)).map_or(0, |kept| kept.accepted);
            !self.origins.contains_key(origin) && incoming.iter().any(is_newer)
        });
        chain!(elsewhere, missing, unread.map(|(&sender, _)| Conflict::UnreadSender { sender })).map(move |conflict| (key, conflict))
    }

    fn sent(&self, key: &'databases Key, participant: Participant<'databases>) -> impl Iterator<Item = (&'databases Key, Conflict<'databases, Key>)> {
        let outgoing = participant.after.into_iter().flat_map(|progress| progress.outgoing.iter().map(move |(queue, sent)| (progress.origin, queue.as_str(), sent)));
        let conflicts = outgoing.filter(|(.., sent)| !sent.is_unused()).flat_map(move |(origin, queue, sent)| {
            let home = match self.homes.get(queue) {
                Some(home) => self.databases.get(home).map(|&receiving| (*home, receiving)),
                None => sent.receiver.and_then(|receiver| self.origins.get(&receiver).copied()),
            };
            match home {
                None => [participant.is_replaced.then_some((key, Conflict::UnreadReceiver { queue })), None],
                Some((_, receiving)) if !participant.is_replaced && !receiving.is_replaced => [None, None],
                Some((receiver, receiving)) => {
                    let [accepted, pruned] = receiving.after.and_then(|progress| progress.receipts(&origin, queue)).map_or([0; 2], |receipts| [receipts.accepted, receipts.pruned]);
                    let is_lost = receiving.is_replaced && sent.receiver.is_some_and(|expected| receiving.receives(queue, &expected)) && sent.pruned_accepted > accepted;
                    let is_unrecognized = sent.pending.is_some_and(|pending| pending <= pruned);
                    [is_lost.then_some((receiver, Conflict::Lost { queue, sender: key })), is_unrecognized.then_some((key, Conflict::Unrecognized { queue, receiver }))]
                }
            }
        });
        conflicts.flatten()
    }

    fn received(&self, key: &'databases Key, participant: Participant<'databases>) -> impl Iterator<Item = (&'databases Key, Conflict<'databases, Key>)> {
        let incoming = participant.after.into_iter().flat_map(|progress| &progress.incoming).filter_map(|(origin, incoming)| Some((origin, incoming, *self.origins.get(origin)?)));
        incoming.filter(move |(.., (_, sending))| participant.is_replaced || sending.is_replaced).flat_map(move |(origin, incoming, (sender, sending))| {
            let sent = sending.after.filter(|progress| progress.origin == *origin);
            incoming.iter().filter_map(move |(queue, receipts)| {
                let positions = receipts.unsent_by(sent.and_then(|progress| progress.outgoing.get(queue)));
                (!positions.is_empty()).then_some((sender, Conflict::Unsent { queue, receiver: key, positions }))
            })
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn conflicts<'databases, Key: Ord>(
    replaced: &'databases BTreeMap<Key, Replacement>,
    serving: &'databases BTreeMap<Key, RelayProgress>,
    homes: &'databases BTreeMap<&'databases str, Key>,
) -> Vec<(&'databases Key, Conflict<'databases, Key>)> {
    let exchange = &Exchange::new(replaced, serving, homes);
    let replaced = exchange.databases.iter().filter(|(_, participant)| participant.is_replaced).flat_map(|(&key, &participant)| exchange.replaced(key, participant));
    chain!(replaced, exchange.databases.iter().flat_map(|(&key, &participant)| chain!(exchange.sent(key, participant), exchange.received(key, participant)))).collect()
}

impl Schema {
    pub fn relay_progress_statement(&self) -> String {
        const PROGRESS: &str = concat!(
            "do $progress$ begin
                perform set_config('relay.progress', 'null', false);
                if to_regclass('jobs.installation') is not null then
                    perform set_config('relay.progress', (",
            include_str!("restoration.sql"),
            ")::text, false);
                end if;
            end $progress$;
            select current_setting('relay.progress')::json",
        );
        self.sql(PROGRESS).as_str().to_owned()
    }

    pub fn sent_since_statement(&self, transactions: &[u32]) -> String {
        const SENT: &str = "
            select json_build_object('id', o.id, 'queue', o.queue, 'position', o.position) from jobs.outbox o
            where age(o.xmin) <= (select max(age(oldest)) from unnest('{transactions}'::xid[]) oldest) order by o.position";
        self.sql(SENT).as_str().replace("transactions", &transactions.iter().join(","))
    }

    pub async fn known_messages(&self, connection: &mut PgConnection, origin: Uuid, messages: &[Uuid]) -> Result<Option<BTreeSet<Uuid>>, JobsError> {
        let known = async |connection: &mut PgConnection| -> Result<BTreeSet<Uuid>, JobsError> {
            Ok(ask!(
                self,
                connection,
                "array(SELECT o.id FROM jobs.outbox o CROSS JOIN jobs.installation i WHERE o.id = ANY($1) AND i.origin = $2
                       UNION SELECT r.id FROM jobs.inbox r WHERE r.id = ANY($1) AND r.origin = $2)",
                messages,
                origin
            ))
        };
        let (Installed::Behind(known) | Installed::Current(known)) = self.read(connection, known).await? else { return Ok(None) };
        Ok(Some(known))
    }

    pub async fn relay_progress(&self, connection: &mut PgConnection) -> Result<Option<RelayProgress>, JobsError> {
        let progress = async |connection: &mut PgConnection| {
            let Json(progress) = sqlx::query_scalar(self.sql(include_str!("restoration.sql"))).fetch_one(connection).await?;
            Ok(progress)
        };
        let (Installed::Behind(progress) | Installed::Current(progress)) = self.read(connection, progress).await? else { return Ok(None) };
        Ok(Some(progress))
    }
}
