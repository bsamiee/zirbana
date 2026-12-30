use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana_jobs::postgres::restoration::{Conflict, Participant, RelayProgress, SentMessage, conflicts};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_postgres::docker::{DivergedServer, Divergence};

use crate::DeploymentError;
use crate::continuity::recovery::server::{partners, relay_progress};
use crate::definition::target::placement;
use crate::host::Run;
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

pub(super) async fn compare(
    (run, operator, environment): (&Run, &Operator<'_>, &Environment),
    (state, instance): (&Snapshot, &Name),
    divergence: &Divergence,
    server: DivergedServer<'_>,
) -> Result<Vec<Messages>, DeploymentError> {
    let placement = placement(operator.document, environment, &state.native())?;
    let (own, others) = partners(&placement, state, instance);
    let transactions = divergence.commits.iter().map(|commit| commit.transaction).collect::<Vec<_>>();
    let formers = if transactions.is_empty() { BTreeMap::new() } else { formers(server, own, &transactions).await? };
    if formers.is_empty() {
        return Ok(Vec::new());
    }
    let (mut serving, mut unread) = (BTreeMap::new(), Vec::new());
    for database in formers.keys().chain(&others) {
        match relay_progress((run, operator), state, database).await {
            Ok(progress) => serving.extend(progress.map(|progress| (database.clone(), progress))),
            Err(silent) => unread.push(Messages::Unread { database: Some(database.clone()), reason: Report::new(silent).to_string() }),
        }
    }

    // --- [RECEIPTS]

    let replaced = formers.iter().map(|(database, former)| (database.clone(), Participant::Restored { former: Some(former.progress.clone()), copy: serving.get(database) }));
    let others = serving.iter().filter(|(database, _)| !formers.contains_key(*database)).map(|(database, progress)| (database.clone(), Participant::Serving(progress.clone())));
    let participants = replaced.chain(others).collect::<BTreeMap<_, _>>();
    let homes = homes(&placement.resources.instances).into_iter().map(|(queue, home)| (queue.to_owned(), home)).collect();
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
        let known = stream::iter(serving.keys()).then(async |holder| known((run, operator), state, holder, (former.progress.origin, &ids)).await);
        let known = known.try_collect::<Vec<_>>().await?.into_iter().flatten().collect::<BTreeSet<_>>();
        let lost = grouped::<_, _, Vec<_>>(former.sent.iter().filter(|message| !known.contains(&message.id)).map(|message| (message.queue.clone(), [message.position])));
        Ok::<_, DeploymentError>(lost.into_iter().map(|(queue, positions)| Messages::Unsent { database: database.clone(), queue, positions: joined(positions) }).collect::<Vec<_>>())
    });
    Ok(unread.into_iter().chain(found).chain(unsent.try_collect::<Vec<_>>().await?.into_iter().flatten()).collect())
}

async fn formers(server: DivergedServer<'_>, own: Vec<Database>, transactions: &[u32]) -> Result<BTreeMap<Database, Former>, DeploymentError> {
    const INSTALLED: &str = "SELECT to_jsonb(datname) FROM pg_catalog.pg_database WHERE datallowconn AND NOT datistemplate";
    let (schema, mut formers) = (Schema::default(), BTreeMap::new());
    let present = server.read::<String>("postgres", INSTALLED).await?;
    for database in own.into_iter().filter(|database| present.contains(&database.name)) {
        if server.read::<bool>(&database.name, "SELECT to_jsonb(to_regclass('jobs.installation') IS NOT NULL)").await?.contains(&true) {
            let progress = server.read::<RelayProgress>(&database.name, &schema.relay_progress_statement()).await?.pop();
            let sent = server.read::<SentMessage>(&database.name, &schema.sent_since_statement(transactions)).await?;
            formers.extend(progress.map(|progress| (database, Former { progress, sent })));
        }
    }
    Ok(formers)
}

async fn known((run, operator): (&Run, &Operator<'_>), state: &Snapshot, database: &Database, (origin, messages): (Uuid, &[Uuid])) -> Result<BTreeSet<Uuid>, DeploymentError> {
    let reading = operator.administer(run, RecordSource::Plan(state), &database.instance, async |server| {
        session(&server, &database.name, None, async |connection| Schema::default().known_messages(connection, None, origin, messages).await).await
    });
    Ok(reading.await?.unwrap_or_default())
}

fn joined(positions: Vec<i64>) -> Vec<[i64; 2]> {
    let single = positions.into_iter().sorted_unstable().map(|position| [position; 2]);
    single.coalesce(|[first, last], [next, end]| if next <= last + 1 { Ok([first, end]) } else { Err(([first, last], [next, end])) }).collect()
}

fn ranges(positions: &[[i64; 2]]) -> String { positions.iter().map(|[first, last]| if first == last { first.to_string() } else { format!("{first} to {last}") }).join(", ") }
