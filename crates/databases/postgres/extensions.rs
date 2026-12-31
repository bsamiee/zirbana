use std::collections::BTreeMap;

use itertools::Itertools;
use serde::Serialize;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection};

use crate::errors::PostgresError;
use crate::maintenance::record_builds;
use crate::ownership::database_owner;
use crate::roles::assume;
use crate::schema::execution::change;
use crate::server::{Server, identifier, literal};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PATHS: [&str; 2] = ["extension_control_path", "dynamic_library_path"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, FromRow)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ExtensionChange {
    pub name: String,
    pub installed: Option<String>,
    pub version: String,
    pub is_dependency: bool,
}

impl ExtensionChange {
    pub(crate) fn statement(&self) -> String {
        let (name, version) = (identifier(&self.name), literal(&self.version));
        match self.installed {
            None => format!("CREATE EXTENSION IF NOT EXISTS {name} VERSION {version}"),
            Some(_) => format!("ALTER EXTENSION {name} UPDATE TO {version}"),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

pub(crate) async fn pending(connection: &mut PgConnection, database: &str, requested: &BTreeMap<String, Option<String>>) -> Result<Vec<ExtensionChange>, PostgresError> {
    resolve(connection, &BTreeMap::from([(database, requested)]), &BTreeMap::new()).await?.into_values().flatten_ok().collect()
}

pub(crate) async fn resolve(
    connection: &mut PgConnection,
    requested: &BTreeMap<&str, &BTreeMap<String, Option<String>>>,
    installed: &BTreeMap<&str, &BTreeMap<String, String>>,
) -> Result<BTreeMap<String, Result<Vec<ExtensionChange>, PostgresError>>, sqlx::Error> {
    #[derive(FromRow)]
    struct Row {
        database: String,
        #[sqlx(flatten)]
        change: ExtensionChange,
        refusal: Option<String>,
    }
    let rows = sqlx::query_as::<_, Row>(include_str!("extensions.sql")).bind(Json(requested)).bind(Json(installed)).fetch_all(connection).await?;
    let mut rows = rows.into_iter().map(|Row { database, change, refusal }| (database, refusal.map_or(Ok(change), Err))).into_group_map();
    let outcomes = requested.keys().map(|&database| {
        let (changes, refusals): (Vec<_>, Vec<_>) = rows.remove(database).into_iter().flatten().partition_result();
        (database.to_owned(), PostgresError::unless(format_args!("database `{database}`"), refusals).map(|()| changes))
    });
    Ok(outcomes.collect())
}

pub(crate) async fn select_paths(connection: &mut PgConnection, library_paths: &BTreeMap<String, String>) -> Result<(), sqlx::Error> {
    let selecting = sqlx::query(
        "SELECT pg_catalog.set_config(name, coalesce($1 ->> name, reset_val), false) FROM pg_catalog.pg_settings
         WHERE name = ANY($2) AND setting <> coalesce($1 ->> name, reset_val) AND pg_catalog.has_parameter_privilege(name, 'SET')",
    );
    selecting.bind(Json(library_paths)).bind(PATHS).execute(connection).await.map(drop)
}

// --- [EXECUTION]

impl Server<'_> {
    pub(crate) async fn update_extensions(
        &self,
        connection: &mut PgConnection,
        database: &str,
        requested: &BTreeMap<String, Option<String>>,
        library_paths: &BTreeMap<String, String>,
    ) -> Result<(), PostgresError> {
        let owner = database_owner(&mut *connection).await?;
        assume(&mut *connection, &[&owner]).await?;
        record_builds(&mut *connection, (database, self.owner)).await?;
        select_paths(connection, library_paths).await?;
        for update in pending(connection, database, requested).await? {
            change(connection, database, &update.statement()).await?;
        }
        Ok(record_builds(connection, (database, self.owner)).await?)
    }
}
