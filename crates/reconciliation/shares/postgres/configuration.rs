use std::collections::{BTreeMap, BTreeSet};

use futures::stream::{self, TryStreamExt};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgBindIterExt;
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use zirbana::catalog::postgres::installation::Installation;
use zirbana::catalog::postgres::{EngineRole, Setting, engine_role, setting_names};

use super::IDLE;
use super::server::{SUPERUSER, issued, refused};
use crate::errors::ShareFailure;

pub(super) const PENDING_SETTINGS: &str = "|settings";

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

#[must_use]
pub fn render(inherited: &str, settings: &BTreeMap<String, String>) -> Vec<u8> {
    let literal = |value: &str| value.replace('\\', "\\\\").replace('\'', "''").replace('\n', "\\n").replace('\r', "\\r");
    let parameters = core::iter::once(("include_if_exists", inherited))
        .chain(settings.iter().map(|(name, value)| (name.as_str(), value.as_str())))
        .format_with("", |(name, value), out| out(&format_args!("{name} = '{}'\n", literal(value))));
    let body = parameters.to_string();
    let revision = hex::encode(hmac_sha256::Hash::hash(body.as_bytes()));
    format!("{body}zirbana.revision = '{revision}'\n").into_bytes()
}

#[derive(Clone, Copy)]
enum Scope {
    Session,
    Placeholder,
}

async fn scoped<'declared>(connection: &mut PgConnection, database: &str, settings: &'declared BTreeMap<String, Setting>) -> Result<BTreeMap<String, (&'declared Setting, Scope)>, ShareFailure> {
    let invalid = |reason| ShareFailure::DatabaseConfiguration { database: database.to_owned(), reason };
    let declarations = setting_names(settings).map_err(|source| invalid(source.to_string()))?;
    let rejected = refused(SUPERUSER, database);
    let known = async |session: &mut PgConnection| {
        sqlx::query_as::<_, (String, String)>(SETTINGS).bind(declarations.keys().map(String::as_str).bind_iter()).fetch_all(session).await.map(|rows| rows.into_iter().collect::<BTreeMap<_, _>>())
    };
    let mut catalog = known(connection).await.map_err(&rejected)?;
    let namespaces = declarations.keys().filter(|&name| !catalog.contains_key(name)).filter_map(|name| name.split_once('.').map(|(namespace, _)| namespace)).collect::<BTreeSet<_>>();
    if !namespaces.is_empty() {
        for matched in [true, false] {
            let libraries = sqlx::query_scalar::<_, String>(LIBRARIES).bind(namespaces.iter().copied().bind_iter()).bind(matched).fetch_all(&mut *connection).await.map_err(&rejected)?;
            let loaded = !libraries.is_empty();
            for load in libraries {
                sqlx::raw_sql(AssertSqlSafe(load)).execute(&mut *connection).await.map_err(&rejected)?;
            }
            if loaded {
                catalog = known(connection).await.map_err(&rejected)?;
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

pub(super) async fn settings_drift(connection: &mut PgConnection, database: &str, settings: &BTreeMap<String, Setting>) -> Result<(bool, Option<String>), ShareFailure> {
    let rejected = refused(SUPERUSER, database);
    let actual = sqlx::query_as::<_, (String, String)>(STORED).fetch_all(&mut *connection).await.map_err(&rejected)?.into_iter().collect::<BTreeMap<_, _>>();
    let path = actual.get(super::extensions::CONTROL_PATH).cloned();
    if settings.is_empty() {
        return Ok((!actual.is_empty(), path));
    }
    let scopes = scoped(connection, database, settings).await?;
    let mut transaction = connection.begin().await.map_err(&rejected)?;
    let desired = values(&mut transaction, &scopes).await.map_err(&rejected)?;
    let conflicted = !role_settings(&mut transaction, database, &desired).await.map_err(&rejected)?.is_empty();
    transaction.rollback().await.map_err(rejected)?;
    Ok((actual != desired || conflicted, path))
}

pub(super) async fn configured(connection: &mut PgConnection, database: &str, settings: &BTreeMap<String, Setting>) -> Result<bool, ShareFailure> {
    let rejected = refused(SUPERUSER, database);
    let scopes = scoped(connection, database, settings).await?;
    let mut transaction = connection.begin().await.map_err(&rejected)?;
    let current = sqlx::query_as::<_, (String, String)>(STORED).fetch_all(&mut *transaction).await.map_err(&rejected)?.into_iter().collect::<BTreeMap<_, _>>();
    let desired = values(&mut transaction, &scopes).await.map_err(&rejected)?;
    let conflicting = role_settings(&mut transaction, database, &desired).await.map_err(&rejected)?;
    if current == desired && conflicting.is_empty() {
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
    for (role, name) in conflicting {
        let reset = sqlx::query_scalar("SELECT pg_catalog.format('ALTER ROLE %I IN DATABASE %I RESET %I', $1::text, $2::text, $3::text)").bind(role).bind(database).bind(name);
        issued(&mut transaction, reset).await.map_err(&rejected)?;
    }
    if !desired.contains_key("idle_in_transaction_session_timeout") && (current.contains_key("idle_in_transaction_session_timeout") || desired.contains_key("temp_file_limit")) {
        let default = sqlx::query_scalar(
            "SELECT string_agg(pg_catalog.format('ALTER ROLE %I IN DATABASE %I SET idle_in_transaction_session_timeout = %L', account, $1::text, $2::text), ';')
             FROM unnest($3::text[]) roles(account)",
        )
        .bind(database)
        .bind(IDLE)
        .bind([database.to_owned(), engine_role(database, EngineRole::Reader)].into_iter().bind_iter());
        issued(&mut transaction, default).await.map_err(&rejected)?;
    }
    for (name, value) in desired.into_iter().filter(|(name, value)| current.get(name) != Some(value)) {
        let statement = match scopes.get(&name) {
            Some((_, Scope::Session))
                if !matches!(
                    name.as_str(),
                    "default_transaction_read_only" | "statement_timeout" | "lock_timeout" | "transaction_timeout" | "idle_in_transaction_session_timeout" | "idle_session_timeout"
                ) =>
                sqlx::query_scalar(APPLY).bind(database).bind(name).bind(value),
            _ => sqlx::query_scalar("SELECT pg_catalog.format('ALTER DATABASE %I SET %I TO %L', $1::text, $2::text, $3::text)").bind(database).bind(name).bind(value),
        };
        issued(&mut transaction, statement).await.map_err(&rejected)?;
    }
    pending(&mut transaction, database, true).await.map_err(&rejected)?;
    transaction.commit().await.map_err(rejected).map(|()| true)
}

async fn role_settings(connection: &mut PgConnection, database: &str, desired: &BTreeMap<String, String>) -> Result<Vec<(String, String)>, sqlx::Error> {
    let names = ["temp_file_limit", "idle_in_transaction_session_timeout"].into_iter().filter(|name| desired.contains_key(*name));
    sqlx::query_as(ROLE_SETTINGS).bind([database.to_owned(), engine_role(database, EngineRole::Reader)].into_iter().bind_iter()).bind(names.bind_iter()).fetch_all(connection).await
}

pub(super) async fn extension_path(connection: &mut PgConnection, database: &str, setting: Option<&str>) -> Result<(), ShareFailure> {
    let rejected = refused(SUPERUSER, database);
    let mut transaction = connection.begin().await.map_err(&rejected)?;
    let statement = sqlx::query_scalar(
        "SELECT CASE WHEN $3::text IS NULL THEN pg_catalog.format('ALTER DATABASE %I RESET %I', $1::text, $2::text)
                     ELSE pg_catalog.format('ALTER DATABASE %I SET %I TO %L', $1::text, $2::text, $3::text) END",
    )
    .bind(database)
    .bind(super::extensions::CONTROL_PATH)
    .bind(setting);
    issued(&mut transaction, statement).await.map_err(&rejected)?;
    pending(&mut transaction, database, true).await.map_err(&rejected)?;
    transaction.commit().await.map_err(rejected)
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
managed AS (SELECT lower(name) AS key, setting, applied FROM files
    WHERE sourcefile = current_setting('config_file') AND name IS NOT NULL AND setting IS NOT NULL)
SELECT json_build_object(
    'system', (pg_control_system()).system_identifier,
    'declared', coalesce((SELECT json_object_agg(key, setting) FROM managed WHERE key <> 'zirbana.revision'), '{}'),
    'contexts', (SELECT json_object_agg(lower(name), context) FROM pg_settings),
    'overrides', coalesce((SELECT json_agg(lower(name)) FROM files WHERE sourcefile = current_setting('data_directory') || '/postgresql.auto.conf' AND name IS NOT NULL), '[]'),
    'pending', coalesce((SELECT json_agg(lower(name)) FROM pg_settings WHERE pending_restart), '[]'),
    'loaded', coalesce((SELECT bool_and(setting = current_setting('zirbana.revision', true) AND applied) FROM managed WHERE key = 'zirbana.revision'), false)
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

#[derive(Debug, Deserialize)]
pub struct ServerSettings {
    system: u64,
    declared: BTreeMap<String, String>,
    contexts: BTreeMap<String, Context>,
    overrides: BTreeSet<String>,
    pending: BTreeSet<String>,
    loaded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Context {
    Internal,
    Postmaster,
    Sighup,
    SuperuserBackend,
    Backend,
    Superuser,
    User,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Serialize)]
pub struct Changes {
    pub reload: BTreeSet<String>,
    pub restart: BTreeSet<String>,
    pub reconnect: BTreeSet<String>,
    pub loaded: bool,
}

impl ServerSettings {
    pub fn read(answer: &[u8]) -> Result<Self, ShareFailure> {
        zirbana::wire::read(answer).map_err(|source| ShareFailure::Undecoded { call: crate::errors::Call::Postgres { role: SUPERUSER.to_owned(), database: SUPERUSER.to_owned() }, source })
    }

    pub async fn observe(connection: &mut PgConnection) -> Result<Self, ShareFailure> {
        sqlx::query_scalar::<_, Json<Self>>(OBSERVE).fetch_one(connection).await.map(|Json(configuration)| configuration).map_err(refused(SUPERUSER, SUPERUSER))
    }

    pub fn plan(self, server: &str, desired: &BTreeMap<String, String>, expected: Option<u64>) -> Result<Changes, ShareFailure> {
        let Self { system, declared, contexts, overrides, mut pending, loaded } = self;
        match expected {
            Some(expected) if expected != system => return Err(ShareFailure::ClusterMismatch { server: server.to_owned(), expected, found: system }),
            _ => (),
        }
        let replaced = overrides.into_iter().filter(|name| name == "zirbana.revision" || desired.contains_key(name)).collect();
        NEVec::try_from_vec(replaced).map_or(Ok(()), |settings| Err(ShareFailure::ConfigurationOverrides { server: server.to_owned(), settings }))?;
        let changed = desired.keys().merge(declared.keys()).dedup().filter(|key| declared.get(*key) != desired.get(*key));
        let unsupported = changed
            .clone()
            .filter(|name| match contexts.get(*name) {
                Some(Context::Internal | Context::Unknown) => desired.contains_key(*name),
                None => desired.contains_key(*name) && !name.contains('.'),
                Some(_) => false,
            })
            .cloned()
            .collect();
        NEVec::try_from_vec(unsupported).map_or(Ok(()), |settings| Err(ShareFailure::UnavailableSettings { server: server.to_owned(), settings }))?;
        let (reload, mut restart): (BTreeSet<_>, _) = changed.cloned().partition(|name| {
            let reloadable = match contexts.get(name) {
                Some(context) => *context != Context::Postmaster,
                None => name.contains('.'),
            };
            reloadable && !matches!(name.as_str(), "session_preload_libraries" | "local_preload_libraries") && !Installation::worker_restart_settings().contains(&name.as_str())
        });
        let reconnect = reload.iter().filter(|name| matches!(contexts.get(*name), Some(Context::Backend | Context::SuperuserBackend))).cloned().collect();
        pending.append(&mut restart);
        Ok(Changes { reload, restart: pending, reconnect, loaded })
    }
}
