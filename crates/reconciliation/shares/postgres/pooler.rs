use core::num::NonZero;
use core::pin::pin;
use std::collections::{BTreeMap, BTreeSet};

use futures::TryStreamExt;
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Row};

use super::server::{Address, SUPERUSER, options, refused};
use crate::error::ShareFailure;

// --- [CONSTANTS] -----------------------------------------------------------------------

const DATABASE: &str = "pgbouncer";
const USERS: &str = "\n\n[users]\n";
const USER_PARAMETERS: [&str; 3] = ["pool_size", "max_user_connections", "max_user_client_connections"];

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn render<'role>(clients: u64, users: impl IntoIterator<Item = (&'role str, u64, u64, u64)>) -> Vec<u8> {
    let rows = users.into_iter().format_with("", |(role, pool, servers, admitted), line| {
        let settings = USER_PARAMETERS.into_iter().zip([pool, servers, admitted]).format_with(" ", |(name, value), out| out(&format_args!("{name}={value}")));
        line(&format_args!("{role} = {settings}\n"))
    });
    format!("max_client_conn = {clients}{USERS}{rows}").into_bytes()
}

pub async fn session<T>(port: NonZero<u16>, password: &SecretString, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, sqlx::Error>) -> Result<T, ShareFailure> {
    let rejected = refused(SUPERUSER, DATABASE);
    let config = options(port, SUPERUSER, password, DATABASE)?.extra_float_digits(None).statement_cache_capacity(0);
    let mut connection = PgConnection::connect_with(&config).await.map_err(&rejected)?;
    let result = run(&mut connection).await;
    let closed = connection.close().await;
    result.and_then(|value| closed.map(|()| value)).map_err(rejected)
}

fn limits(expected: &[u8]) -> Option<(u64, BTreeMap<&str, [u64; 3]>)> {
    let (main, users) = core::str::from_utf8(expected).ok()?.split_once("[users]")?;
    let clients = main.lines().filter_map(|line| line.split_once('=')).find(|(name, _)| name.trim() == "max_client_conn")?.1.trim().parse().ok()?;
    let entries = users
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let (role, settings) = line.split_once('=')?;
            let fields = settings.split_ascii_whitespace().map(|setting| setting.split_once('=')).collect::<Option<BTreeMap<_, _>>>()?;
            let values = USER_PARAMETERS.map(|name| fields.get(name)?.parse().ok());
            match values {
                [Some(pool), Some(servers), Some(admitted)] => Some((role.trim(), [pool, servers, admitted])),
                _ => None,
            }
        })
        .collect::<Option<BTreeMap<_, _>>>()?;
    Some((clients, entries))
}

async fn loaded(connection: &mut PgConnection, expected: &[u8]) -> Result<bool, sqlx::Error> {
    let Some((expected_clients, declared)) = limits(expected) else { return Ok(false) };
    let config = pin!(sqlx::raw_sql("SHOW CONFIG").fetch(&mut *connection).try_filter_map(async |row| Ok((row.try_get::<&str, _>("key")? == "max_client_conn").then_some(row))))
        .try_next()
        .await?
        .ok_or_else(|| sqlx::Error::protocol("PgBouncer did not report max_client_conn"))?;
    let clients: u64 = config.try_get::<&str, _>("value")?.parse().map_err(sqlx::Error::protocol)?;
    let observed = sqlx::raw_sql("SHOW USERS")
        .fetch(connection)
        .try_filter_map(async |row| {
            let role = row.try_get::<&str, _>("name")?;
            let Some((&name, _)) = declared.get_key_value(role) else { return Ok(None) };
            let pool = row.try_get::<Option<&str>, _>("pool_size")?.unwrap_or_default().trim();
            let count = |column| u64::try_from(row.try_get::<i32, _>(column)?).map_err(sqlx::Error::protocol);
            let servers = count("max_user_connections")?;
            let admitted = count("max_user_client_connections")?;
            match pool {
                "" => Ok(None),
                size => Ok(Some((name, [size.parse().map_err(sqlx::Error::protocol)?, servers, admitted]))),
            }
        })
        .try_collect::<BTreeMap<_, _>>()
        .await?;
    Ok(clients == expected_clients && observed == declared)
}

pub async fn active<'file>(port: NonZero<u16>, password: &SecretString, file: Option<&'file [u8]>) -> Result<Option<&'file [u8]>, ShareFailure> {
    let Some(bytes) = file.filter(|bytes| !bytes.is_empty()) else { return Ok(None) };
    let agrees = session(port, password, async |connection| loaded(connection, bytes).await).await?;
    Ok(agrees.then_some(bytes))
}

pub async fn reload(address: Address<'_>, expected: &[u8]) -> Result<(), NEVec<ShareFailure>> {
    let agrees = session(address.pooler, address.password, async |connection| {
        sqlx::raw_sql("RELOAD").execute(&mut *connection).await?;
        loaded(connection, expected).await
    })
    .await?;
    agrees
        .then_some(())
        .ok_or_else(|| NEVec::new(ShareFailure::DatabaseConfiguration { database: DATABASE.to_owned(), reason: "PgBouncer still reports different client or server limits after reload".to_owned() }))
}

pub async fn reconnect(port: NonZero<u16>, password: &SecretString, database: Option<&str>) -> Result<(), ShareFailure> {
    let database = database.map_or_else(String::new, |name| format!(" \"{}\"", name.replace('"', "\"\"")));
    session(port, password, async |connection| {
        for command in ["RECONNECT", "WAIT_CLOSE"] {
            sqlx::raw_sql(AssertSqlSafe(format!("{command}{database}"))).execute(&mut *connection).await?;
        }
        Ok(())
    })
    .await
}

async fn clients(connection: &mut PgConnection) -> Result<Vec<(String, u32)>, sqlx::Error> {
    sqlx::raw_sql("SHOW CLIENTS").fetch(connection).and_then(async |row| Ok((row.try_get("user")?, row.try_get::<i32, _>("id")?.cast_unsigned()))).try_collect().await
}

pub(super) async fn users(address: Address<'_>) -> Result<BTreeSet<String>, ShareFailure> { Ok(session(address.pooler, address.password, clients).await?.into_iter().map(|(role, _)| role).collect()) }

pub(super) async fn drained(address: Address<'_>, role: &str) -> Result<(), ShareFailure> {
    session(address.pooler, address.password, async |connection| {
        let current = clients(connection).await?;
        let collisions = current.iter().duplicates_by(|(_, id)| *id).map(|(_, id)| *id).collect::<BTreeSet<_>>();
        let selected = current.into_iter().filter_map(|(user, id)| (user == role).then_some(id)).collect::<Vec<_>>();
        let ambiguous = selected.iter().filter(|id| collisions.contains(id)).join(", ");
        ambiguous.is_empty().then_some(()).ok_or_else(|| sqlx::Error::protocol(format!("PgBouncer reports ambiguous client IDs for `{role}`: {ambiguous}")))?;
        for id in selected {
            let command = AssertSqlSafe(format!("KILL_CLIENT {id}"));
            match sqlx::raw_sql(command).execute(&mut *connection).await {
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
