use std::collections::BTreeMap;

use itertools::Itertools;
use serde::Serialize;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection};

use crate::errors::PostgresError;
use crate::server::{identifier, literal};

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

pub(crate) async fn pending(
    connection: &mut PgConnection,
    database: &str,
    requested: &BTreeMap<String, Option<String>>,
    library_paths: &BTreeMap<String, String>,
    installed: Option<&BTreeMap<String, String>>,
) -> Result<Vec<ExtensionChange>, PostgresError> {
    #[derive(FromRow)]
    struct Row {
        #[sqlx(flatten)]
        change: ExtensionChange,
        refusal: Option<String>,
    }
    let selecting = sqlx::query(
        "SELECT pg_catalog.set_config(name, coalesce($1 ->> name, reset_val), false) FROM pg_catalog.pg_settings
         WHERE name = ANY($2) AND setting <> coalesce($1 ->> name, reset_val) AND pg_catalog.has_parameter_privilege(name, 'SET')",
    );
    selecting.bind(Json(library_paths)).bind(PATHS).execute(&mut *connection).await?;
    let rows = sqlx::query_as::<_, Row>(include_str!("extensions.sql")).bind(Json(requested)).bind(installed.map(Json)).fetch_all(connection).await?;
    let (changes, refusals): (Vec<_>, Vec<_>) = rows.into_iter().map(|Row { change, refusal }| refusal.map_or(Ok(change), Err)).partition_result();
    PostgresError::unless(format_args!("database `{database}`"), refusals).map(|()| changes)
}
