use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana_jobs::postgres::restoration::{Conflict, Replacement, SentMessage, conflicts};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_postgres::docker::{Divergence, IsolatedServer};

use crate::DeploymentError;
use crate::continuity::recovery::queues::{partners, relays_in};
use crate::errors::failure::report;
use crate::operator::Operator;
use crate::services::postgres::queues::homes;
use crate::state::Snapshot;
use crate::state::work::continuity::Database;

// --- [TYPES] ---------------------------------------------------------------------------

#[report(Clone, PartialEq, Eq, derive_more::Display)]
#[serde(tag = "kind")]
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(super) async fn compare_messages(&self, state: &Snapshot, instance: &Name, divergence: &Divergence, server: IsolatedServer<'_>) -> Result<Vec<Messages>, DeploymentError> {
        let placement = state.intent(self)?;
        let is_own = |database: &Database| *database.instance == *instance;
        let (own, others) = (state.services.databases().map(|(database, _)| database).filter(is_own).map(|database| database.name).collect::<BTreeSet<_>>(), partners(&placement, state, is_own));
        let transactions = divergence.commits.iter().map(|commit| commit.transaction).collect::<Vec<_>>();
        let relays = if transactions.is_empty() { BTreeMap::new() } else { relays_in(server, |name| own.contains(name)).await? };
        if relays.is_empty() {
            return Ok(Vec::new());
        }
        let sent_since = Schema::default().sent_since_statement(&transactions);
        let reading = stream::iter(relays).then(async |(name, progress)| {
            let sent = server.read::<SentMessage>(&name, &sent_since).await?;
            Ok::<_, DeploymentError>((Database { instance: instance.clone().into(), name }, (progress, sent)))
        });
        let formers = reading.try_collect::<BTreeMap<_, _>>().await?;
        let (mut serving, mut unread) = (BTreeMap::new(), Vec::new());
        for database in others.iter().chain(formers.keys()) {
            match self.relay_progress(state, database).await {
                Ok(progress) => serving.extend(progress.map(|progress| (database.clone(), progress))),
                Err(silent) => unread.push(Messages::Unread { database: Some(database.clone()), reason: silent.to_string() }),
            }
        }

        let holders = serving.keys().cloned().collect::<Vec<_>>();
        let replacing = formers.into_iter().map(|(database, (progress, sent))| {
            let (origin, after) = (progress.origin, serving.remove(&database));
            ((database.clone(), Replacement { before: Some(progress), after }), (database, origin, sent))
        });
        let (replaced, sent): (BTreeMap<_, _>, Vec<_>) = replacing.unzip();
        let homes = homes(&placement.resources.instances);
        let found = conflicts(&replaced, &serving, &homes).into_iter().filter_map(|(database, conflict)| {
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

        let unsent = stream::iter(sent.into_iter().filter(|(.., sent)| !sent.is_empty())).then(async |(database, origin, sent)| {
            let ids = sent.iter().map(|message| message.id).collect::<Vec<_>>();
            let known = stream::iter(&holders).then(async |holder| self.with_queues(state.into(), holder, async |connection, schema| schema.known_messages(connection, origin, &ids).await).await);
            let known = known.try_collect::<Vec<_>>().await?.into_iter().flatten().flatten().collect::<BTreeSet<_>>();
            let lost = grouped::<_, _, Vec<_>>(sent.into_iter().filter(|message| !known.contains(&message.id)).map(|message| (message.queue, [message.position])));
            Ok::<_, DeploymentError>(lost.into_iter().map(|(queue, positions)| Messages::Unsent { database: database.clone(), queue, positions: joined(positions) }).collect::<Vec<_>>())
        });
        Ok(unread.into_iter().chain(found).chain(unsent.try_collect::<Vec<_>>().await?.into_iter().flatten()).collect())
    }
}

fn joined(positions: Vec<i64>) -> Vec<[i64; 2]> {
    let single = positions.into_iter().sorted_unstable().map(|position| [position; 2]);
    single.coalesce(|[first, last], [next, end]| if next <= last + 1 { Ok([first, end]) } else { Err(([first, last], [next, end])) }).collect()
}

fn ranges(positions: &[[i64; 2]]) -> String { positions.iter().map(|[first, last]| if first == last { first.to_string() } else { format!("{first} to {last}") }).join(", ") }
