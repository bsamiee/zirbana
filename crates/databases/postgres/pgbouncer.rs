use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::TryStreamExt;
use itertools::Itertools;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Row};

use crate::connection::{ADMINISTRATOR, Endpoints, local_options, query_error};
use crate::errors::PostgresError;
use crate::roles::connection_limits::MINIMUM_DESCRIPTORS;

// --- [MODULES] -------------------------------------------------------------------------

pub mod statistics;

// --- [VALUES] --------------------------------------------------------------------------

const DATABASE: &str = "pgbouncer";
const USERS: &str = "\n\n[users]\n";
const USER_PARAMETERS: [&str; 3] = ["pool_size", "max_user_connections", "max_user_client_connections"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UserLimits {
    pub(crate) pool_size: u64,
    pub(crate) connections: u64,
    pub(crate) clients: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn with_session<T>(port: NonZero<u16>, password: &SecretString, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, sqlx::Error>) -> Result<T, PostgresError> {
    let failed = query_error(ADMINISTRATOR, DATABASE);
    let options = local_options(port, ADMINISTRATOR, password, DATABASE)?.extra_float_digits(None).statement_cache_capacity(0);
    let mut connection = PgConnection::connect_with(&options).await.map_err(&failed)?;
    let result = run(&mut connection).await;
    let closed = connection.close().await;
    result.and_then(|value| closed.map(|()| value)).map_err(failed)
}

// --- [LIMITS]

pub fn open_file_limit(process_limits: &[u8]) -> io::Result<u64> {
    let invalid = |source: Box<dyn core::error::Error + Send + Sync>| io::Error::new(io::ErrorKind::InvalidData, source);
    let limit = core::str::from_utf8(process_limits)
        .map_err(|source| invalid(source.into()))?
        .lines()
        .find_map(|line| line.strip_prefix("Max open files")?.split_ascii_whitespace().next())
        .ok_or_else(|| invalid("the running PgBouncer process reported no open-file limit".into()))?;
    let open_files = match limit {
        "unlimited" => u64::MAX,
        _ => limit.parse().map_err(|source: core::num::ParseIntError| invalid(source.into()))?,
    };
    (open_files >= MINIMUM_DESCRIPTORS).then_some(open_files).ok_or_else(|| invalid(format!("PgBouncer's open-file limit of {open_files} leaves no room for a client and server connection").into()))
}

pub(crate) fn render<'role>(clients: u64, users: impl IntoIterator<Item = (&'role str, UserLimits)>) -> Vec<u8> {
    let rows = users.into_iter().format_with("", |(role, limits), line| {
        let settings = USER_PARAMETERS.into_iter().zip([limits.pool_size, limits.connections, limits.clients]).format_with(" ", |(name, value), out| out(&format_args!("{name}={value}")));
        line(&format_args!("{role} = {settings}\n"))
    });
    format!("max_client_conn = {clients}{USERS}{rows}").into_bytes()
}

fn parse(file: &[u8]) -> Option<(u64, BTreeMap<&str, UserLimits>)> {
    let mut lines = core::str::from_utf8(file).ok()?.lines().filter(|line| !line.trim().is_empty());
    let (name, value) = lines.next()?.split_once('=')?;
    let ceiling = (name.trim() == "max_client_conn").then(|| value.trim().parse().ok())??;
    (lines.next()?.trim() == "[users]").then_some(())?;
    let entries = lines.try_fold(BTreeMap::new(), |mut entries, line| {
        let (role, settings) = line.split_once('=')?;
        let role = role.trim();
        (!role.is_empty()).then_some(())?;
        let fields = settings.split_ascii_whitespace().try_fold(BTreeMap::new(), |mut fields, setting| {
            let (key, raw) = setting.split_once('=')?;
            fields.insert(key, raw).is_none().then_some(fields)
        })?;
        (fields.len() == USER_PARAMETERS.len()).then_some(())?;
        let [Some(pool_size), Some(connections), Some(clients)] = USER_PARAMETERS.map(|param| fields.get(param)?.parse().ok()) else { return None };
        entries.insert(role, UserLimits { pool_size, connections, clients }).is_none().then_some(entries)
    })?;
    Some((ceiling, entries))
}

async fn limits_match(connection: &mut PgConnection, expected: &[u8]) -> Result<bool, sqlx::Error> {
    let Some((expected_clients, declared)) = parse(expected) else { return Ok(false) };
    let ceiling = sqlx::raw_sql("SHOW CONFIG")
        .fetch(&mut *connection)
        .try_fold(None::<u64>, async |found, row| match (found, row.try_get::<&str, _>("key")?) {
            (None, "max_client_conn") => Ok(Some(row.try_get::<&str, _>("value")?.parse().map_err(sqlx::Error::protocol)?)),
            (Some(_), "max_client_conn") => Err(sqlx::Error::protocol("PgBouncer reported max_client_conn more than once")),
            (kept, _) => Ok(kept),
        })
        .await?
        .ok_or_else(|| sqlx::Error::protocol("PgBouncer did not report max_client_conn"))?;
    let observed = sqlx::raw_sql("SHOW USERS")
        .fetch(connection)
        .try_filter_map(async |row| {
            let Some((&name, _)) = declared.get_key_value(row.try_get::<&str, _>("name")?) else { return Ok(None) };
            let count = |column| u64::try_from(row.try_get::<i32, _>(column)?).map_err(sqlx::Error::protocol);
            let connections = count("max_user_connections")?;
            let clients = count("max_user_client_connections")?;
            match row.try_get::<Option<&str>, _>("pool_size")?.unwrap_or_default().trim() {
                "" => Ok(None),
                size => Ok(Some((name, UserLimits { pool_size: size.parse().map_err(sqlx::Error::protocol)?, connections, clients }))),
            }
        })
        .try_collect::<BTreeMap<_, _>>()
        .await?;
    Ok(ceiling == expected_clients && observed == declared)
}

pub async fn active_limits<'file>(port: NonZero<u16>, password: &SecretString, file: Option<&'file [u8]>) -> Result<Option<&'file [u8]>, PostgresError> {
    let Some(bytes) = file.filter(|bytes| !bytes.is_empty()) else { return Ok(None) };
    let agrees = with_session(port, password, async |connection| limits_match(connection, bytes).await).await?;
    Ok(agrees.then_some(bytes))
}

// --- [ADMINISTRATION]

pub async fn reload(endpoints: Endpoints<'_>, expected: &[u8]) -> Result<(), PostgresError> {
    let agrees = with_session(endpoints.pooler, endpoints.password, async |connection| {
        sqlx::raw_sql("RELOAD").execute(&mut *connection).await?;
        limits_match(connection, expected).await
    })
    .await?;
    agrees
        .then_some(())
        .ok_or_else(|| PostgresError::DatabaseConfiguration { database: DATABASE.to_owned(), reason: "PgBouncer still reports different client or server limits after reload".to_owned() })
}

pub async fn reconnect(port: NonZero<u16>, password: &SecretString, database: Option<&str>) -> Result<(), PostgresError> {
    let database = database.map_or_else(String::new, |name| format!(" \"{}\"", name.replace('"', "\"\"")));
    with_session(port, password, async |connection| {
        for command in ["RECONNECT", "WAIT_CLOSE"] {
            sqlx::raw_sql(AssertSqlSafe(format!("{command}{database}"))).execute(&mut *connection).await?;
        }
        Ok(())
    })
    .await
}

// --- [CLIENTS]

async fn clients(connection: &mut PgConnection) -> Result<Vec<(String, u64)>, sqlx::Error> {
    sqlx::raw_sql("SHOW CLIENTS")
        .fetch(connection)
        .and_then(async |row| {
            let id = row.try_get::<i64, _>("id").map(i64::cast_unsigned).or_else(|_| row.try_get::<i32, _>("id").map(|value| u64::from(value.cast_unsigned())))?;
            Ok((row.try_get("user")?, id))
        })
        .try_collect()
        .await
}

pub(crate) async fn connected_roles(endpoints: Endpoints<'_>) -> Result<BTreeSet<String>, PostgresError> {
    Ok(with_session(endpoints.pooler, endpoints.password, clients).await?.into_iter().map(|(role, _)| role).collect())
}

pub(crate) async fn disconnect_clients(endpoints: Endpoints<'_>, role: &str) -> Result<(), PostgresError> {
    with_session(endpoints.pooler, endpoints.password, async |connection| {
        let current = clients(connection).await?;
        let collisions = current.iter().duplicates_by(|(_, id)| *id).map(|(_, id)| *id).collect::<BTreeSet<_>>();
        let selected = current.into_iter().filter_map(|(user, id)| (user == role).then_some(id)).collect::<Vec<_>>();
        let ambiguous = selected.iter().filter(|id| collisions.contains(id)).join(", ");
        ambiguous.is_empty().then_some(()).ok_or_else(|| sqlx::Error::protocol(format!("PgBouncer reports ambiguous client IDs for `{role}`: {ambiguous}")))?;
        for id in selected {
            match sqlx::raw_sql(AssertSqlSafe(format!("KILL_CLIENT {id}"))).execute(&mut *connection).await {
                Ok(_) => {}
                Err(sqlx::Error::Database(answer)) if answer.message() == "client not found" => {}
                Err(failed) => return Err(failed),
            }
        }
        let remaining = clients(connection).await?.into_iter().any(|(user, _)| user == role);
        (!remaining).then_some(()).ok_or_else(|| sqlx::Error::protocol(format!("PgBouncer still holds clients of `{role}` after disconnecting them")))
    })
    .await
}
