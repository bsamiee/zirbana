use std::collections::BTreeMap;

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
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Outgoing {
    pub destination: Option<String>,
    pub sent: i64,
    pub pending: Option<i64>,
    pub accepted: i64,
    pub pruned: i64,
    pub pruned_accepted: Option<i64>,
}

impl RelayProgress {
    #[must_use]
    pub fn behind(&self, serving: &Self) -> bool {
        serving.incoming.iter().any(|(origin, position)| self.incoming.get(origin).copied().unwrap_or_default() < *position)
            || serving.receipts.iter().any(|(origin, queues)| queues.iter().any(|(queue, seen)| self.received(origin, queue) < *seen))
            || serving.outgoing.iter().any(|(queue, held)| {
                let previous = self.outgoing.get(queue).filter(|before| self.origin == serving.origin && before.destination == held.destination);
                previous.map_or(0, |before| before.pruned) < held.pruned || previous.map_or(0, |before| before.accepted) < held.accepted
            })
    }

    fn received(&self, origin: &Uuid, queue: &str) -> i64 { self.receipts.get(origin).and_then(|queues| queues.get(queue)).copied().unwrap_or_default() }

    #[must_use]
    pub fn crosses(&self, queue: &str, sent: &Outgoing, destination: Option<&Self>) -> bool {
        self.origin.zip(destination).map_or(sent.sent > 0 || sent.accepted > 0, |(origin, destination)| {
            let accepted = destination.incoming.get(&origin).copied().unwrap_or_default();
            let seen = destination.received(&origin, queue);
            let pruned = destination.pruned.get(&origin).and_then(|queues| queues.get(queue));
            accepted < sent.accepted || seen > sent.sent || seen < sent.pruned && sent.pruned_accepted.is_none() || sent.pending.zip(pruned).is_some_and(|(pending, through)| pending <= *through)
        })
    }

    #[must_use]
    pub fn covers(&self, origin: Uuid, queue: &str, destination: &str, position: i64) -> bool {
        position == 0 || self.origin == Some(origin) && self.outgoing.get(queue).is_some_and(|sent| sent.destination.as_deref() == Some(destination) && sent.sent >= position)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
