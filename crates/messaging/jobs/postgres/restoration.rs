use std::collections::BTreeMap;

use itertools::chain;
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, types::Json};
use uuid::Uuid;

use super::schema::{Installed, Schema};
use crate::JobsError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct RelayProgress {
    pub origin: Option<Uuid>,
    pub incoming: BTreeMap<Uuid, i64>,
    pub pruned: BTreeMap<Uuid, BTreeMap<String, i64>>,
    pub receipts: BTreeMap<Uuid, BTreeMap<String, i64>>,
    pub outgoing: BTreeMap<String, Outgoing>,
    retained: BTreeMap<Uuid, BTreeMap<String, Vec<[i64; 2]>>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Outgoing {
    pub destination: Option<String>,
    pub sent: i64,
    pub pending: Option<i64>,
    pub accepted: i64,
    pub pruned: i64,
    pub pruned_accepted: Option<i64>,
    retained: Vec<[i64; 2]>,
    acknowledged: Vec<[i64; 2]>,
}

impl RelayProgress {
    #[must_use]
    pub fn behind(&self, serving: &Self) -> bool {
        serving.incoming.iter().any(|(origin, position)| self.incoming.get(origin).copied().unwrap_or_default() < *position)
            || serving.receipts.iter().any(|(origin, queues)| queues.iter().any(|(queue, seen)| self.received(origin, queue) < *seen))
            || serving.retained.iter().any(|(origin, queues)| queues.iter().any(|(queue, receipts)| omits(self.retained(origin, queue), receipts, self.pruned_through(origin, queue))))
            || serving.outgoing.iter().any(|(queue, held)| {
                let previous = self.outgoing.get(queue).filter(|before| self.origin == serving.origin && before.destination == held.destination);
                previous.map_or(0, |before| before.pruned) < held.pruned || previous.map_or(0, |before| before.accepted) < held.accepted
            })
    }

    fn received(&self, origin: &Uuid, queue: &str) -> i64 { self.receipts.get(origin).and_then(|queues| queues.get(queue)).copied().unwrap_or_default() }

    fn retained(&self, origin: &Uuid, queue: &str) -> &[[i64; 2]] { self.retained.get(origin).and_then(|queues| queues.get(queue)).map_or(&[], Vec::as_slice) }

    fn pruned_through(&self, origin: &Uuid, queue: &str) -> i64 { self.pruned.get(origin).and_then(|queues| queues.get(queue)).copied().unwrap_or_default() }

    #[must_use]
    pub fn crosses(&self, queue: &str, sent: &Outgoing, destination: Option<&Self>) -> bool {
        self.origin.zip(destination).map_or(sent.sent > 0 || sent.accepted > 0, |(origin, destination)| {
            let accepted = destination.incoming.get(&origin).copied().unwrap_or_default();
            let seen = destination.received(&origin, queue);
            let retained = destination.retained(&origin, queue);
            let pruned = destination.pruned_through(&origin, queue);
            accepted < sent.accepted
                || seen > sent.sent
                || seen < sent.pruned && sent.pruned_accepted.is_none()
                || sent.pending.is_some_and(|pending| pending <= pruned)
                || omits(&sent.retained, retained, sent.pruned)
                || omits(retained, &sent.acknowledged, pruned)
        })
    }

    #[must_use]
    pub fn covers(&self, origin: Uuid, queue: &str, destination: &str, position: i64) -> bool {
        position == 0 || self.origin == Some(origin) && self.outgoing.get(queue).is_some_and(|sent| sent.destination.as_deref() == Some(destination) && sent.sent >= position)
    }
}

#[derive(Debug, Clone)]
pub struct Participant<'copy> {
    pub live: RelayProgress,
    pub restored: Option<&'copy RelayProgress>,
}

impl Participant<'_> {
    fn proposed(&self) -> &RelayProgress { self.restored.unwrap_or(&self.live) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Conflict<'name> {
    #[display("the archive predates live relay receipts or pruned outbox messages")]
    Outdated,
    #[display("the archive cannot reconcile relay receipts for {queue}")]
    Unreconciled { queue: &'name str },
    #[display("the archive omits a receipt for {queue} on {receiver}")]
    Omitted { queue: &'name str, receiver: &'name str },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn conflicts<'name>(databases: &'name BTreeMap<String, Participant<'_>>) -> Vec<(&'name str, Conflict<'name>)> {
    let senders = databases.iter().flat_map(|(database, participant)| {
        let origins = participant.restored.into_iter().flat_map(move |restored| [participant.live.origin, restored.origin]).flatten();
        origins.map(move |origin| (origin, (database.as_str(), participant.proposed())))
    });
    let senders = &senders.collect::<BTreeMap<_, _>>();
    let conflicts = databases.iter().flat_map(move |(database, participant)| {
        let proposed = participant.proposed();
        let outdated = participant.restored.filter(|restored| restored.behind(&participant.live)).map(|_| (database.as_str(), Conflict::Outdated));
        let unreconciled = proposed.outgoing.iter().filter_map(move |(queue, sent)| {
            let receiver = sent.destination.as_ref().and_then(|destination| databases.get(destination));
            let is_restored = participant.restored.or_else(|| receiver?.restored).is_some();
            (is_restored && proposed.crosses(queue, sent, receiver.map(Participant::proposed))).then_some((database.as_str(), Conflict::Unreconciled { queue }))
        });
        let omitted = proposed.receipts.iter().filter_map(move |(&origin, queues)| senders.get(&origin).map(|&(sender, copy)| (origin, sender, copy, queues)));
        let omitted = omitted.flat_map(move |(origin, sender, copy, queues)| {
            queues.iter().filter(move |&(queue, &position)| !copy.covers(origin, queue, database, position)).map(move |(queue, _)| (sender, Conflict::Omitted { queue, receiver: database }))
        });
        chain!(outdated, unreconciled, omitted)
    });
    conflicts.collect()
}

fn omits(held: &[[i64; 2]], expected: &[[i64; 2]], pruned: i64) -> bool {
    expected.iter().any(|&[first, last]| {
        let index = held.partition_point(|&[_, end]| end < last);
        last > pruned && held.get(index).is_none_or(|&[start, _]| start > first.max(pruned.saturating_add(1)))
    })
}

impl Schema {
    pub async fn relay_progress(&self, connection: &mut PgConnection) -> Result<RelayProgress, JobsError> {
        match self.installed(connection).await? {
            Installed::Absent | Installed::Foreign => Ok(RelayProgress::default()),
            Installed::Behind | Installed::Current(_) => {
                let query = self.sql(include_str!("restoration.sql"));
                Ok(sqlx::query_scalar::<_, Json<RelayProgress>>(query).fetch_one(connection).await?.0)
            }
        }
    }
}
