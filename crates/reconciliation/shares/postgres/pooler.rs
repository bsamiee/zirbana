use core::num::NonZero;
use core::pin::pin;
use std::collections::{BTreeMap, BTreeSet};

use futures::TryStreamExt;
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Row};

use super::server::{Address, SUPERUSER, connected, refused};
use crate::error::SharesError;

// --- [CONSTANTS] -----------------------------------------------------------------------

const DATABASE: &str = "pgbouncer";
const USERS: &str = "\n\n[users]\n";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn render<'role>(clients: u64, users: impl IntoIterator<Item = (&'role str, u64, u64, u64)>) -> Vec<u8> {
    let rows = users
        .into_iter()
        .format_with("", |(role, pool, servers, admitted), line| line(&format_args!("{role} = pool_size={pool} max_user_connections={servers} max_user_client_connections={admitted}\n")));
    format!("max_client_conn = {clients}{USERS}{rows}").into_bytes()
}

async fn session<T>(port: NonZero<u16>, password: &SecretString, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, sqlx::Error>) -> Result<T, SharesError> {
    let mut connection = connected(port, SUPERUSER, password, DATABASE).await?;
    let result = run(&mut connection).await;
    let closed = connection.close().await;
    result.and_then(|value| closed.map(|()| value)).map_err(refused(SUPERUSER, DATABASE))
}

async fn loaded(connection: &mut PgConnection, expected: &[u8]) -> Result<bool, sqlx::Error> {
    let Some((_, users)) = core::str::from_utf8(expected).ok().and_then(|text| text.split_once(USERS)) else { return Ok(false) };
    let declared = users.lines().filter_map(|line| line.split_once(" = ").map(|(role, _)| role)).collect::<BTreeSet<_>>();
    let config = pin!(sqlx::raw_sql("SHOW CONFIG").fetch(&mut *connection).try_filter_map(async |row| Ok((row.try_get::<&str, _>("key")? == "max_client_conn").then_some(row))))
        .try_next()
        .await?
        .ok_or_else(|| sqlx::Error::protocol("PgBouncer did not report max_client_conn"))?;
    let clients = config.try_get::<&str, _>("value")?.parse().map_err(sqlx::Error::protocol)?;
    let observed = sqlx::raw_sql("SHOW USERS")
        .fetch(connection)
        .try_filter_map(async |row| {
            let role = row.try_get::<&str, _>("name")?;
            let Some(&name) = declared.get(role) else { return Ok(None) };
            let pool = row.try_get::<Option<&str>, _>("pool_size")?.unwrap_or_default().trim();
            let count = |column| u64::try_from(row.try_get::<i32, _>(column)?).map_err(sqlx::Error::protocol);
            let servers = count("max_user_connections")?;
            let admitted = count("max_user_client_connections")?;
            match pool {
                "" => Ok(None),
                size => Ok(Some((name, (size.parse().map_err(sqlx::Error::protocol)?, servers, admitted)))),
            }
        })
        .try_collect::<BTreeMap<_, _>>()
        .await?;
    Ok(render(clients, observed.into_iter().map(|(role, (pool, servers, admitted))| (role, pool, servers, admitted))) == expected)
}

pub async fn active<'file>(port: NonZero<u16>, password: &SecretString, file: Option<&'file [u8]>) -> Result<Option<&'file [u8]>, SharesError> {
    let Some(bytes) = file.filter(|bytes| !bytes.is_empty()) else { return Ok(None) };
    let agrees = session(port, password, async |connection| loaded(connection, bytes).await).await?;
    Ok(agrees.then_some(bytes))
}

pub async fn reload(address: Address<'_>, expected: &[u8]) -> Result<(), NEVec<SharesError>> {
    let agrees = session(address.pooler, address.password, async |connection| {
        sqlx::raw_sql("RELOAD").execute(&mut *connection).await?;
        loaded(connection, expected).await
    })
    .await?;
    agrees
        .then_some(())
        .ok_or_else(|| NEVec::new(SharesError::DatabaseConfiguration { database: DATABASE.to_owned(), reason: "PgBouncer still reports different client or server limits after reload".to_owned() }))
}

pub(super) async fn reconnect(address: Address<'_>, database: &str) -> Result<(), SharesError> {
    let database = database.replace('"', "\"\"");
    session(address.pooler, address.password, async |connection| {
        for command in ["RECONNECT", "WAIT_CLOSE"] {
            sqlx::raw_sql(AssertSqlSafe(format!("{command} \"{database}\""))).execute(&mut *connection).await?;
        }
        Ok(())
    })
    .await
}

async fn clients(connection: &mut PgConnection) -> Result<Vec<(String, u32)>, sqlx::Error> {
    sqlx::raw_sql("SHOW CLIENTS").fetch(connection).and_then(async |row| Ok((row.try_get("user")?, row.try_get::<i32, _>("id")?.cast_unsigned()))).try_collect().await
}

pub(super) async fn users(address: Address<'_>) -> Result<BTreeSet<String>, SharesError> { Ok(session(address.pooler, address.password, clients).await?.into_iter().map(|(role, _)| role).collect()) }

pub(super) async fn drained(address: Address<'_>, role: &str) -> Result<(), SharesError> {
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
