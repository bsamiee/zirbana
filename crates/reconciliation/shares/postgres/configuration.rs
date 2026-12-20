use std::collections::{BTreeMap, BTreeSet};

use futures::stream::{self, TryStreamExt};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use zirbana_document::catalog::postgres::installation::Installation;
use zirbana_document::catalog::postgres::{Setting, setting_names};

use super::server::{SUPERUSER, issued, refused};
use crate::error::SharesError;

pub(super) const PENDING_SETTINGS: &str = "|settings";

const STORED: &str = "SELECT lower(split_part(value, '=', 1)), substring(value FROM strpos(value, '=') + 1)
    FROM pg_db_role_setting s JOIN pg_database d ON d.oid = s.setdatabase, unnest(s.setconfig) value
    WHERE d.datname = current_database() AND s.setrole = 0";

const SETTINGS: &str = "SELECT lower(name), context FROM pg_catalog.pg_settings WHERE lower(name) = ANY($1)";

const LIBRARIES: &str = r"SELECT DISTINCT pg_catalog.format('LOAD %L',
        pg_catalog.regexp_replace(pg_proc.probin, $pattern$^\$libdir/([^/]+)$$pattern$, $replacement$\1$replacement$))
    FROM pg_catalog.pg_extension
    JOIN pg_catalog.pg_depend ON refclassid = 'pg_catalog.pg_extension'::pg_catalog.regclass AND refobjid = pg_extension.oid AND deptype = 'e'
    JOIN pg_catalog.pg_proc ON classid = 'pg_catalog.pg_proc'::pg_catalog.regclass AND objid = pg_proc.oid
    JOIN pg_catalog.pg_language ON pg_language.oid = prolang AND lanname = 'c'
    WHERE extname::text = ANY($1) AND pg_proc.probin IS NOT NULL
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

#[derive(Clone, Copy)]
enum Scope {
    Session,
    Placeholder,
}

async fn scoped<'declared>(connection: &mut PgConnection, database: &str, settings: &'declared BTreeMap<String, Setting>) -> Result<BTreeMap<String, (&'declared Setting, Scope)>, SharesError> {
    let invalid = |reason| SharesError::DatabaseConfiguration { database: database.to_owned(), reason };
    let declarations = setting_names(settings).map_err(|source| invalid(source.to_string()))?;
    let rejected = refused(SUPERUSER, database);
    let names = declarations.keys().map(String::as_str).collect::<Vec<_>>();
    let known = async |session: &mut PgConnection| sqlx::query_as::<_, (String, String)>(SETTINGS).bind(&names).fetch_all(session).await.map(|rows| rows.into_iter().collect::<BTreeMap<_, _>>());
    let catalog = known(connection).await.map_err(&rejected)?;
    let namespaces = declarations.keys().filter(|&name| !catalog.contains_key(name)).filter_map(|name| name.split_once('.').map(|(namespace, _)| namespace)).collect::<BTreeSet<_>>();
    let catalog = if namespaces.is_empty() {
        catalog
    } else {
        let libraries = sqlx::query_scalar::<_, String>(LIBRARIES).bind(namespaces.into_iter().collect::<Vec<_>>()).fetch_all(&mut *connection).await.map_err(&rejected)?;
        if libraries.is_empty() {
            catalog
        } else {
            for load in libraries {
                sqlx::raw_sql(AssertSqlSafe(load)).execute(&mut *connection).await.map_err(&rejected)?;
            }
            known(connection).await.map_err(rejected)?
        }
    };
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

async fn values(connection: &mut PgConnection, settings: &BTreeMap<String, (&Setting, Scope)>) -> Result<BTreeMap<String, String>, sqlx::Error> {
    stream::iter(settings.iter().map(Ok))
        .try_fold((connection, BTreeMap::new()), async |(session, mut values), (name, &(setting, scope))| {
            let raw = setting.to_string();
            let stored = match scope {
                Scope::Session => sqlx::query_scalar(CANONICAL).bind(name).bind(raw).fetch_one(&mut *session).await?,
                Scope::Placeholder => raw,
            };
            values.insert(name.clone(), stored);
            Ok((session, values))
        })
        .await
        .map(|(_, values)| values)
}

pub(super) async fn settings_drift(connection: &mut PgConnection, database: &str, settings: &BTreeMap<String, Setting>) -> Result<bool, SharesError> {
    let rejected = refused(SUPERUSER, database);
    let actual = sqlx::query_as::<_, (String, String)>(STORED).fetch_all(&mut *connection).await.map_err(&rejected)?;
    if settings.is_empty() {
        return Ok(!actual.is_empty());
    }
    let scopes = scoped(connection, database, settings).await?;
    let mut transaction = connection.begin().await.map_err(&rejected)?;
    let desired = values(&mut transaction, &scopes).await.map_err(&rejected)?;
    transaction.rollback().await.map_err(rejected)?;
    Ok(actual.into_iter().collect::<BTreeMap<_, _>>() != desired)
}

pub(super) async fn configured(connection: &mut PgConnection, database: &str, settings: &BTreeMap<String, Setting>) -> Result<bool, SharesError> {
    let rejected = refused(SUPERUSER, database);
    let scopes = scoped(connection, database, settings).await?;
    let mut transaction = connection.begin().await.map_err(&rejected)?;
    let current = sqlx::query_as::<_, (String, String)>(STORED).fetch_all(&mut *transaction).await.map_err(&rejected)?.into_iter().collect::<BTreeMap<_, _>>();
    let desired = values(&mut transaction, &scopes).await.map_err(&rejected)?;
    if current == desired {
        let waiting = sqlx::query_scalar(
            "SELECT coalesce(pg_catalog.right(pg_catalog.shobj_description(oid, 'pg_database'), pg_catalog.length($1)) = $1, false) FROM pg_catalog.pg_database WHERE datname = current_database()",
        )
        .bind(PENDING_SETTINGS)
        .fetch_one(&mut *transaction)
        .await
        .map_err(&rejected)?;
        transaction.rollback().await.map_err(rejected)?;
        return Ok(waiting);
    }
    for name in current.keys().filter(|&name| !desired.contains_key(name)) {
        let reset = sqlx::query_scalar("SELECT pg_catalog.format('ALTER DATABASE %I RESET %I', $1::text, $2::text)").bind(database).bind(name);
        issued(&mut transaction, reset).await.map_err(&rejected)?;
    }
    for (name, value) in desired.into_iter().filter(|(name, value)| current.get(name) != Some(value)) {
        let statement = match scopes.get(&name) {
            Some((_, Scope::Session)) => sqlx::query_scalar(APPLY).bind(database).bind(name).bind(value),
            _ => sqlx::query_scalar("SELECT pg_catalog.format('ALTER DATABASE %I SET %I TO %L', $1::text, $2::text, $3::text)").bind(database).bind(name).bind(value),
        };
        issued(&mut transaction, statement).await.map_err(&rejected)?;
    }
    pending(&mut transaction, database, true).await.map_err(&rejected)?;
    transaction.commit().await.map_err(rejected).map(|()| true)
}

pub(super) async fn pending(connection: &mut PgConnection, database: &str, waiting: bool) -> Result<(), sqlx::Error> {
    let mark = sqlx::query_scalar(
        "WITH found AS (
            SELECT datname, coalesce(pg_catalog.shobj_description(oid, 'pg_database'), '') AS own FROM pg_catalog.pg_database WHERE datname = $1
         )
         SELECT pg_catalog.format('COMMENT ON DATABASE %I IS %L', datname,
            CASE WHEN (pg_catalog.right(own, pg_catalog.length($2)) = $2) = $3::bool THEN own
                 WHEN $3 THEN own || $2 ELSE pg_catalog.left(own, -pg_catalog.length($2)) END)
         FROM found",
    )
    .bind(database)
    .bind(PENDING_SETTINGS)
    .bind(waiting);
    issued(connection, mark).await
}

pub const OBSERVE: &str = "
WITH files AS MATERIALIZED (SELECT * FROM pg_catalog.pg_file_settings),
managed AS (SELECT lower(name) AS key, setting FROM files
    WHERE sourcefile = current_setting('config_file') AND name IS NOT NULL AND setting IS NOT NULL)
SELECT json_build_object(
    'system', (pg_control_system()).system_identifier,
    'declared', coalesce((SELECT json_object_agg(key, setting) FROM managed WHERE key <> 'zirbana.revision'), '{}'),
    'contexts', (SELECT json_object_agg(lower(name), context) FROM pg_settings),
    'overrides', coalesce((SELECT json_agg(lower(name)) FROM files WHERE sourcefile = current_setting('data_directory') || '/postgresql.auto.conf' AND name IS NOT NULL), '[]'),
    'pending', coalesce((SELECT json_agg(lower(name)) FROM pg_settings WHERE pending_restart), '[]'),
    'loaded', coalesce((SELECT setting = current_setting('zirbana.revision', true) FROM managed WHERE key = 'zirbana.revision'), false)
        AND NOT EXISTS (SELECT FROM files WHERE error IS NOT NULL)
)";

pub const RELOAD: &str = "
DO $reload$
DECLARE reason text;
BEGIN
    SELECT string_agg(format('%s:%s %s %s', sourcefile, sourceline, name, error), E'\n')
    INTO reason FROM pg_file_settings WHERE error IS NOT NULL;
    IF reason IS NOT NULL THEN RAISE EXCEPTION '%', reason; END IF;
    IF NOT pg_reload_conf() THEN RAISE EXCEPTION 'PostgreSQL could not reload configuration'; END IF;
END
$reload$";

pub const LOADED: &str = "
SELECT coalesce(bool_and(setting = current_setting('zirbana.revision', true) AND applied), false)
FROM pg_file_settings WHERE sourcefile = current_setting('config_file') AND name = 'zirbana.revision'";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Configuration {
    system: u64,
    declared: BTreeMap<String, String>,
    contexts: BTreeMap<String, String>,
    overrides: BTreeSet<String>,
    pending: BTreeSet<String>,
    loaded: bool,
}

#[derive(Debug, Serialize)]
pub struct Changes {
    pub reload: BTreeSet<String>,
    pub restart: BTreeSet<String>,
    pub loaded: bool,
}

impl Changes {
    pub fn plan(answer: &[u8], server: &str, desired: &BTreeMap<String, String>, expected: Option<u64>) -> Result<Self, SharesError> {
        let Configuration { system, declared, contexts, overrides, mut pending, loaded } = zirbana_document::wire::read(answer)
            .map_err(|source| SharesError::Undecoded { call: crate::error::Call::Postgres { role: SUPERUSER.to_owned(), database: SUPERUSER.to_owned() }, source })?;
        let invalid = |reason| SharesError::ServerConfiguration { server: server.to_owned(), reason };
        match expected {
            Some(previous) if previous != system => return Err(invalid(format!("cluster {system} differs from recorded cluster {previous}"))),
            _ => (),
        }
        let replaced = overrides.iter().filter(|name| name.as_str() == "zirbana.revision" || desired.contains_key(*name)).join(", ");
        if !replaced.is_empty() {
            return Err(invalid(format!("postgresql.auto.conf overrides {replaced}")));
        }
        let changed = desired.keys().merge(declared.keys()).dedup().filter(|key| declared.get(*key) != desired.get(*key));
        let unsupported = changed
            .clone()
            .filter(|name| match contexts.get(*name).map(String::as_str) {
                Some("internal") => desired.contains_key(*name),
                None => desired.contains_key(*name) && !name.contains('.'),
                Some(_) => false,
            })
            .join(", ");
        if !unsupported.is_empty() {
            return Err(invalid(format!("cannot configure {unsupported}")));
        }
        let (reload, mut restart): (BTreeSet<_>, _) = changed.cloned().partition(|name| {
            contexts.get(name).is_some_and(|context| context != "postmaster")
                && !matches!(name.as_str(), "session_preload_libraries" | "local_preload_libraries")
                && !Installation::worker_restart_settings().contains(&name.as_str())
        });
        pending.append(&mut restart);
        Ok(Self { reload, restart: pending, loaded })
    }
}
