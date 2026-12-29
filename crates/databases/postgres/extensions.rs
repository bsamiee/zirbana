use std::collections::BTreeMap;

use itertools::Itertools;
use serde::Serialize;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection};

use crate::databases::{Database, DatabaseSpec};
use crate::errors::PostgresError;
use crate::maintenance::{change, record_builds};
use crate::roles::assume;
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
        let wanted = databases
            .iter()
            .filter(|database| !database.extensions.is_empty())
            .into_group_map_by(|database| PATHS.into_iter().filter_map(|path| Some((path.to_owned(), database.setting(path)?.clone()))).collect::<BTreeMap<_, _>>());
        if wanted.is_empty() {
            return Ok(Default::default());
        }
        let template = cfg_select! {
            feature = "docker" => (self.hosting.container().is_some() && wanted.values().flatten().any(|database| !held.contains_key(database.name))).then_some("template1"),
            _ => None,
        };
        let resolving = self.with_cluster(template.unwrap_or(self.administrator.database), None, async |connection| {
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
    let mut found = rows.into_iter().map(|Row { database, change, refusal }| (database, refusal.map_or(Ok(change), Err))).into_group_map();
    let outcomes = requested.keys().map(|&database| {
        let (changes, refused): (Vec<_>, Vec<_>) = found.remove(database).into_iter().flatten().partition_result();
        let supplied = PostgresError::unless(format_args!("database `{database}`"), refused);
        supplied.map(|()| (database.to_owned(), changes)).map_err(|refusal| (database.to_owned(), refusal))
    });
    Ok(outcomes.collect())
}

// --- [EXECUTION]

pub(crate) async fn apply(connection: &mut PgConnection, (database, owner): (&str, &str), requested: &BTreeMap<String, Option<String>>, paths: &BTreeMap<String, String>) -> Result<(), PostgresError> {
    let holder = sqlx::query_scalar::<_, String>("SELECT pg_get_userbyid(datdba)::text FROM pg_catalog.pg_database WHERE datname = $1").bind(database).fetch_one(&mut *connection).await?;
    assume(&mut *connection, &[&holder]).await?;
    record_builds(&mut *connection, (database, owner)).await?;
    select_paths(connection, paths).await?;
    for outcome in resolved(connection, &BTreeMap::from([(database, requested)]), None).await? {
        let (_, changes) = outcome.map_err(|(_, refusal)| refusal)?;
        for update in changes {
            change(connection, database, update.statement()).await?;
        }
    }
    Ok(record_builds(connection, (database, owner)).await?)
}
