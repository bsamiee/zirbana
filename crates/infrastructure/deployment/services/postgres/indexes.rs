use core::fmt;
use std::collections::BTreeMap;

use futures::{StreamExt, stream};
use itertools::Itertools;
use serde::Serialize;
use zirbana::project::Document;
use zirbana::reference::{Address, Origin};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_postgres::extensions::ExtensionChange;
use zirbana_postgres::maintenance::ExtensionIndex;
use zirbana_postgres::{PostgresError, Server};
use zirbana_state::Scope as ClaimScope;

use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::continuity::Database;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::{Target, local_resources, placement};
use crate::services::ServiceTarget;
use crate::state::claimed;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub(crate) struct OutdatedIndexes {
    indexes: Vec<ExtensionIndex>,
    uncovered: Vec<&'static str>,
}

impl OutdatedIndexes {
    pub(crate) async fn read(server: &Server<'_>, database: &str, updates: &[ExtensionChange]) -> Result<Option<Self>, PostgresError> {
        const GEOGRAPHY: &str = "stored lines and areas with a vertex at ±180° or a pole, which need `UPDATE t SET g = g::geometry::geography` before the rebuild";
        const COMPUTED: &str = "generated columns and materialized views, which can hold values from before the update and appear in no list of indexes";
        let is_updated = |name: &String| updates.iter().any(|change| change.installed.is_some() && change.name == *name);
        let mut indexes = server.extension_indexes(database).await?;
        indexes.retain(|index| index.is_outdated || index.extensions.iter().any(is_updated));
        let is_spatial = indexes.iter().flat_map(|index| &index.extensions).any(|name| name == "postgis");
        Ok((!indexes.is_empty()).then(|| Self { indexes, uncovered: is_spatial.then_some(GEOGRAPHY).into_iter().chain([COMPUTED]).collect() }))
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

#[derive(Debug, Serialize)]
pub(crate) struct Rebuilt {
    databases: BTreeMap<String, OutdatedIndexes>,
    #[serde(skip)]
    failures: Vec<DeploymentError>,
}

impl Rebuilt {
    pub(crate) fn failures(self) -> Vec<DeploymentError> { self.failures }
}

impl fmt::Display for Rebuilt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.databases.is_empty() && self.failures.is_empty() {
            return writeln!(f, "Every index is newer than the last update of its extension");
        }
        self.databases.iter().try_for_each(|(database, indexes)| writeln!(f, "{database} rebuilt {indexes}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn rebuild(run: &Run, document: &Document, target: &Target, host: &Host, selected: Option<&Database>) -> Result<Rebuilt, DeploymentError> {
    let environment = target.environment(document)?;
    let operator = Operator::open(run, document, environment, host, Scope::Access).await?;
    let state = run.bounded(async || operator.state().await).await?;
    let mut covered = match environment {
        None => managed(&local_resources(document, &state.native())?.instances),
        Some(named) => managed(&placement(document, named, &state.native())?.resources.instances),
    };
    let databases = match selected {
        None => covered,
        Some(database) => BTreeMap::from([covered.remove_entry(database).ok_or_else(|| DeploymentError::Destination { name: database.to_string(), reason: "no machine runs a PostgreSQL database of this name for the definition".to_owned() })?]),
    };
    let servers = databases.keys().map(|database| claimed(&state.services.address(&database.instance)));
    let scope = ClaimScope::write(databases.values()).reading(servers);
    let rebuilding = operator.claimed(run, scope, format!("reindex {}", operator.name()), async |claim| {
        let held = claim.state();
        let rebuild_one = async |database: &Database| {
            let docker = operator.docker(operator.machine_of(&database.instance, &held)?, &held).await?;
            let service = ServiceTarget { docker: &docker, project: &operator.project, stored: held.services.stored(&database.instance)?, bound: run.parallel };
            let server = service.postgres()?;
            let outdated = OutdatedIndexes::read(&server, &database.name, &[]).await?;
            let names = outdated.iter().flat_map(|outdated| &outdated.indexes).map(|index| index.name.clone()).collect::<Vec<_>>();
            server.rebuild_indexes(&database.name, &names).await?;
            Ok::<_, DeploymentError>(outdated.map(|outdated| (database.to_string(), outdated)))
        };
        let rebuilt = stream::iter(&databases).then(async |(database, owner)| rebuild_one(database).await.map_err(|error| error.at(owner.clone())));
        let (rebuilt, failures): (Vec<_>, Vec<_>) = run.bounded(async || Ok::<_, DeploymentError>(rebuilt.collect::<Vec<_>>().await)).await?.into_iter().partition_result();
        Ok(Rebuilt { databases: rebuilt.into_iter().flatten().collect(), failures })
    });
    rebuilding.await
}

fn managed(instances: &[Instance<impl ServicePlacement>]) -> BTreeMap<Database, Address> {
    let servers = instances.iter().filter(|instance| instance.placed.engine() == Some(ServiceEngine::Postgres));
    let owned = servers.flat_map(|instance| instance.shares.iter().filter(|share| !matches!(share.origin, Origin::Existing(_))).map(move |share| (instance, share)));
    owned.map(|(instance, share)| (Database { instance: instance.name().clone(), name: share.object().to_owned() }, share.owner.clone())).collect()
}
