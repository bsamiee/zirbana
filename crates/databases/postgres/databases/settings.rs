use std::collections::BTreeMap;

use sqlx::{Connection, PgConnection, types::Json};

use crate::{errors::PostgresError, server::LOCAL_COMMIT, server::execute};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const CHANGES: &str = include_str!("settings.sql");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum UndeclaredSettings {
    #[default]
    Reset,
    Keep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings<'spec> {
    pub declared: &'spec BTreeMap<String, String>,
    pub undeclared: UndeclaredSettings,
}

impl Settings<'_> {
    pub(crate) async fn changes(self, connection: &mut PgConnection, database: &str) -> Result<Option<String>, PostgresError> {
        const LOAD_LIBRARIES: &str = r"DO $body$ DECLARE library text; BEGIN
    FOR library IN SELECT DISTINCT regexp_replace(probin, '^\$libdir/([^/]+)$', '\1')
        FROM pg_catalog.pg_proc JOIN pg_catalog.pg_depend ON classid = 'pg_catalog.pg_proc'::regclass AND objid = pg_proc.oid
        WHERE refclassid = 'pg_catalog.pg_extension'::regclass AND deptype = 'e' AND probin IS NOT NULL AND current_setting('is_superuser')::bool
    LOOP EXECUTE format('LOAD %L', library); END LOOP;
END $body$";
        match self.compare(connection, database).await? {
            Some(_) if self.declared.keys().any(|name| name.contains('.')) => {
                sqlx::raw_sql(LOAD_LIBRARIES).execute(&mut *connection).await?;
                self.compare(connection, database).await
            }
            changes => Ok(changes),
        }
    }

    pub(crate) async fn apply(self, connection: &mut PgConnection, database: &str) -> Result<(), PostgresError> {
        let mut savepoint = connection.begin().await?;
        let changes = self.changes(&mut savepoint, database).await?;
        savepoint.rollback().await?;
        Ok(execute(connection, format!("{LOCAL_COMMIT}; {}", changes.unwrap_or_default())).await?)
    }

    async fn compare(self, connection: &mut PgConnection, database: &str) -> Result<Option<String>, PostgresError> {
        let query = sqlx::query_as::<_, (Option<String>, Option<String>)>(CHANGES).bind(Json(self.declared)).bind(self.undeclared == UndeclaredSettings::Reset);
        let (unusable, changes) = query.fetch_one(connection).await?;
        unusable.map_or(Ok(changes), |names| Err(PostgresError::refused(format_args!("database `{database}`"), format_args!("cannot hold settings {names}"))))
    }
}
