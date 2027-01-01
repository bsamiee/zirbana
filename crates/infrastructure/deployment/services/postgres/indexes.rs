use core::fmt;
use core::future::ready;
use std::borrow::Cow;
use std::collections::BTreeMap;

use futures::{StreamExt, stream};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana::reference::Id;
use zirbana_postgres::extensions::ExtensionChange;
use zirbana_postgres::maintenance::OutdatedIndex;
use zirbana_postgres::{PostgresError, Server};

use crate::DeploymentError;
use crate::operator::Context;
use crate::services::ServiceTarget;
use crate::state::work::continuity::Database;
use crate::state::{Basis, claimed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Rebuilt {
    databases: BTreeMap<String, OutdatedIndexes>,
}

impl fmt::Display for Rebuilt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.databases.is_empty().then(|| writeln!(f, "Every index is newer than the last update of its extension")).transpose()?;
        self.databases.iter().try_for_each(|(database, indexes)| writeln!(f, "{database} rebuilt {indexes}"))
    }
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub(crate) struct OutdatedIndexes {
    indexes: Vec<OutdatedIndex>,
    uncovered: Vec<Cow<'static, str>>,
}

impl OutdatedIndexes {
    pub(crate) async fn read(server: &Server<'_>, database: &str, updates: &[ExtensionChange]) -> Result<Option<Self>, PostgresError> {
        const GEOGRAPHY: &str = "stored lines and areas with a vertex at ±180° or a pole, which need `UPDATE t SET g = g::geometry::geography` before the rebuild";
        const COMPUTED: &str = "generated columns and materialized views, which can hold values from before the update and appear in no list of indexes";
        let indexes = server.outdated_indexes(database, updates).await?;
        let is_spatial = indexes.iter().flat_map(|index| &index.extensions).any(|name| name == "postgis");
        Ok((!indexes.is_empty()).then(|| Self { indexes, uncovered: is_spatial.then_some(GEOGRAPHY).into_iter().chain([COMPUTED]).map(Cow::Borrowed).collect() }))
    }
}

impl fmt::Display for OutdatedIndexes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let extensions = self.indexes.iter().flat_map(|index| &index.extensions).unique();
        let size = bytesize::ByteSize(self.indexes.iter().map(|index| index.bytes).sum());
        let names = self.indexes.iter().map(|index| &index.name);
        write!(f, "{} ({size}), built before an update of {}. This leaves {}", names.format(", "), extensions.format(", "), self.uncovered.iter().format(", and "))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Context<'_> {
    pub async fn rebuild_indexes(&self, selected: Option<&Database>) -> Result<(Rebuilt, Vec<DeploymentError>), DeploymentError> {
        let (state, name) = (self.state().await?, self.name());
        let databases = state.owned_databases().filter(|(database, _)| selected.is_none_or(|selected| selected == database));
        let databases = databases.map(|(database, owner)| (database, owner.clone())).collect::<BTreeMap<_, _>>();
        if let Some(database) = selected.filter(|_| databases.is_empty()) {
            return Err(DeploymentError::refused(database, "no machine of the environment runs a managed PostgreSQL database of this name"));
        }
        let servers = databases.keys().map(|database| claimed(&state.services.address(&database.instance)));
        let basis = Basis::of(&state, zirbana_state::Scope::write(databases.values()).reading(servers))?;
        let rebuilding = self.reviewed(basis.scope.clone(), format!("reindex {name}"), async |review| {
            let held = review.state();
            basis.require(&held, name)?;
            let claimed = review.accept().await?;
            let rebuild_one = async |database: &Database| {
                let stored = held.writer(&database.instance)?;
                let docker = self.docker(stored.machine.map(Id::name), &held).await?;
                let service = ServiceTarget { docker: &docker, stored };
                let server = service.postgres()?;
                let Some(outdated) = OutdatedIndexes::read(&server, &database.name, &[]).await? else { return Ok(None) };
                let names = outdated.indexes.iter().map(|index| index.name.clone()).collect::<Vec<_>>();
                claimed.claim.require_current().await?;
                server.rebuild_indexes(&database.name, &names).await?;
                Ok::<_, DeploymentError>(Some((database.to_string(), outdated)))
            };
            let work = stream::iter(&databases).then(async |(database, owner)| rebuild_one(database).await.map_err(|error| error.at(owner.clone())).transpose());
            let mut rebuilding = Box::pin(work.filter_map(ready)).take_until(Box::pin(self.run.interrupted()));
            let outcomes = rebuilding.by_ref().collect::<Vec<_>>().await;
            let interrupted = rebuilding.take_result().map(|cancel| Err(self.run.ended(cancel)));
            let (databases, failures): (BTreeMap<_, _>, Vec<_>) = outcomes.into_iter().chain(interrupted).partition_result();
            let failures = if databases.is_empty() { DeploymentError::all(failures).map(|()| Vec::new())? } else { failures };
            Ok((Rebuilt { databases }, failures))
        });
        rebuilding.await
    }
}
