use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana_jobs::postgres::restoration::{Conflict, Participant, RelayProgress, SentMessage, conflicts};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_postgres::docker::{Divergence, OfflineServer};

use crate::DeploymentError;
use crate::continuity::recovery::server::{partners, relays_in};
use crate::definition::target::placement;
use crate::operator::Operator;
use crate::services::RecordSource;
use crate::services::postgres::queues::{exchange::homes, session};
use crate::state::Snapshot;
use crate::state::work::continuity::Database;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
#[schemars(rename = "DivergedMessages")]
pub enum Messages {
    #[display("{receiver} accepted messages {} for {queue} from {database}, whose rows only the former writer has", ranges(positions))]
    Accepted { database: Database, queue: String, receiver: Database, positions: Vec<[i64; 2]> },
    #[display("only the former writer has messages {} of {database} for {queue}, so their jobs do not run", ranges(positions))]
    Unsent { database: Database, queue: String, positions: Vec<[i64; 2]> },
    #[display("{sender} no longer has messages for {queue} that only the former writer accepted in {database}")]
    Lost { database: Database, queue: String, sender: Database },
    #[display("nobody compared the messages of {}: {reason}", database.as_ref().map_or_else(|| "its databases".to_owned(), ToString::to_string))]
    Unread {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<Database>,
        reason: String,
    },
}

struct Former {
    progress: RelayProgress,
    sent: Vec<SentMessage>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(super) async fn compare_messages(&self, state: &Snapshot, instance: &Name, divergence: &Divergence, server: OfflineServer<'_>) -> Result<Vec<Messages>, DeploymentError> {
        let placement = placement(self.document, self.environment, &state.native())?;
        let (own, others) = partners(&placement, state, |database| *database.instance == *instance);
        let transactions = divergence.commits.iter().map(|commit| commit.transaction).collect::<Vec<_>>();
        let formers = if transactions.is_empty() { BTreeMap::new() } else { formers(server, instance, own, &transactions).await? };
        if formers.is_empty() {
            return Ok(Vec::new());
        }
        let (mut serving, mut unread) = (BTreeMap::new(), Vec::new());
        for database in formers.keys().chain(&others) {
            match self.relay_progress(state, database).await {
                Ok(progress) => serving.extend(progress.map(|progress| (database.clone(), progress))),
                Err(silent) => unread.push(Messages::Unread { database: Some(database.clone()), reason: Report::new(silent).to_string() }),
            }
        }

        // --- [RECEIPTS]

        let replaced = formers.iter().map(|(database, former)| (database.clone(), Participant::Restored { former: Some(former.progress.clone()), copy: serving.get(database) }));
        let others = serving.iter().filter(|(database, _)| !formers.contains_key(*database)).map(|(database, progress)| (database.clone(), Participant::Serving(progress.clone())));
        let participants = replaced.chain(others).collect::<BTreeMap<_, _>>();
        let homes = homes(&placement.resources.instances);
        let found = conflicts(&participants, &homes).into_iter().filter_map(|(database, conflict)| {
            let database = database.clone();
            Some(match conflict {
                Conflict::Unsent { queue, receiver, positions } =>
                    Messages::Accepted { database, queue: queue.to_owned(), receiver: receiver.clone(), positions: positions.iter().map(|positions| [*positions.start(), *positions.end()]).collect() },
                Conflict::Lost { queue, sender } => Messages::Lost { database, queue: queue.to_owned(), sender: sender.clone() },
                Conflict::UnreadReceiver { .. } | Conflict::UnreadSender { .. } => Messages::Unread { database: Some(database), reason: conflict.to_string() },
                Conflict::Elsewhere { .. } | Conflict::Missing { .. } | Conflict::Unrecognized { .. } => return None,
            })
        });
        let found = found.collect::<Vec<_>>();

        // --- [MESSAGES]

        let unsent = stream::iter(formers.iter().filter(|(_, former)| !former.sent.is_empty())).then(async |(database, former)| {
            let ids = former.sent.iter().map(|message| message.id).collect::<Vec<_>>();
            let known = stream::iter(serving.keys()).then(async |holder| self.known_messages(state, holder, former.progress.origin, &ids).await);
            let known = known.try_collect::<Vec<_>>().await?.into_iter().flatten().collect::<BTreeSet<_>>();
            let lost = grouped::<_, _, Vec<_>>(former.sent.iter().filter(|message| !known.contains(&message.id)).map(|message| (message.queue.clone(), [message.position])));
            Ok::<_, DeploymentError>(lost.into_iter().map(|(queue, positions)| Messages::Unsent { database: database.clone(), queue, positions: joined(positions) }).collect::<Vec<_>>())
        });
        Ok(unread.into_iter().chain(found).chain(unsent.try_collect::<Vec<_>>().await?.into_iter().flatten()).collect())
    }

    async fn known_messages(&self, state: &Snapshot, database: &Database, origin: Uuid, messages: &[Uuid]) -> Result<BTreeSet<Uuid>, DeploymentError> {
        let reading = self.administer(RecordSource::Plan(state), &database.instance, async |server| {
            session(&server, &database.name, async |connection| Schema::default().known_messages(connection, None, origin, messages).await).await
        });
        Ok(reading.await?.unwrap_or_default())
    }
}

async fn formers(server: OfflineServer<'_>, instance: &Name, own: Vec<Database>, transactions: &[u32]) -> Result<BTreeMap<Database, Former>, DeploymentError> {
    let sent_since = Schema::default().sent_since_statement(transactions);
    let relays = relays_in(server, |name| own.iter().any(|database| database.name == name)).await?;
    let reading = stream::iter(relays).then(async |(name, progress)| {
        let sent = server.read::<SentMessage>(&name, &sent_since).await?;
        Ok::<_, DeploymentError>((Database { instance: instance.clone().into(), name }, Former { progress, sent }))
    });
    reading.try_collect().await
}

fn joined(positions: Vec<i64>) -> Vec<[i64; 2]> {
    let single = positions.into_iter().sorted_unstable().map(|position| [position; 2]);
    single.coalesce(|[first, last], [next, end]| if next <= last + 1 { Ok([first, end]) } else { Err(([first, last], [next, end])) }).collect()
}

fn ranges(positions: &[[i64; 2]]) -> String { positions.iter().map(|[first, last]| if first == last { first.to_string() } else { format!("{first} to {last}") }).join(", ") }
