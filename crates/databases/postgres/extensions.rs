use std::collections::BTreeMap;

use itertools::{Either, Itertools};
use serde::Serialize;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection};

use crate::connection::{identifier, literal};
use crate::databases::{Database, DatabaseSpec};
use crate::errors::PostgresError;
use crate::maintenance::change;
use crate::server::Server;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PATHS: [&str; 2] = ["extension_control_path", "dynamic_library_path"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, FromRow)]
pub struct ExtensionChange {
    pub name: String,
    pub installed: Option<String>,
    pub version: String,
    pub dependency: bool,
}

impl ExtensionChange {
    pub(crate) fn statement(&self) -> String {
        let (name, version) = (identifier(&self.name), literal(&self.version));
        self.installed.as_ref().map_or_else(|| format!("CREATE EXTENSION {name} VERSION {version}"), |_| format!("ALTER EXTENSION {name} UPDATE TO {version}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Server<'_> {
    pub(crate) async fn extension_changes(
        &self,
        databases: &[DatabaseSpec<'_>],
        held: &BTreeMap<String, Database>,
    ) -> Result<(BTreeMap<String, Vec<ExtensionChange>>, Vec<(String, PostgresError)>), PostgresError> {
        let wanted = databases.iter().filter(|database| !database.extensions.is_empty()).into_group_map_by(|database| paths(database.settings));
        if wanted.is_empty() {
            return Ok(Default::default());
        }
        let resolving = self.endpoints.with_session(self.endpoints.database, async |connection| {
            let mut outcomes = Vec::with_capacity(databases.len());
            for (paths, sharing) in wanted.into_iter().sorted_by(|(left, _), (right, _)| left.cmp(right)) {
                select_paths(connection, &paths).await?;
                let requested = sharing.iter().map(|database| (database.name, database.extensions)).collect();
                let installed = sharing.iter().filter_map(|database| Some((database.name, &held.get(database.name)?.extensions))).collect();
                outcomes.extend(resolved(connection, &requested, Some(&installed)).await?);
            }
            Ok(outcomes)
        });
        Ok(resolving.await?.into_iter().partition_result())
    }
}

fn paths(settings: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.clone())).filter(|(name, _)| PATHS.contains(&name.as_str())).collect()
}

async fn select_paths(connection: &mut PgConnection, paths: &BTreeMap<String, String>) -> Result<(), sqlx::Error> {
    let selecting = sqlx::query(
        "SELECT pg_catalog.set_config(name, coalesce($1 ->> name, reset_val), false) FROM pg_catalog.pg_settings
         WHERE name = ANY($2) AND setting <> coalesce($1 ->> name, reset_val) AND pg_catalog.has_parameter_privilege(name, 'SET')",
    );
    selecting.bind(Json(paths)).bind(PATHS).execute(connection).await.map(drop)
}

async fn resolved(
    connection: &mut PgConnection,
    requested: &BTreeMap<&str, &BTreeMap<String, Option<String>>>,
    installed: Option<&BTreeMap<&str, &BTreeMap<String, String>>>,
) -> Result<Vec<Result<(String, Vec<ExtensionChange>), (String, PostgresError)>>, sqlx::Error> {
    #[derive(FromRow)]
    struct Row {
        database: String,
        #[sqlx(flatten)]
        change: ExtensionChange,
        refusal: Option<String>,
    }
    let rows = sqlx::query_as::<_, Row>(include_str!("extensions.sql")).bind(Json(requested)).bind(installed.map(Json)).fetch_all(connection).await?;
    let mut rows = rows.into_iter().into_group_map_by(|row| row.database.clone());
    let outcomes = requested.keys().map(|&database| {
        let (changes, refused): (Vec<_>, Vec<_>) = rows.remove(database).into_iter().flatten().partition_map(|Row { change, refusal, .. }| match refusal {
            None => Either::Left(change),
            Some(reason) => Either::Right(format!("extension {} {reason}", change.name)),
        });
        let refusal = || (database.to_owned(), PostgresError::refused(format_args!("database `{database}`"), refused.iter().format(", ")));
        refused.is_empty().then(|| (database.to_owned(), changes)).ok_or_else(refusal)
    });
    Ok(outcomes.collect())
}

// --- [EXECUTION]

pub(crate) async fn apply(connection: &mut PgConnection, database: &str, requested: &BTreeMap<String, Option<String>>, paths: &BTreeMap<String, String>) -> Result<(), PostgresError> {
    select_paths(connection, paths).await?;
    let resolved = resolved(connection, &BTreeMap::from([(database, requested)]), None).await?;
    let changes = resolved.into_iter().collect::<Result<BTreeMap<_, _>, _>>().map_err(|(_, refusal)| refusal)?;
    for update in changes.into_values().flatten() {
        change(connection, database, update.statement()).await?;
    }
    Ok(())
}
