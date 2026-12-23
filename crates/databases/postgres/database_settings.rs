use std::collections::{BTreeMap, BTreeSet};

use futures::stream::{self, TryStreamExt};
use itertools::Itertools;
use sqlx::postgres::PgBindIterExt;
use sqlx::{AssertSqlSafe, Connection, PgConnection};

use crate::connection::{ADMINISTRATOR, execute_formatted, query_error};
use crate::errors::PostgresError;
use crate::extensions::catalog::CONTROL_PATH;
use crate::ownership::{Mark, set_settings_pending};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const IDLE_IN_TRANSACTION_TIMEOUT: &str = "1min";
pub(crate) const TEMP_FILE_LIMIT: &str = "temp_file_limit";
const IDLE_SETTING: &str = "idle_in_transaction_session_timeout";

const STORED: &str = "SELECT lower(split_part(value, '=', 1)), substring(value FROM strpos(value, '=') + 1)
    FROM pg_db_role_setting s JOIN pg_database d ON d.oid = s.setdatabase, unnest(s.setconfig) value
    WHERE d.datname = current_database() AND s.setrole = 0";

const ROLE_SETTINGS: &str = "SELECT r.rolname::text, split_part(config, '=', 1)
    FROM pg_catalog.pg_db_role_setting s JOIN pg_catalog.pg_roles r ON r.oid = s.setrole
    JOIN pg_catalog.pg_database d ON d.oid = s.setdatabase, unnest(s.setconfig) config
    WHERE d.datname = current_database() AND r.rolname::text = ANY($1)
    AND split_part(config, '=', 1) = ANY($2)";

const SETTINGS: &str = "SELECT lower(name), context FROM pg_catalog.pg_settings WHERE lower(name) = ANY($1)";

const LIBRARIES: &str = r"SELECT DISTINCT pg_catalog.format('LOAD %L',
        pg_catalog.regexp_replace(pg_proc.probin, $pattern$^\$libdir/([^/]+)$$pattern$, $replacement$\1$replacement$))
    FROM pg_catalog.pg_extension
    JOIN pg_catalog.pg_depend ON refclassid = 'pg_catalog.pg_extension'::pg_catalog.regclass AND refobjid = pg_extension.oid AND deptype = 'e'
    JOIN pg_catalog.pg_proc ON classid = 'pg_catalog.pg_proc'::pg_catalog.regclass AND objid = pg_proc.oid
    JOIN pg_catalog.pg_language ON pg_language.oid = prolang AND lanname = 'c'
    WHERE pg_proc.probin IS NOT NULL AND (extname::text = ANY($1)) = $2
    ORDER BY 1";

const CANONICAL: &str = "WITH original AS MATERIALIZED (
        SELECT pg_catalog.current_setting($1) AS value
    ), changed AS MATERIALIZED (
        SELECT pg_catalog.set_config($1, $2, true) AS wanted, value FROM original
    ), restored AS MATERIALIZED (
        SELECT pg_catalog.set_config($1, value, true), wanted FROM changed
    ) SELECT wanted FROM restored";

const APPLY: &str = "SELECT pg_catalog.format('DO %L', pg_catalog.format($body$
    DECLARE original text := pg_catalog.current_setting(%1$L);
    BEGIN
        PERFORM pg_catalog.set_config(%1$L, %2$L, true);
        ALTER DATABASE %3$I SET %1$I FROM CURRENT;
        PERFORM pg_catalog.set_config(%1$L, original, true);
    END;
$body$, $2::text, $3::text, $1::text))";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Scope {
    Session,
    Placeholder,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn scoped<'declared>(connection: &mut PgConnection, database: &str, settings: &'declared BTreeMap<String, String>) -> Result<BTreeMap<String, (&'declared str, Scope)>, PostgresError> {
    let invalid = |reason| PostgresError::DatabaseConfiguration { database: database.to_owned(), reason };
    let mut declarations = BTreeMap::new();
    for (name, value) in settings {
        let lower = name.to_ascii_lowercase();
        (declarations.insert(lower, value.as_str()).is_none()).then_some(()).ok_or_else(|| invalid(format!("setting `{name}` is named more than once")))?;
    }
    let failed = query_error(ADMINISTRATOR, database);
    let known = async |session: &mut PgConnection| {
        sqlx::query_as::<_, (String, String)>(SETTINGS).bind(declarations.keys().map(String::as_str).bind_iter()).fetch_all(session).await.map(|rows| rows.into_iter().collect::<BTreeMap<_, _>>())
    };
    let mut catalog = known(connection).await.map_err(&failed)?;
    let namespaces = declarations.keys().filter(|&name| !catalog.contains_key(name)).filter_map(|name| name.split_once('.').map(|(namespace, _)| namespace)).collect::<BTreeSet<_>>();
    if !namespaces.is_empty() {
        for matched in [true, false] {
            let libraries = sqlx::query_scalar::<_, String>(LIBRARIES).bind(namespaces.iter().copied().bind_iter()).bind(matched).fetch_all(&mut *connection).await.map_err(&failed)?;
            let loaded = !libraries.is_empty();
            for load in libraries {
                sqlx::raw_sql(AssertSqlSafe(load)).execute(&mut *connection).await.map_err(&failed)?;
            }
            if loaded {
                catalog = known(connection).await.map_err(&failed)?;
            }
            if !declarations.keys().any(|name| name.contains('.') && !catalog.contains_key(name)) {
                break;
            }
        }
    }
    let (usable, unavailable): (BTreeMap<_, _>, Vec<_>) = declarations
        .into_iter()
        .map(|(name, value)| {
            let scope = match (name.as_str(), catalog.get(&name).map(String::as_str)) {
                ("role" | "session_authorization" | "transaction_deferrable" | "transaction_isolation" | "transaction_read_only", _) => None,
                (_, Some("user" | "superuser")) => Some(Scope::Session),
                (key, None) if key.contains('.') => Some(Scope::Placeholder),
                _ => None,
            };
            match scope {
                Some(scope) => Ok((name, (value, scope))),
                None => Err(name),
            }
        })
        .partition_result();
    unavailable.is_empty().then_some(usable).ok_or_else(|| invalid(format!("settings have no database scope: {}", unavailable.join(", "))))
}

async fn values(connection: &mut PgConnection, settings: &BTreeMap<String, (&str, Scope)>) -> Result<BTreeMap<String, String>, sqlx::Error> {
    stream::iter(settings.iter().map(Ok))
        .try_fold((connection, BTreeMap::new()), async |(session, mut values), (name, &(raw, scope))| {
            let stored = match scope {
                Scope::Session => sqlx::query_scalar(CANONICAL).bind(name).bind(raw).fetch_one(&mut *session).await?,
                Scope::Placeholder => raw.to_owned(),
            };
            values.insert(name.clone(), stored);
            Ok((session, values))
        })
        .await
        .map(|(_, values)| values)
}

pub(crate) async fn observe(connection: &mut PgConnection, database: &str, roles: &[&str], settings: &BTreeMap<String, String>) -> Result<(bool, Option<String>), PostgresError> {
    let failed = query_error(ADMINISTRATOR, database);
    let actual = sqlx::query_as::<_, (String, String)>(STORED).fetch_all(&mut *connection).await.map_err(&failed)?.into_iter().collect::<BTreeMap<_, _>>();
    let path = actual.get(CONTROL_PATH).cloned();
    if settings.is_empty() {
        return Ok((!actual.is_empty(), path));
    }
    let scopes = scoped(connection, database, settings).await?;
    let mut transaction = connection.begin().await.map_err(&failed)?;
    let desired = values(&mut transaction, &scopes).await.map_err(&failed)?;
    let conflicted = !role_settings(&mut transaction, roles, &desired).await.map_err(&failed)?.is_empty();
    transaction.rollback().await.map_err(failed)?;
    Ok((actual != desired || conflicted, path))
}

pub(crate) async fn apply(connection: &mut PgConnection, database: &str, roles: &[String], owner: &str, settings: &BTreeMap<String, String>) -> Result<bool, PostgresError> {
    let failed = query_error(ADMINISTRATOR, database);
    let scopes = scoped(connection, database, settings).await?;
    let mut transaction = connection.begin().await.map_err(&failed)?;
    let current = sqlx::query_as::<_, (String, String)>(STORED).fetch_all(&mut *transaction).await.map_err(&failed)?.into_iter().collect::<BTreeMap<_, _>>();
    let desired = values(&mut transaction, &scopes).await.map_err(&failed)?;
    let conflicting = role_settings(&mut transaction, roles, &desired).await.map_err(&failed)?;
    if current == desired && conflicting.is_empty() {
        let waiting = Mark::read(&mut transaction, database, owner).await.map_err(&failed)?.is_some_and(|mark| mark.settings_pending);
        transaction.rollback().await.map_err(failed)?;
        return Ok(waiting);
    }
    for name in current.keys().filter(|&name| !desired.contains_key(name)) {
        let reset = sqlx::query_scalar("SELECT pg_catalog.format('ALTER DATABASE %I RESET %I', $1::text, $2::text)").bind(database).bind(name);
        execute_formatted(&mut transaction, reset).await.map_err(&failed)?;
    }
    for (role, name) in conflicting {
        let reset = sqlx::query_scalar("SELECT pg_catalog.format('ALTER ROLE %I IN DATABASE %I RESET %I', $1::text, $2::text, $3::text)").bind(role).bind(database).bind(name);
        execute_formatted(&mut transaction, reset).await.map_err(&failed)?;
    }
    if !desired.contains_key(IDLE_SETTING) && (current.contains_key(IDLE_SETTING) || desired.contains_key(TEMP_FILE_LIMIT)) {
        let default = sqlx::query_scalar(
            "SELECT string_agg(pg_catalog.format('ALTER ROLE %I IN DATABASE %I SET idle_in_transaction_session_timeout = %L', account, $1::text, $2::text), ';')
             FROM unnest($3::text[]) roles(account)",
        )
        .bind(database)
        .bind(IDLE_IN_TRANSACTION_TIMEOUT)
        .bind(roles);
        execute_formatted(&mut transaction, default).await.map_err(&failed)?;
    }
    for (name, value) in desired.into_iter().filter(|(name, value)| current.get(name) != Some(value)) {
        let statement = match scopes.get(&name) {
            Some((_, Scope::Session))
                if !matches!(name.as_str(), "default_transaction_read_only" | "statement_timeout" | "lock_timeout" | "transaction_timeout" | IDLE_SETTING | "idle_session_timeout") =>
                sqlx::query_scalar(APPLY).bind(database).bind(name).bind(value),
            _ => sqlx::query_scalar("SELECT pg_catalog.format('ALTER DATABASE %I SET %I TO %L', $1::text, $2::text, $3::text)").bind(database).bind(name).bind(value),
        };
        execute_formatted(&mut transaction, statement).await.map_err(&failed)?;
    }
    set_settings_pending(&mut transaction, database, owner, true).await.map_err(&failed)?;
    transaction.commit().await.map_err(failed).map(|()| true)
}

async fn role_settings(connection: &mut PgConnection, roles: &[impl AsRef<str>], desired: &BTreeMap<String, String>) -> Result<Vec<(String, String)>, sqlx::Error> {
    let names = [TEMP_FILE_LIMIT, IDLE_SETTING].into_iter().filter(|name| desired.contains_key(*name));
    sqlx::query_as(ROLE_SETTINGS).bind(roles.iter().map(AsRef::as_ref).bind_iter()).bind(names.bind_iter()).fetch_all(connection).await
}

pub(crate) async fn set_extension_path(connection: &mut PgConnection, database: &str, owner: &str, path: Option<&str>) -> Result<(), sqlx::Error> {
    let mut transaction = connection.begin().await?;
    let statement = sqlx::query_scalar(
        "SELECT CASE WHEN $3::text IS NULL THEN pg_catalog.format('ALTER DATABASE %I RESET %I', $1::text, $2::text)
                     ELSE pg_catalog.format('ALTER DATABASE %I SET %I TO %L', $1::text, $2::text, $3::text) END",
    )
    .bind(database)
    .bind(CONTROL_PATH)
    .bind(path);
    execute_formatted(&mut transaction, statement).await?;
    set_settings_pending(&mut transaction, database, owner, true).await?;
    transaction.commit().await
}

pub(crate) async fn set_temp_file_limit(connection: &mut PgConnection, database: &str, roles: &[String], kibibytes: i32) -> Result<(), sqlx::Error> {
    let statement = sqlx::query_scalar(
        "SELECT string_agg(
             format('ALTER ROLE %1$I IN DATABASE %2$I SET temp_file_limit = %3$s', account, $1::text, $3::int) ||
             CASE WHEN EXISTS (SELECT FROM pg_db_role_setting s CROSS JOIN LATERAL unnest(s.setconfig) entry
                               WHERE s.setdatabase = (SELECT oid FROM pg_database WHERE datname = $1) AND s.setrole = 0
                                 AND starts_with(entry, 'idle_in_transaction_session_timeout=')) THEN ''
                  ELSE format('; ALTER ROLE %I IN DATABASE %I SET idle_in_transaction_session_timeout = %L', account, $1::text, $2::text) END, ';')
         FROM unnest($4::text[]) roles(account)",
    )
    .bind(database)
    .bind(IDLE_IN_TRANSACTION_TIMEOUT)
    .bind(kibibytes)
    .bind(roles);
    execute_formatted(connection, statement).await
}
