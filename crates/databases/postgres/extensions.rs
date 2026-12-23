use std::collections::BTreeMap;

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Serialize;
use sqlx::types::Json;
use sqlx::{Connection, FromRow, PgConnection};

use crate::connection::{execute_formatted, existing_databases};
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

#[derive(Debug, Clone, Copy)]
pub struct ExtensionRequest<'request> {
    pub extensions: &'request BTreeMap<String, Option<String>>,
    pub settings: &'request BTreeMap<String, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Server<'_> {
    pub async fn extension_changes(&self, requested: &BTreeMap<&str, ExtensionRequest<'_>>) -> Result<BTreeMap<String, Vec<ExtensionChange>>, NEVec<PostgresError>> {
        let wanted = requested.iter().filter(|(_, request)| !request.extensions.is_empty()).collect::<Vec<_>>();
        if wanted.is_empty() {
            return Ok(BTreeMap::new());
        }
        let names = wanted.iter().map(|(name, _)| **name).collect::<Vec<_>>();
        let existing = self.endpoints.with_session(self.endpoints.database, async |connection| Ok(existing_databases(connection, &names).await?)).await?;
        let installed = stream::iter(wanted)
            .map(async |(&name, &ExtensionRequest { extensions, settings })| {
                let held = OptionFuture::from(existing.contains(name).then(|| self.endpoints.with_session(name, async |connection| Ok(installed(connection).await?)))).await.transpose()?;
                Ok::<_, PostgresError>((name, extensions, paths(settings), held.unwrap_or_default()))
            })
            .buffered(self.concurrency.get())
            .collect::<Vec<_>>()
            .await;
        let changes = self.endpoints.with_session(self.endpoints.database, async |connection| {
            let mut outcomes = Vec::with_capacity(installed.len());
            for database in installed {
                outcomes.push(match database {
                    Ok((name, extensions, paths, held)) => changes(&mut *connection, name, extensions, &paths, &held).await.map(|changes| (name.to_owned(), changes)),
                    Err(error) => Err(error),
                });
            }
            Ok(outcomes)
        });
        let (changes, failures): (_, Vec<_>) = changes.await?.into_iter().partition_result();
        NEVec::try_from_vec(failures).map_or(Ok(changes), Err)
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
    for ExtensionChange { name, installed, version, .. } in changes {
        let statement = match installed {
            None => "SELECT pg_catalog.format('CREATE EXTENSION %I VERSION %L', $1::text, $2::text)",
            Some(_) => "SELECT pg_catalog.format('ALTER EXTENSION %I UPDATE TO %L', $1::text, $2::text)",
        };
        execute_formatted(&mut transaction, sqlx::query_scalar(statement).bind(name).bind(version)).await?;
    }
    Ok(transaction.commit().await?)
}
