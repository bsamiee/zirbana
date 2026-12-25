use std::collections::BTreeMap;

use futures::future::OptionFuture;
use itertools::Itertools;
use sqlx::types::Json;
use sqlx::{Connection, PgConnection};

use crate::connection::{execute, identifier};
use crate::errors::PostgresError;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const CHANGES: &str = include_str!("database_settings.sql");

const LOAD_LIBRARIES: &str = r"DO $body$ DECLARE library text; BEGIN
    FOR library IN SELECT DISTINCT regexp_replace(probin, '^\$libdir/([^/]+)$', '\1')
        FROM pg_catalog.pg_proc JOIN pg_catalog.pg_depend ON classid = 'pg_catalog.pg_proc'::regclass AND objid = pg_proc.oid
        WHERE refclassid = 'pg_catalog.pg_extension'::regclass AND deptype = 'e' AND probin IS NOT NULL AND current_setting('is_superuser')::bool
    LOOP EXECUTE format('LOAD %L', library); END LOOP;
END $body$";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn pending(connection: &mut PgConnection, database: &str, settings: &BTreeMap<String, String>) -> Result<Option<String>, PostgresError> {
    match changes(connection, database, settings).await? {
        Some(_) if has_custom(settings) => {
            load_libraries(connection, settings).await?;
            changes(connection, database, settings).await
        }
        settled => Ok(settled),
    }
}

pub(crate) async fn apply(connection: &mut PgConnection, database: &str, settings: &BTreeMap<String, String>) -> Result<(), PostgresError> {
    load_libraries(connection, settings).await?;
    let mut savepoint = connection.begin().await?;
    let changes = changes(&mut savepoint, database, settings).await?;
    savepoint.rollback().await?;
    Ok(OptionFuture::from(changes.map(|statements| execute(connection, statements))).await.unwrap_or(Ok(()))?)
}

fn has_custom(settings: &BTreeMap<String, String>) -> bool { settings.keys().any(|name| name.contains('.')) }

async fn load_libraries(connection: &mut PgConnection, settings: &BTreeMap<String, String>) -> Result<(), sqlx::Error> {
    let loading = has_custom(settings).then(|| sqlx::raw_sql(LOAD_LIBRARIES).execute(connection));
    OptionFuture::from(loading).await.transpose().map(drop)
}

async fn changes(connection: &mut PgConnection, database: &str, settings: &BTreeMap<String, String>) -> Result<Option<String>, PostgresError> {
    let query = sqlx::query_as::<_, (Option<String>, Option<String>)>(CHANGES).bind(Json(settings));
    let (unusable, changes) = query.fetch_one(connection).await?;
    unusable.map_or(Ok(changes), |names| Err(PostgresError::refused(format_args!("database `{database}`"), format_args!("cannot hold settings {names}"))))
}

pub(crate) async fn limit_temp_files(connection: &mut PgConnection, database: &str, roles: &[String], kibibytes: Option<i32>) -> Result<(), sqlx::Error> {
    let limit = kibibytes.map_or_else(|| "RESET temp_file_limit".to_owned(), |limit| format!("SET temp_file_limit = {limit}"));
    execute(connection, roles.iter().map(|role| format!("ALTER ROLE {} IN DATABASE {} {limit}", identifier(role), identifier(database))).join("; ")).await
}
