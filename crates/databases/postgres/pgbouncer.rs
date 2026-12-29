use core::{fmt, net::SocketAddr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use sqlx::{AssertSqlSafe, PgConnection, Row, SqlSafeStr, postgres::PgRow};

use crate::connection::Connection;
use crate::errors::{Cause, PostgresError};
use crate::installation::{MAX_IDENTIFIER_LENGTH, POOLER};
use crate::server::{Server, bounded, identifier, poll};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LIMITS]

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

impl UserLimits {
    pub(crate) fn narrowed(self, active: Self) -> Self {
        Self { pool_size: self.pool_size.min(active.pool_size), connections: self.connections.min(active.connections), clients: self.clients.min(active.clients) }
    }
}

impl PoolerLimits {
    pub(crate) fn includes(&self, wanted: &Self) -> bool { self.clients == wanted.clients && wanted.users.iter().all(|(role, limits)| self.users.get(role) == Some(limits)) }

    pub(crate) fn with(mut self, user: &str, limits: Option<UserLimits>) -> Self {
        self.users.remove(user);
        self.users.extend(limits.map(|limits| (user.to_owned(), limits)));
        self
    }

    pub(crate) async fn observe(connection: &mut PgConnection) -> Result<(Self, BTreeSet<String>), PostgresError> {
        let settings = listed(connection, "SHOW CONFIG", |row| Ok((row.try_get::<String, _>("key")?, row.try_get::<Option<String>, _>("value")?))).await?;
        let clients = settings.into_iter().find(|(key, _)| key == "max_client_conn").and_then(|(_, value)| value?.parse().ok());
        let users = listed(connection, "SHOW USERS", |row| {
            let pool_size = row.try_get::<Option<&str>, _>("pool_size")?.and_then(|size| size.trim().parse().ok());
            let limits =
                pool_size.map(|pool_size| Ok::<_, sqlx::Error>(UserLimits { pool_size, connections: count(row, "max_user_connections")?, clients: count(row, "max_user_client_connections")? }));
            Ok((row.try_get::<String, _>("name")?, limits.transpose()?, count(row, "current_client_connections")? > 0))
        });
        let users = users.await?;
        let connected = users.iter().filter(|(.., is_connected)| *is_connected).map(|(role, ..)| role.clone()).collect();
        let clients = clients.ok_or_else(|| PostgresError::refused("pooler", "reports no `max_client_conn`"))?;
        Ok((Self { clients, users: users.into_iter().filter_map(|(role, limits, _)| Some((role, limits?))).collect() }, connected))
    }
}

impl fmt::Display for PoolerLimits {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "max_client_conn = {}\n\n[users]\n", self.clients)?;
        self.users.iter().filter(|(role, _)| !role.contains('\'')).try_for_each(|(role, UserLimits { pool_size, connections, clients })| {
            writeln!(out, "'{role}' = pool_size={pool_size} max_user_connections={connections} max_user_client_connections={clients}")
        })
    }
}

// --- [SAMPLES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PoolerSample {
    #[cfg_attr(feature = "schema", schemars(with = "String", extend("format" = "date-time")))]
    pub time: Timestamp,
    pub pools: Vec<Pool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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
        let pools = listed(connection, "SHOW POOLS", |row| {
            let total = |columns: &[&str]| columns.iter().map(|column| count(row, column)).sum::<Result<u64, _>>();
            Ok(Pool {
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
        });
        let pools = pools.await?;
        Ok(Self { time: Timestamp::now(), pools: pools.into_iter().sorted_unstable_by(|left, right| (&left.database, &left.user).cmp(&(&right.database, &right.user))).collect() })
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

struct PooledConnection {
    database: String,
    process: i32,
    is_retired: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    pub async fn with_pooler<T>(&self, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<Option<T>, PostgresError> {
        let Some(port) = self.hosting.pooler() else { return Ok(None) };
        let address = self.administrator.address.map(|address| SocketAddr::new(address.ip(), port.get()));
        let console = Connection { address, port, database: POOLER, ..self.administrator }.options()?.extra_float_digits(None);
        self.with_options(console, run).await.map(Some)
    }

    // --- [LIMITS]

    pub(crate) async fn limit_pooler(&self, change: impl FnOnce(PoolerLimits) -> PoolerLimits) -> Result<(), PostgresError> {
        let changing = self.with_pooler(async |console| {
            let (live, _) = PoolerLimits::observe(console).await?;
            let desired = change(live.clone());
            if desired != live {
                let retired = live.users.keys().filter(|user| !desired.users.contains_key(*user));
                self.write_limits(format!("{desired}{}", retired.format_with("", |user, write| write(&format_args!("'{user}' = pool_size=-1\n"))))).await?;
                answer(console, "RELOAD").await?;
            }
            let unlimited = desired.users.keys().filter(|user| user.contains('\''));
            PostgresError::unless("pooler", unlimited.map(|user| format!("cannot limit `{user}`, as its files hold no name with a quote")))
        });
        Box::pin(changing).await.map(drop)
    }

    async fn write_limits(&self, contents: String) -> Result<(), PostgresError> {
        cfg_select! {
            feature = "docker" => self.container()?.write_limits(contents).await,
            _ => Err(PostgresError::refused("pooler", format_args!("reads these limits from a file, which the feature `docker` alone writes:\n{contents}"))),
        }
    }

    // --- [SESSIONS]

    pub async fn reconnect_pooler(&self, database: Option<&str>, within: Duration) -> Result<bool, PostgresError> {
        let is_word = |name: &str| name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        let argument = database.map(|name| if is_word(name) { name.to_owned() } else { identifier(name) });
        let argument = argument.filter(|argument| argument.len() <= MAX_IDENTIFIER_LENGTH).unwrap_or_default();
        self.with_pooler(async |console| Ok(unless_absent(console, format!("RECONNECT {argument}"), "no such database").await?)).await?;
        let is_former = |server: &PooledConnection| server.is_retired && database.is_none_or(|name| name == server.database);
        self.await_pooler(within, async |console| Ok(!servers(console).await?.iter().any(is_former))).await
    }

    pub async fn retire_sessions(&self, processes: &[i32], within: Duration) -> Result<bool, PostgresError> {
        let retiring = self.with_pooler(async |console| {
            if servers(console).await?.iter().any(|server| processes.contains(&server.process) && !server.is_retired) {
                answer(console, "RECONNECT").await?;
            }
            Ok(())
        });
        retiring.await?;
        self.await_pooler(within, async |console| Ok(!servers(console).await?.iter().any(|server| processes.contains(&server.process)))).await
    }

    pub(crate) async fn disconnect_clients(&self, role: &str, within: Duration) -> Result<(), PostgresError> {
        let mut disconnect = async |console: &mut PgConnection| {
            let clients = listed(console, "SHOW CLIENTS", |row| Ok((row.try_get::<String, _>("user")?, row.try_get::<i32, _>("id")?))).await?;
            let sessions = clients.into_iter().filter(|(user, _)| user == role).map(|(_, client)| client).collect::<Vec<_>>();
            for client in &sessions {
                unless_absent(console, format!("KILL_CLIENT {client}"), "client not found").await?;
            }
            Ok::<_, PostgresError>(sessions.is_empty())
        };
        let is_clear = self.with_pooler(&mut disconnect).await?.unwrap_or(true) || self.await_pooler(within, disconnect).await?;
        is_clear.ok_or_else(|| PostgresError::refused("pooler", format_args!("still accepts clients of `{role}` after disconnecting them for {within:?}")))
    }

    async fn await_pooler(&self, within: Duration, mut is_settled: impl AsyncFnMut(&mut PgConnection) -> Result<bool, PostgresError>) -> Result<bool, PostgresError> {
        let polling = poll(within, async || match self.with_pooler(&mut is_settled).await {
            Err(lost) if lost.query().map(Cause::from) == Some(Cause::Unreachable) => Ok(Err(Some(lost))),
            observed => Ok(observed?.unwrap_or(true).ok_or(None)),
        });
        match polling.await? {
            Ok(()) => Ok(true),
            Err(Some(Some(lost))) => Err(lost),
            Err(Some(None) | None) => Ok(false),
        }
    }
}

// --- [CONSOLE]

async fn answer(console: &mut PgConnection, command: impl SqlSafeStr) -> Result<Vec<PgRow>, sqlx::Error> { bounded(sqlx::raw_sql(command).fetch_all(console)).await }

async fn unless_absent(console: &mut PgConnection, command: String, absent: &str) -> Result<(), sqlx::Error> {
    match answer(console, AssertSqlSafe(command)).await {
        Err(sqlx::Error::Database(refusal)) if refusal.message().starts_with(absent) => Ok(()),
        answered => answered.map(drop),
    }
}

async fn listed<T>(console: &mut PgConnection, command: &'static str, read: impl Fn(&PgRow) -> Result<T, sqlx::Error>) -> Result<Vec<T>, sqlx::Error> {
    answer(console, command).await?.iter().map(read).collect()
}

async fn servers(console: &mut PgConnection) -> Result<Vec<PooledConnection>, sqlx::Error> {
    listed(console, "SHOW SERVERS", |row| Ok(PooledConnection { database: row.try_get("database")?, process: row.try_get("remote_pid")?, is_retired: count(row, "close_needed")? > 0 })).await
}

fn count(row: &PgRow, column: &str) -> Result<u64, sqlx::Error> {
    u64::try_from(row.try_get_unchecked::<i32, _>(column)?).map_err(|source| sqlx::Error::ColumnDecode { index: column.to_owned(), source: Box::new(source) })
}
