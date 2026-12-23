use std::collections::BTreeMap;

use sqlx::types::Json;
use sqlx::{AssertSqlSafe, Connection, PgConnection};

use crate::connection::execute_formatted;
use crate::errors::PostgresError;

// --- [VALUES] --------------------------------------------------------------------------

const LOAD_LIBRARIES: &str = r"DO $body$ DECLARE library text; BEGIN
    FOR library IN SELECT DISTINCT regexp_replace(probin, '^\$libdir/([^/]+)$', '\1')
        FROM pg_catalog.pg_proc JOIN pg_catalog.pg_depend ON classid = 'pg_catalog.pg_proc'::regclass AND objid = pg_proc.oid
        WHERE refclassid = 'pg_catalog.pg_extension'::regclass AND deptype = 'e' AND probin IS NOT NULL AND current_setting('is_superuser')::bool
    LOOP EXECUTE format('LOAD %L', library); END LOOP;
END $body$";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn pending(connection: &mut PgConnection, database: &str, settings: &BTreeMap<String, String>) -> Result<Option<String>, PostgresError> {
    if settings.keys().any(|name| name.contains('.')) {
        sqlx::raw_sql(LOAD_LIBRARIES).execute(&mut *connection).await?;
    }
    let mut transaction = connection.begin().await?;
    let (unusable, changes) = sqlx::query_as::<_, (Option<String>, Option<String>)>(include_str!("database_settings.sql")).bind(Json(settings)).fetch_one(&mut *transaction).await?;
    transaction.rollback().await?;
    unusable.map_or(Ok(changes), |names| Err(PostgresError::refused(format_args!("database `{database}`"), format_args!("cannot hold settings {names}"))))
}

pub(crate) async fn apply(connection: &mut PgConnection, database: &str, settings: &BTreeMap<String, String>) -> Result<(), PostgresError> {
    if let Some(changes) = pending(connection, database, settings).await? {
        sqlx::raw_sql(AssertSqlSafe(changes)).execute(connection).await?;
    }
    Ok(())
}

pub(crate) async fn limit_temp_files(connection: &mut PgConnection, database: &str, roles: &[String], kibibytes: Option<i32>) -> Result<(), sqlx::Error> {
    let statement = sqlx::query_scalar(
        "SELECT string_agg(format('ALTER ROLE %I IN DATABASE %I %s', role, $1::text, coalesce('SET temp_file_limit = ' || $2::int, 'RESET temp_file_limit')), '; ') FROM unnest($3::text[]) role",
    );
    execute_formatted(connection, statement.bind(database).bind(kibibytes).bind(roles)).await
}
