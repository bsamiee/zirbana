use std::collections::BTreeMap;

use itertools::Itertools;
use serde::Serialize;
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, Connection, FromRow, PgConnection};

use crate::connection::{identifier, literal};
use crate::databases::{Database, DatabaseSpec};
use crate::errors::PostgresError;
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
        let wanted = databases.iter().filter(|database| !database.extensions.is_empty()).collect::<Vec<_>>();
        if wanted.is_empty() {
            return Ok(Default::default());
        }
        let changes = self.endpoints.with_session(self.endpoints.database, async |connection| {
            let mut outcomes = Vec::with_capacity(wanted.len());
            for DatabaseSpec { name, extensions, settings, .. } in wanted {
                let installed = held.get(*name).map_or(const { &BTreeMap::new() }, |database| &database.extensions);
                let changes = changes(&mut *connection, name, extensions, &paths(settings), installed).await;
                outcomes.push(changes.map(|changes| ((*name).to_owned(), changes)).map_err(|failure| ((*name).to_owned(), failure)));
            }
            Ok(outcomes)
        });
        Ok(changes.await?.into_iter().partition_result())
    }
}

fn paths(settings: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.clone())).filter(|(name, _)| PATHS.contains(&name.as_str())).collect()
}

async fn installed(connection: &mut PgConnection) -> Result<BTreeMap<String, String>, sqlx::Error> {
    sqlx::query_as("SELECT extname::text, extversion FROM pg_catalog.pg_extension").fetch_all(connection).await.map(|rows| rows.into_iter().collect())
}

async fn changes(
    connection: &mut PgConnection,
    database: &str,
    requested: &BTreeMap<String, Option<String>>,
    paths: &BTreeMap<String, String>,
    held: &BTreeMap<String, String>,
) -> Result<Vec<ExtensionChange>, PostgresError> {
    #[derive(FromRow)]
    struct Row {
        #[sqlx(flatten)]
        change: ExtensionChange,
        refusal: Option<String>,
    }
    let mut transaction = connection.begin().await?;
    select_paths(&mut transaction, paths).await?;
    let rows = sqlx::query_as::<_, Row>(include_str!("extensions.sql")).bind(Json(requested)).bind(Json(held)).fetch_all(&mut *transaction).await?;
    transaction.rollback().await?;
    let (changes, refused): (Vec<_>, Vec<_>) =
        rows.into_iter().map(|Row { change, refusal }| refusal.map_or(Ok(change.clone()), |reason| Err(format!("extension {} {reason}", change.name)))).partition_result();
    refused.is_empty().then_some(changes).ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), refused.iter().format(", ")))
}

async fn select_paths(connection: &mut PgConnection, paths: &BTreeMap<String, String>) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_catalog.set_config(key, value, true) FROM jsonb_each_text($1) WHERE pg_catalog.current_setting(key) <> value").bind(Json(paths)).execute(connection).await.map(drop)
}

// --- [EXECUTION]

pub(crate) async fn apply(connection: &mut PgConnection, database: &str, requested: &BTreeMap<String, Option<String>>, paths: &BTreeMap<String, String>) -> Result<(), PostgresError> {
    let mut transaction = connection.begin().await?;
    let held = installed(&mut transaction).await?;
    let changes = changes(&mut transaction, database, requested, paths, &held).await?;
    select_paths(&mut transaction, paths).await?;
    for change in changes {
        sqlx::raw_sql(AssertSqlSafe(change.statement())).execute(&mut *transaction).await?;
    }
    Ok(transaction.commit().await?)
}
