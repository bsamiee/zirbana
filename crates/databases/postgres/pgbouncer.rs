use core::{fmt, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use sqlx::{PgConnection, Row, postgres::PgRow};
use tokio::time::{sleep, timeout};

use crate::connection::{Endpoints, execute, identifier};
use crate::errors::{Cause, PostgresError};
use crate::installation::{MAX_IDENTIFIER_LENGTH, POOLER};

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

impl PoolerLimits {
    pub(crate) fn includes(&self, wanted: &Self) -> bool { self.clients == wanted.clients && wanted.users.iter().all(|(role, limits)| self.users.get(role) == Some(limits)) }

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

impl Endpoints<'_> {
    pub async fn with_pooler<T>(self, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<Option<T>, PostgresError> {
        let Some(server) = self.pooler else { return Ok(None) };
        let console = Endpoints { server, ..self };
        let options = console.login(self.administrator, self.password, POOLER)?.extra_float_digits(None);
        console.opened(options, run).await.map(Some)
    }

    pub(crate) async fn limit_pooler(self, expected: &PoolerLimits) -> Result<(), PostgresError> {
        let applying = self.with_pooler(async |connection| {
            let (held, _) = PoolerLimits::observe(connection).await?;
            let retired = held.users.keys().filter(|name| !expected.users.contains_key(*name)).map(String::as_str).collect::<Vec<_>>();
            self.reload_limits(connection, expected, &retired).await
        });
        Box::pin(applying).await.map(drop)
    }

    async fn reload_limits(self, connection: &mut PgConnection, expected: &PoolerLimits, retired: &[&str]) -> Result<(), PostgresError> {
        #[cfg(feature = "docker")]
        if let Some(container) = self.container {
            let reset = retired.iter().filter(|user| !user.contains('\'')).format_with("", |user, write| write(&format_args!("'{user}' = pool_size=-1\n")));
            container.write_limits(format!("{expected}{reset}")).await?;
        }
        let reloaded = async {
            execute(connection, "RELOAD".to_owned()).await?;
            let (active, _) = PoolerLimits::observe(connection).await?;
            (active.includes(expected) && retired.iter().all(|user| !active.users.contains_key(*user)))
                .ok_or_else(|| PostgresError::refused("pooler", "still reports different client or server limits after a reload"))
        }
        .await;
        #[cfg(feature = "docker")]
        if let Some(container) = self.container
            && !retired.is_empty()
        {
            return PostgresError::cleaned(reloaded, container.write_limits(expected.to_string()).await);
        }
        reloaded
    }

    pub(crate) async fn login_limits(self, login: &str, principal: Option<&str>) -> Result<(), PostgresError> {
        let applying = self.with_pooler(async |connection| {
            let (mut limits, _) = PoolerLimits::observe(connection).await?;
            let desired = principal.and_then(|user| limits.users.get(user)).copied();
            if limits.users.get(login).copied() == desired {
                #[cfg(feature = "docker")]
                if principal.is_none()
                    && let Some(container) = self.container
                {
                    return container.write_limits(limits.to_string()).await;
                }
                return Ok(());
            }
            limits.users.remove(login);
            limits.users.extend(desired.map(|allowed| (login.to_owned(), allowed)));
            let retired = desired.is_none().then_some(login);
            self.reload_limits(connection, &limits, retired.as_slice()).await
        });
        Box::pin(applying).await.map(drop)
    }

    pub async fn reconnect_pooler(self, database: Option<&str>, within: Duration) -> Result<bool, PostgresError> {
        let named = database.map(identifier).filter(|name| name.len() <= MAX_IDENTIFIER_LENGTH).unwrap_or_default();
        let drained = self.with_pooler(async |connection| {
            unless_absent(connection, format!("RECONNECT {named}"), "no such database").await?;
            drains(connection, |server| server.is_retired && database.is_none_or(|name| name == server.database), within).await
        });
        Ok(drained.await?.unwrap_or(true))
    }

    pub async fn retire_sessions(self, processes: &[i32], within: Duration) -> Result<bool, PostgresError> {
        let retired = self.with_pooler(async |connection| {
            if servers(connection).await?.iter().any(|server| processes.contains(&server.process) && !server.is_retired) {
                execute(connection, "RECONNECT".to_owned()).await?;
            }
            drains(connection, |server| processes.contains(&server.process), within).await
        });
        Ok(retired.await?.unwrap_or(true))
    }

    pub(crate) async fn disconnect_clients(self, role: &str, within: Duration) -> Result<(), PostgresError> {
        let disconnected = self.with_pooler(async |connection| {
            let disconnecting = async {
                loop {
                    let clients = listed(connection, "SHOW CLIENTS", |row| Ok((row.try_get::<String, _>("user")?, row.try_get::<i32, _>("id")?))).await?;
                    let mut sessions = clients.into_iter().filter_map(|(user, client)| (user == role).then_some(client)).peekable();
                    if sessions.peek().is_none() {
                        break Ok(());
                    }
                    for client in sessions {
                        unless_absent(connection, format!("KILL_CLIENT {client}"), "client not found").await?;
                    }
                }
            };
            let refused = |_| Err(PostgresError::refused("pooler", format_args!("still accepts clients of `{role}` after disconnecting them for {within:?}")));
            timeout(within, disconnecting).await.unwrap_or_else(refused)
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

async fn listed<T>(connection: &mut PgConnection, command: &'static str, read: impl Fn(&PgRow) -> Result<T, sqlx::Error>) -> Result<Vec<T>, sqlx::Error> {
    sqlx::raw_sql(command).fetch_all(connection).await?.iter().map(read).collect()
}

async fn servers(connection: &mut PgConnection) -> Result<Vec<PooledConnection>, sqlx::Error> {
    listed(connection, "SHOW SERVERS", |row| Ok(PooledConnection { database: row.try_get("database")?, process: row.try_get("remote_pid")?, is_retired: count(row, "close_needed")? > 0 })).await
}

async fn drains(connection: &mut PgConnection, is_held: impl Fn(&PooledConnection) -> bool, within: Duration) -> Result<bool, PostgresError> {
    let draining = async {
        while servers(connection).await?.iter().any(&is_held) {
            sleep(Duration::from_millis(100)).await;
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
