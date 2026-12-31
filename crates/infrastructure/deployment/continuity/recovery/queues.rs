use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use zirbana::names::Name;
use zirbana_jobs::postgres::restoration::{Conflict, Participant, RelayProgress, conflicts};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_placement::placement::Intent;
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::OfflineServer;

use crate::DeploymentError;
use crate::continuity::databases;
use crate::operator::Operator;
use crate::services::postgres::queues::exchange::homes;
use crate::state::Snapshot;
use crate::state::record::Engine;
use crate::state::work::continuity::Database;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Relays {
    pub(crate) former: Option<RelayProgress>,
    pub(crate) copy: Option<RelayProgress>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DATABASES]

pub(crate) fn recorded(state: &Snapshot) -> impl Iterator<Item = Database> {
    let servers = state.services.instances.iter().filter(|(_, held)| matches!(held.engine(), Some(Engine::Postgres(_))));
    servers.flat_map(|(server, held)| held.ownership.iter().flat_map(|held| held.shares.keys()).map(|name| Database { instance: server.clone(), name: name.clone() }))
}

pub(crate) fn partners(placement: &Intent, state: &Snapshot, is_restored: impl Fn(&Database) -> bool) -> BTreeSet<Database> {
    let instances = &placement.resources.instances;
    let is_reached = |database: &Database| state.writer(&database.instance).is_ok() || state.is_hosted(&database.instance);
    databases(instances).chain(recorded(state)).chain(homes(instances).into_values()).filter(|database| !is_restored(database) && is_reached(database)).collect()
}

pub(crate) async fn relays_in(server: OfflineServer<'_>, includes: impl Fn(&str) -> bool) -> Result<BTreeMap<String, RelayProgress>, PostgresError> {
    let (statement, mut relays) = (Schema::default().relay_progress_statement(), BTreeMap::new());
    for database in server.databases().await?.into_iter().filter(|database| includes(database)) {
        let progress = server.read::<Option<RelayProgress>>(&database, &statement).await?.pop().flatten();
        relays.extend(progress.map(|progress| (database, progress)));
    }
    Ok(relays)
}

// --- [COMPARISON]

impl Operator<'_> {
    pub(crate) async fn relay_progress(&self, state: &Snapshot, database: &Database) -> Result<Option<RelayProgress>, DeploymentError> {
        self.with_queues(state.into(), database, async |connection, schema| schema.relay_progress(connection, None).await).await
    }

    pub(crate) async fn relays_beside(&self, state: &Snapshot, instance: &Name, mut copies: BTreeMap<String, RelayProgress>) -> Result<BTreeMap<Database, Relays>, DeploymentError> {
        let own = recorded(state).filter(|database| *database.instance == *instance);
        let reading = stream::iter(own).map(async |database| Ok::<_, DeploymentError>((self.relay_progress(state, &database).await?, database)));
        let formers = reading.buffered(self.run.parallel.get()).try_collect::<Vec<_>>().await?;
        let relays = formers.into_iter().map(|(former, database)| {
            let copy = copies.remove(&database.name);
            (database, Relays { former, copy })
        });
        Ok(relays.collect())
    }

    pub(super) async fn disagreements(
        &self,
        placement: &Intent,
        state: &Snapshot,
        restored: BTreeMap<Database, Relays>,
        others: BTreeSet<Database>,
        unsent: &BTreeSet<String>,
    ) -> Result<Vec<(Database, String)>, DeploymentError> {
        if restored.values().all(|Relays { former, copy }| former.is_none() && copy.is_none()) {
            return Ok(Vec::new());
        }
        let answers = |database: &Database| state.writing_machine(&database.instance).is_none_or(|machine| state.target(machine.name()).retains_work());
        let reading = stream::iter(others.into_iter().filter(answers)).map(async |database| Ok::<_, DeploymentError>((self.relay_progress(state, &database).await?, database)));
        let serving = reading.buffered(self.run.parallel.get()).try_collect::<Vec<_>>().await?.into_iter().filter_map(|(progress, database)| Some((database, Participant::Serving(progress?))));
        let exchanged = restored.iter().map(|(database, Relays { former, copy })| (database.clone(), Participant::Restored { former: former.clone(), copy: copy.as_ref() }));
        let (participants, homes) = (exchanged.chain(serving).collect::<BTreeMap<_, _>>(), homes(&placement.resources.instances));
        let found = conflicts(&participants, &homes).into_iter().filter_map(|(database, conflict)| match conflict {
            Conflict::Unsent { queue, .. } if unsent.contains(queue) => None,
            Conflict::Unsent { queue, .. } => Some((database.clone(), format!("{conflict}. Their jobs would go on without the rows they were sent with. State `--unsent {queue}` to accept that"))),
            Conflict::Elsewhere { .. } | Conflict::Missing { .. } | Conflict::Lost { .. } | Conflict::Unrecognized { .. } | Conflict::UnreadReceiver { .. } | Conflict::UnreadSender { .. } =>
                Some((database.clone(), conflict.to_string())),
        });
        Ok(found.collect())
    }
}
