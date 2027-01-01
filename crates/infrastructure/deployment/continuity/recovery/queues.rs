use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use zirbana::names::Name;
use zirbana_jobs::postgres::restoration::{Conflict, RelayProgress, Replacement, conflicts};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_placement::placement::Intent;
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::IsolatedServer;

use crate::DeploymentError;
use crate::operator::Operator;
use crate::services::postgres::queues::homes;
use crate::state::Snapshot;
use crate::state::work::continuity::{Data, Database};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DATABASES]

pub(crate) fn partners(placement: &Intent, state: &Snapshot, is_restored: impl Fn(&Database) -> bool) -> BTreeSet<Database> {
    let instances = &placement.resources.instances;
    let is_reached = |database: &Database| state.writer(&database.instance).is_ok() || state.is_hosted(&database.instance);
    let declared = instances.iter().flat_map(|instance| instance.shares.iter().filter_map(move |share| Data::of(instance, share)?.database().cloned()));
    let recorded = state.services.databases().map(|(database, _)| database);
    declared.chain(recorded).chain(homes(instances).into_values()).filter(|database| !is_restored(database) && is_reached(database)).collect()
}

pub(crate) async fn relays_in(server: IsolatedServer<'_>, includes: impl Fn(&str) -> bool) -> Result<BTreeMap<String, RelayProgress>, PostgresError> {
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
        self.with_queues(state.into(), database, async |connection, schema| schema.relay_progress(connection).await).await
    }

    pub(crate) async fn relays_beside(&self, state: &Snapshot, instance: &Name, copies: BTreeMap<String, RelayProgress>) -> Result<BTreeMap<Database, Replacement>, DeploymentError> {
        let own = state.services.databases().map(|(database, _)| database).filter(|database| *database.instance == *instance);
        let reading = stream::iter(own).map(async |database| {
            let replacement = Replacement { before: self.relay_progress(state, &database).await?, after: copies.get(&database.name).cloned() };
            Ok::<_, DeploymentError>((database, replacement))
        });
        reading.buffered(self.run.parallel.get()).try_collect().await
    }

    pub(super) async fn disagreements(
        &self,
        placement: &Intent,
        state: &Snapshot,
        restored: BTreeMap<Database, Replacement>,
        others: BTreeSet<Database>,
        unsent: &BTreeSet<String>,
    ) -> Result<Vec<(Database, String)>, DeploymentError> {
        if restored.values().all(|Replacement { before, after }| before.is_none() && after.is_none()) {
            return Ok(Vec::new());
        }
        let answers = |database: &Database| state.writing_machine(&database.instance).is_none_or(|machine| state.target(machine.name()).retains_work());
        let reading =
            stream::iter(others.into_iter().filter(answers)).map(async |database| Ok::<_, DeploymentError>(self.relay_progress(state, &database).await?.map(|progress| (database, progress))));
        let serving = reading.buffered(self.run.parallel.get()).try_filter_map(async |read| Ok(read)).try_collect::<BTreeMap<_, _>>().await?;
        let homes = homes(&placement.resources.instances);
        let found = conflicts(&restored, &serving, &homes).into_iter().filter_map(|(database, conflict)| match conflict {
            Conflict::Unsent { queue, .. } if unsent.contains(queue) => None,
            Conflict::Unsent { queue, .. } => Some((database.clone(), format!("{conflict}. Their jobs would go on without the rows they were sent with. State `--unsent {queue}` to accept that"))),
            Conflict::Elsewhere { .. } | Conflict::Missing { .. } | Conflict::Lost { .. } | Conflict::Unrecognized { .. } | Conflict::UnreadReceiver { .. } | Conflict::UnreadSender { .. } =>
                Some((database.clone(), conflict.to_string())),
        });
        Ok(found.collect())
    }
}
