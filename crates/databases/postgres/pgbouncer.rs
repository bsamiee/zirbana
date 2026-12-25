use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use tokio::time::{sleep, timeout};

use crate::connection::{Endpoints, execute, identifier};
use crate::errors::{Cause, PostgresError};
use crate::server::MAX_IDENTIFIER_LENGTH;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const DRAIN: Duration = Duration::from_secs(30);

pub const NAME: &str = "pgbouncer";

pub const PORT: NonZero<u16> = NonZero::new(6432).unwrap();

const POLL: Duration = Duration::from_millis(100);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PoolerLimits {
    pub clients: u64,
    pub users: BTreeMap<String, UserLimits>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserLimits {
    pub pool_size: u64,
    pub connections: u64,
    pub clients: u64,
}

impl fmt::Display for PoolerLimits {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "max_client_conn = {}\n\n[users]\n", self.clients)?;
        self.users.iter().filter(|(role, _)| !role.contains('\'')).try_for_each(|(role, UserLimits { pool_size, connections, clients })| {
            writeln!(out, "'{role}' = pool_size={pool_size} max_user_connections={connections} max_user_client_connections={clients}")
        })
    }
}

impl PoolerLimits {
    pub(crate) fn includes(&self, wanted: &Self) -> bool { self.clients == wanted.clients && wanted.users.iter().all(|(role, limits)| self.users.get(role) == Some(limits)) }

    async fn observe(connection: &mut PgConnection) -> Result<(Self, BTreeSet<String>), PostgresError> {
        let limit = |row: &PgRow| (row.try_get::<&str, _>("key")? == "max_client_conn").then(|| count(row, "value")).transpose();
        let clients = listed(connection, "SHOW CONFIG", limit).await?.pop().ok_or_else(|| PostgresError::refused("pooler", "reports no `max_client_conn`"))?;
        let rows = sqlx::raw_sql("SHOW USERS").fetch_all(connection).await?;
        let limits = |row: &PgRow| -> Result<Option<(String, UserLimits)>, sqlx::Error> {
            let Some(pool_size) = row.try_get::<Option<&str>, _>("pool_size")?.and_then(|size| size.trim().parse().ok()) else { return Ok(None) };
            Ok(Some((row.try_get("name")?, UserLimits { pool_size, connections: count(row, "max_user_connections")?, clients: count(row, "max_user_client_connections")? })))
        };
        let users = rows.iter().filter_map(|row| limits(row).transpose()).collect::<Result<_, _>>()?;
        let connected = rows.iter().map(|row| Ok((row.try_get("name")?, count(row, "current_client_connections")?)));
        let connected = connected.filter_ok(|(_, held)| *held > 0).map_ok(|(role, _)| role).collect::<Result<_, sqlx::Error>>()?;
        Ok((Self { clients, users }, connected))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PoolerSample {
    pub time: Timestamp,
    pub pools: Vec<Pool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pool {
    pub database: String,
    pub user: String,
    pub mode: Option<String>,
    pub active_clients: u64,
    pub waiting_clients: u64,
    pub active_servers: u64,
    pub idle_servers: u64,
    pub starting_servers: u64,
    pub oldest_wait: Duration,
}

impl PoolerSample {
    pub async fn observe(connection: &mut PgConnection) -> Result<Self, PostgresError> {
        let mut pools = listed(connection, "SHOW POOLS", |row| Pool::read(row).map(Some)).await?;
        let time = Timestamp::now();
        pools.sort_unstable_by(|left, right| (&left.database, &left.user).cmp(&(&right.database, &right.user)));
        Ok(Self { time, pools })
    }
}

impl Pool {
    fn read(row: &PgRow) -> Result<Self, sqlx::Error> {
        let total = |columns: &[&str]| columns.iter().map(|column| count(row, column)).sum::<Result<u64, _>>();
        Ok(Self {
            database: row.try_get("database")?,
            user: row.try_get("user")?,
            mode: row.try_get("pool_mode")?,
            active_clients: count(row, "cl_active")?,
            waiting_clients: count(row, "cl_waiting")?,
            active_servers: total(&["sv_active", "sv_active_cancel", "sv_being_canceled", "sv_tested"])?,
            idle_servers: total(&["sv_idle", "sv_used"])?,
            starting_servers: count(row, "sv_login")?,
            oldest_wait: Duration::from_secs(count(row, "maxwait")?) + Duration::from_micros(count(row, "maxwait_us")?),
        })
    }
}

impl fmt::Display for PoolerSample {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.pools.iter().try_for_each(|Pool { database, user, active_clients, waiting_clients, active_servers, idle_servers, oldest_wait, .. }| {
            writeln!(
                out,
                "  PgBouncer {database}/{user} · {active_clients} active clients, {waiting_clients} waiting, {active_servers} active servers, {idle_servers} idle, oldest wait {:.3}s",
                oldest_wait.as_secs_f64()
            )
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Endpoints<'_> {
    pub async fn with_pooler<T>(self, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<Option<T>, PostgresError> {
        let Some(server) = self.pooler else { return Ok(None) };
        let console = Endpoints { server, ..self };
        let options = console.login(self.administrator, self.password, NAME)?.extra_float_digits(None);
        console.opened(options, run).await.map(Some)
    }

    pub(crate) async fn reload_pooler(self, expected: &PoolerLimits) -> Result<(), PostgresError> {
        let reloaded = self.with_pooler(async |connection| {
            execute(connection, "RELOAD".to_owned()).await?;
            let (active, _) = PoolerLimits::observe(connection).await?;
            active.includes(expected).ok_or_else(|| PostgresError::refused("pooler", "still reports different client or server limits after a reload"))
        });
        reloaded.await.map(drop)
    }

    pub async fn reconnect_pooler(self, database: Option<&str>, within: Duration) -> Result<bool, PostgresError> {
        let named = database.map(identifier).filter(|name| name.len() <= MAX_IDENTIFIER_LENGTH).unwrap_or_default();
        let is_retiring = |server: &PgRow| {
            let held = server.try_get::<&str, _>("database")?;
            Ok::<_, sqlx::Error>(database.is_none_or(|name| name == held) && count(server, "close_needed")? > 0)
        };
        let drained = self.with_pooler(async |connection| {
            unless_absent(connection, format!("RECONNECT {named}"), "no such database").await?;
            drains(connection, is_retiring, within).await
        });
        Ok(drained.await?.unwrap_or(true))
    }

    pub async fn retire_sessions(self, processes: &[i32], within: Duration) -> Result<bool, PostgresError> {
        let is_earlier = |server: &PgRow| server.try_get("remote_pid").map(|process| processes.contains(&process));
        let retired = self.with_pooler(async |connection| {
            let kept = listed(connection, "SHOW SERVERS", |server| Ok((is_earlier(server)? && count(server, "close_needed")? == 0).then_some(()))).await?;
            if !kept.is_empty() {
                execute(connection, "RECONNECT".to_owned()).await?;
            }
            drains(connection, is_earlier, within).await
        });
        Ok(retired.await?.unwrap_or(true))
    }

    pub(crate) async fn observe_pooler(self) -> Result<Option<(PoolerLimits, BTreeSet<String>)>, PostgresError> { self.with_pooler(PoolerLimits::observe).await }

    pub(crate) async fn disconnect_clients(self, role: &str) -> Result<(), PostgresError> {
        let disconnected = self.with_pooler(async |connection| {
            let id = |client: &PgRow| (client.try_get::<&str, _>("user")? == role).then(|| client.try_get::<i32, _>("id")).transpose();
            let disconnecting = async {
                while let held @ [_, ..] = listed(connection, "SHOW CLIENTS", id).await?.as_slice() {
                    for client in held {
                        unless_absent(connection, format!("KILL_CLIENT {client}"), "client not found").await?;
                    }
                }
                Ok(())
            };
            let refused = |_| Err(PostgresError::refused("pooler", format_args!("still accepts clients of `{role}` after disconnecting them for {DRAIN:?}")));
            timeout(DRAIN, disconnecting).await.unwrap_or_else(refused)
        });
        disconnected.await.map(drop)
    }
}

async fn unless_absent(connection: &mut PgConnection, command: String, absent: &str) -> Result<(), sqlx::Error> {
    match execute(connection, command).await {
        Err(sqlx::Error::Database(answer)) if answer.message().starts_with(absent) => Ok(()),
        answered => answered,
    }
}

async fn listed<T>(connection: &mut PgConnection, command: &'static str, read: impl Fn(&PgRow) -> Result<Option<T>, sqlx::Error>) -> Result<Vec<T>, sqlx::Error> {
    sqlx::raw_sql(command).fetch_all(connection).await?.iter().filter_map(|row| read(row).transpose()).collect()
}

async fn drains(connection: &mut PgConnection, is_held: impl Fn(&PgRow) -> Result<bool, sqlx::Error>, within: Duration) -> Result<bool, PostgresError> {
    let draining = async {
        while !listed(connection, "SHOW SERVERS", |server| Ok(is_held(server)?.then_some(()))).await?.is_empty() {
            sleep(POLL).await;
        }
        Ok::<_, sqlx::Error>(true)
    };
    match timeout(within, draining).await.unwrap_or(Ok(false)) {
        Err(lost) if Cause::from(&lost) == Cause::Unreachable => Ok(false),
        drained => Ok(drained?),
    }
}

fn count(row: &PgRow, column: &str) -> Result<u64, sqlx::Error> {
    u64::try_from(row.try_get_unchecked::<i32, _>(column)?).map_err(|source| sqlx::Error::ColumnDecode { index: column.to_owned(), source: Box::new(source) })
}
