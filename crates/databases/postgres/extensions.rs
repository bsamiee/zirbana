use std::collections::{BTreeMap, BTreeSet};

use futures::stream::{self, StreamExt};
use nonempty_collections::NEVec;
use serde::Serialize;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use validated::Validated;

use self::catalog::{CONTROL_PATH, Catalog, ExtensionCatalogs, installed};
use crate::connection::{ADMINISTRATOR, existing_databases, query_error};
use crate::errors::PostgresError;
use crate::server::Server;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod catalog;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Extension {
    pub name: String,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExtensionChange {
    pub name: String,
    pub installed: Option<String>,
    pub version: String,
    pub dependency: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct ExtensionRequest<'request> {
    pub extensions: &'request BTreeSet<Extension>,
    pub settings: &'request BTreeMap<String, String>,
}

impl ExtensionRequest<'_> {
    pub(crate) fn path(self) -> Option<String> { self.settings.iter().find(|(name, _)| name.eq_ignore_ascii_case(CONTROL_PATH)).map(|(_, path)| path.clone()) }
}

struct NewDatabaseSource {
    inherited: BTreeMap<String, String>,
    has_baseline: bool,
    session: String,
    role_path: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Server<'_> {
    pub async fn extension_changes(&self, requested: &BTreeMap<&str, ExtensionRequest<'_>>) -> Result<BTreeMap<String, Vec<ExtensionChange>>, NEVec<PostgresError>> {
        let wanted = requested.iter().filter(|(_, request)| !request.extensions.is_empty()).map(|(&name, &request)| (name, request)).collect::<Vec<_>>();
        if wanted.is_empty() {
            return Ok(BTreeMap::new());
        }
        let failed = query_error(ADMINISTRATOR, ADMINISTRATOR);
        let (existing, catalogs) = self
            .endpoints
            .with_session(ADMINISTRATOR, async |connection| {
                let names = wanted.iter().map(|&(name, _)| name).collect::<Vec<_>>();
                let existing = existing_databases(&mut *connection, &names).await.map_err(&failed)?;
                let catalogs = ExtensionCatalogs::read(&mut *connection).await.map_err(&failed)?;
                Ok((existing, catalogs))
            })
            .await?;
        let (live, fresh): (Vec<_>, Vec<_>) = wanted.into_iter().partition(|(name, _)| existing.contains(*name));
        let installed = stream::iter(live)
            .map(async |(name, request)| {
                let changes = self.endpoints.with_session(name, async |connection| catalogs.installed_changes(connection, name, request).await).await;
                changes.map(|changes| (name.to_owned(), changes))
            })
            .buffered(self.concurrency.get())
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Validated<BTreeMap<_, _>, _>>();
        let proposed = self.changes_for_new_databases(&catalogs, fresh).await;
        installed.map2(proposed, |present, missing| present.into_iter().chain(missing).filter(|(_, changes)| !changes.is_empty()).collect()).ok()
    }

    pub(crate) async fn changes_for_new_databases(
        &self,
        catalogs: &ExtensionCatalogs,
        requested: Vec<(&str, ExtensionRequest<'_>)>,
    ) -> Validated<BTreeMap<String, Vec<ExtensionChange>>, PostgresError> {
        if requested.is_empty() {
            return Validated::Good(BTreeMap::new());
        }
        let source = match self.new_database_source().await {
            Ok(Some(source)) => source,
            Ok(None) => return Validated::Good(BTreeMap::new()),
            Err(error) => return Validated::fail(error),
        };
        let NewDatabaseSource { session, inherited, has_baseline, role_path } = source;
        let proposed = self.endpoints.with_session(&session, async |connection| {
            let current: String = sqlx::query_scalar("SELECT pg_catalog.current_setting($1)").bind(CONTROL_PATH).fetch_one(&mut *connection).await.map_err(query_error(ADMINISTRATOR, &session))?;
            let mut outcomes = Vec::with_capacity(requested.len());
            for (name, request) in requested {
                let declared = request.path();
                let path = role_path.as_deref().or(declared.as_deref());
                if has_baseline || path.is_some() {
                    outcomes.push(catalogs.changes(&mut *connection, name, request.extensions, &inherited, &current, path).await.map(|changes| (name.to_owned(), changes)));
                }
            }
            Ok(outcomes)
        });
        match proposed.await {
            Ok(outcomes) => outcomes.into_iter().collect(),
            Err(error) => Validated::fail(error),
        }
    }

    async fn new_database_source(&self) -> Result<Option<NewDatabaseSource>, PostgresError> {
        const TEMPLATE: &str = "template1";
        let (accepting, role_path, regular): (Option<bool>, Option<String>, Option<String>) = self
            .endpoints
            .with_session(ADMINISTRATOR, async |connection| {
                sqlx::query_as(
                    "WITH account AS (SELECT oid FROM pg_catalog.pg_roles WHERE rolname = current_user),
                          paths AS (SELECT s.setdatabase, s.setrole, substring(config FROM strpos(config, '=') + 1) AS path
                                    FROM pg_catalog.pg_db_role_setting s CROSS JOIN LATERAL unnest(s.setconfig) AS configs(config)
                                    WHERE pg_catalog.split_part(config, '=', 1) = $1)
                     SELECT (SELECT datallowconn FROM pg_catalog.pg_database WHERE datname = $2),
                            (SELECT path FROM paths p JOIN account a ON p.setrole = a.oid WHERE p.setdatabase = 0),
                            (SELECT d.datname::text FROM pg_catalog.pg_database d WHERE d.datallowconn AND NOT EXISTS (
                               SELECT FROM paths p WHERE p.setdatabase = d.oid AND p.setrole IN (0, (SELECT oid FROM account))
                             ) ORDER BY (d.datname = current_database()) DESC, d.datname LIMIT 1)",
                )
                .bind(CONTROL_PATH)
                .bind(TEMPLATE)
                .fetch_one(connection)
                .await
                .map_err(query_error(ADMINISTRATOR, ADMINISTRATOR))
            })
            .await?;
        if accepting == Some(false) {
            return Ok(None);
        }
        let inherited = self.endpoints.with_session(TEMPLATE, async |connection| installed(connection).await.map_err(query_error(ADMINISTRATOR, TEMPLATE))).await?;
        Ok(Some(NewDatabaseSource { inherited, has_baseline: regular.is_some(), session: regular.unwrap_or_else(|| ADMINISTRATOR.to_owned()), role_path }))
    }
}

// --- [EXECUTION]

pub(crate) async fn apply(connection: &mut PgConnection, database: &str, requested: &BTreeSet<Extension>) -> Result<(), PostgresError> {
    let failed = query_error(ADMINISTRATOR, database);
    let mut transaction = connection.begin().await.map_err(&failed)?;
    let catalog = Catalog::read(&mut transaction).await.map_err(&failed)?;
    let held = installed(&mut transaction).await.map_err(&failed)?;
    for change in catalog.changes(&mut transaction, database, requested, &held).await? {
        install(&mut transaction, &change).await.map_err(&failed)?;
    }
    transaction.commit().await.map_err(failed)
}

async fn install(connection: &mut PgConnection, change: &ExtensionChange) -> Result<(), sqlx::Error> {
    let statement = sqlx::query_scalar::<_, String>(
        "SELECT CASE WHEN e.oid IS NULL THEN pg_catalog.format('CREATE EXTENSION %I VERSION %L CASCADE', $1::text, $2::text)
                     ELSE pg_catalog.format('ALTER EXTENSION %I UPDATE TO %L', $1::text, $2::text) END
         FROM (VALUES (1)) present(slot)
         LEFT JOIN pg_catalog.pg_extension e ON e.extname::text = $1
         WHERE e.extversion IS DISTINCT FROM $2",
    )
    .bind(&change.name)
    .bind(&change.version)
    .fetch_optional(&mut *connection)
    .await?;
    match statement {
        Some(statement) => sqlx::raw_sql(AssertSqlSafe(statement)).execute(connection).await.map(drop),
        None => Ok(()),
    }
}
