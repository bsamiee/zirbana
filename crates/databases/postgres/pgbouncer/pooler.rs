use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use secrecy::SecretString;
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, PgConnection, Row};
use tokio::time::{sleep, timeout};

use super::{PooledLogin, PoolerLimits, PoolerSample, UserLimits, answer, count, listed, users};
use crate::connection::{Access, Connection};
use crate::docker::Container;
use crate::errors::PostgresError;
use crate::installation::{MAX_IDENTIFIER_LENGTH, POOLER};
use crate::roles::connection_limits::ConnectionLimits;
use crate::server::{Server, identifier, poll};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const LOGIN_RETRY: Duration = Duration::from_millis(100);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Pooler<'pooler> {
    pub container: Container<'pooler>,
    pub port: NonZero<u16>,
    pub password: &'pooler SecretString,
    pub consumers: Option<&'pooler BTreeSet<&'pooler str>> = None,
}

impl Pooler<'_> {
    pub async fn sample(&self) -> Result<PoolerSample, PostgresError> { self.with_console(PoolerSample::read).await }

    pub(crate) async fn with_console<T>(&self, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let Self { container, port, password, .. } = *self;
        Connection { port, user: POOLER, password, database: POOLER, container: Some(container), .. }.with_console(run).await
    }

    async fn remaining<T>(&self, within: Duration, list: impl AsyncFn(&mut PgConnection) -> Result<Vec<T>, PostgresError>) -> Result<Vec<T>, PostgresError> {
        let polling = poll(within, async || match self.with_console(&list).await {
            Err(lost) if lost.is_unreachable() => Ok(Err(Err(lost))),
            listed => listed.map(|left| if left.is_empty() { Ok(()) } else { Err(Ok(left)) }),
        });
        let silent = || Err(PostgresError::refused("pooler", format_args!("does not answer within {within:?}")));
        polling.await?.map_or_else(|pending| pending.unwrap_or_else(silent), |()| Ok(Vec::new()))
    }

    // --- [LOGINS]

    async fn follow(&self, logins: &BTreeMap<String, PooledLogin>, databases: &BTreeSet<String>, limits: Option<&ConnectionLimits<'_>>, within: Duration) -> Result<BTreeSet<String>, PostgresError> {
        let next = |live: PoolerLimits| {
            let admitted = live.admitting(logins);
            let Some(PoolerLimits { clients, users }) = limits.map(|limits| self.divided(limits)) else { return admitted };
            let others = self.consumers.map_or(admitted.users, |_| BTreeMap::new());
            PoolerLimits { clients, users: others.into_iter().chain(users).collect() }
        };
        self.change_limits(logins, next).await?;
        let ended = logins.iter().filter(|(_, login)| !matches!(login, PooledLogin::Admitted { .. })).map(|(user, _)| user.clone());
        self.disconnect(&ended.collect(), within).await?;
        OptionFuture::from(limits.map(|_| self.close_excess(within))).await.transpose()?;
        if databases.is_empty() {
            return Ok(BTreeSet::new());
        }
        let is_outdated = |server: &PooledConnection| databases.contains(Access::parse(&server.database).0);
        self.renew(is_outdated).await?;
        Ok(self.retired(within, is_outdated).await?.iter().map(|server| Access::parse(&server.database).0.to_owned()).collect())
    }

    pub(crate) async fn disconnect(&self, logins: &BTreeSet<String>, within: Duration) -> Result<(), PostgresError> {
        if logins.is_empty() {
            return Ok(());
        }
        let latest = self.with_console(async |console| Ok(clients(console).await?.into_iter().filter(|client| client.database == POOLER).map(|client| client.id).max().unwrap_or(u32::MAX))).await?;
        let is_former = |client: &PooledClient| client.id < latest && client.database != "(nodb)" && logins.contains(&client.user);
        let left = self.remaining(within, async |console| {
            let leaving = clients(console).await?.into_iter().filter(is_former).collect::<Vec<_>>();
            for client in leaving.iter().filter(|client| !client.is_signing_in) {
                match answer(console, AssertSqlSafe(format!("KILL_CLIENT {}", client.id))).await {
                    Err(sqlx::Error::Database(refusal)) if refusal.message().starts_with("client not found") => (),
                    answered => drop(answered?),
                }
            }
            Ok(leaving)
        });
        let users = left.await?.into_iter().map(|client| client.user).unique();
        PostgresError::unless("pooler", users.map(|user| format!("still has clients of `{user}` after disconnecting them for {within:?}")))
    }

    // --- [LIMITS]

    async fn narrow(&self, limits: &ConnectionLimits<'_>, within: Duration) -> Result<(), PostgresError> {
        self.change_limits(&BTreeMap::new(), |live| live.narrowed(&self.divided(limits))).await?;
        self.close_excess(within).await
    }

    pub(crate) async fn close_excess(&self, within: Duration) -> Result<(), PostgresError> {
        let users = self.with_console(async |console| Ok(crowded(console).await?)).await?;
        if users.is_empty() {
            return Ok(());
        }
        self.renew(|server| users.contains(&server.user)).await?;
        let left = self.remaining(within, async |console| Ok(crowded(console).await?)).await?;
        PostgresError::unless("pooler", left.into_iter().map(|user| format!("still has more connections of `{user}` than its new limits allow after {within:?}")))
    }

    fn divided(&self, limits: &ConnectionLimits<'_>) -> PoolerLimits { limits.pooler(|consumer| self.consumers.is_none_or(|consumers| consumers.contains(consumer))) }

    // --- [CONNECTIONS]

    pub(crate) async fn renew(&self, is_due: impl Fn(&PooledConnection) -> bool) -> Result<(), PostgresError> {
        let renewing = self.with_console(async |console| {
            let due = servers(console).await?.into_iter().filter(|server| !server.is_retired && is_due(server)).map(|server| server.database).unique().collect::<Vec<_>>();
            settle(console, &due).await?;
            for name in due {
                let argument = Some(identifier(&name)).filter(|argument| argument.len() <= MAX_IDENTIFIER_LENGTH).unwrap_or_default();
                answer(console, AssertSqlSafe(format!("RECONNECT {argument}"))).await?;
            }
            Ok(())
        });
        renewing.await
    }

    pub(crate) async fn retired(&self, within: Duration, is_awaited: impl Fn(&PooledConnection) -> bool) -> Result<Vec<PooledConnection>, PostgresError> {
        self.remaining(within, async |console| Ok(servers(console).await?.into_iter().filter(|server| server.is_retired && is_awaited(server)).collect())).await
    }
}

pub(crate) struct PooledConnection {
    user: String,
    database: String,
    pub(crate) process: i32,
    is_signing_in: bool,
    is_retired: bool,
}

struct PooledClient {
    id: u32,
    user: String,
    database: String,
    is_signing_in: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    pub(crate) async fn narrow_poolers(&self, limits: &ConnectionLimits<'_>) -> Result<(), PostgresError> {
        let narrowing = join_all(self.poolers.iter().map(|pooler| pooler.narrow(limits, self.drain))).await;
        PostgresError::all(narrowing.into_iter().filter_map(Result::err))
    }

    pub(super) async fn follow_with_poolers(
        &self,
        logins: &BTreeMap<String, PooledLogin>,
        databases: &BTreeSet<String>,
        limits: Option<&ConnectionLimits<'_>>,
    ) -> Result<BTreeSet<String>, PostgresError> {
        let (delayed, refused): (Vec<_>, Vec<_>) = join_all(self.poolers.iter().map(|pooler| pooler.follow(logins, databases, limits, self.drain))).await.into_iter().partition_result();
        PostgresError::all(refused).map(|()| itertools::concat(delayed))
    }
}

impl PoolerLimits {
    pub(crate) async fn observe(console: &mut PgConnection) -> Result<Self, PostgresError> {
        let settings = listed(console, "SHOW CONFIG", |row| Ok((row.try_get::<String, _>("key")?, row.try_get::<Option<String>, _>("value")?))).await?;
        let clients = settings.into_iter().find(|(key, _)| key == "max_client_conn").and_then(|(_, value)| value?.parse().ok());
        let clients = clients.ok_or_else(|| PostgresError::refused("pooler", "reports no `max_client_conn`"))?;
        Ok(Self { clients, users: users(console).await?.into_iter().map(|(name, (limits, _))| (name, limits)).collect() })
    }

    pub(crate) fn file(&self, live: &Self) -> String {
        let retired = live.users.keys().filter(|user| !self.users.contains_key(*user));
        format!("{self}{}", retired.format_with("", |user, write| write(&format_args!("'{user}' = pool_size=-1\n"))))
    }

    fn narrowed(&self, next: &Self) -> Self {
        let users = self.users.iter().map(|(user, active)| {
            let narrowed = next.users.get(user).map_or(*active, |next| UserLimits {
                pool_size: next.pool_size.min(active.pool_size),
                connections: next.connections.min(active.connections),
                clients: next.clients.min(active.clients),
            });
            (user.clone(), narrowed)
        });
        Self { clients: self.clients.min(next.clients), users: users.collect() }
    }

    fn admitting(&self, logins: &BTreeMap<String, PooledLogin>) -> Self {
        let others = self.users.iter().filter(|(user, _)| !logins.contains_key(*user)).map(|(user, limits)| (user.clone(), *limits));
        let changed = logins.iter().filter_map(|(user, login)| {
            let shared = match login {
                PooledLogin::Admitted { principal, .. } => principal,
                PooledLogin::Disconnected { .. } => user,
                PooledLogin::Removed => return None,
            };
            Some((user.clone(), *self.users.get(shared)?))
        });
        Self { clients: self.clients, users: others.chain(changed).collect() }
    }
}

pub(crate) async fn settle(console: &mut PgConnection, names: &[String]) -> Result<(), PostgresError> {
    const LONGEST: Duration = Duration::from_secs(1);
    if names.is_empty() {
        return Ok(());
    }
    let settling = async {
        let mut former = None;
        loop {
            let present = servers(&mut *console).await?.into_iter().filter(|server| names.contains(&server.database)).map(|server| (server.is_signing_in, server.process));
            let present = present.collect::<BTreeSet<_>>();
            if former.as_ref() == Some(&present) && present.iter().all(|(is_signing_in, _)| !is_signing_in) {
                break Ok(());
            }
            former = Some(present);
            sleep(LOGIN_RETRY).await;
        }
    };
    timeout(LONGEST, settling).await.unwrap_or(Ok(()))
}

async fn servers(console: &mut PgConnection) -> Result<Vec<PooledConnection>, sqlx::Error> {
    let read = |row: &PgRow| {
        let (is_signing_in, is_retired) = (row.try_get::<&str, _>("state")? == "new", count(row, "close_needed")? > 0);
        Ok(PooledConnection { user: row.try_get("user")?, database: row.try_get("database")?, process: row.try_get("remote_pid")?, is_signing_in, is_retired })
    };
    listed(console, "SHOW SERVERS", read).await
}

async fn clients(console: &mut PgConnection) -> Result<Vec<PooledClient>, sqlx::Error> {
    let clients = listed(console, "SHOW SOCKETS", |row| {
        let (id, is_signing_in) = (row.try_get::<i32, _>("id")?.cast_unsigned(), row.try_get::<&str, _>("state")? == "cl_login");
        Ok((row.try_get::<&str, _>("type")? == "C").then_some(PooledClient { id, user: row.try_get("user")?, database: row.try_get("database")?, is_signing_in }))
    });
    Ok(clients.await?.into_iter().flatten().collect())
}

async fn crowded(console: &mut PgConnection) -> Result<Vec<String>, sqlx::Error> {
    Ok(users(console).await?.into_iter().filter(|(_, (limits, connections))| *connections > limits.connections).map(|(name, _)| name).collect())
}
