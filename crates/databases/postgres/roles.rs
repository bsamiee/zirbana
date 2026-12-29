use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use postgres_protocol::password::scram_sha_256;
use secrecy::{ExposeSecret, SecretString};
use sqlx::{Connection, PgConnection};
use tokio::task::spawn_blocking;

use crate::connection::{Server, execute, execute_formatted, identifier, literal, pauses};
use crate::installation::ADMINISTRATOR;
use crate::ownership::{ClusterCatalog, RoleEntry, Verifier, role_comment, unowned};
use crate::{databases::Claim, errors::PostgresError};

// --- [MODULES] -------------------------------------------------------------------------

pub mod connection_limits;
pub mod privileges;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginSpec<'spec> {
    pub role: &'spec str,
    pub direct_connections: u64,
    pub pooled_clients: BTreeMap<&'spec str, u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleState {
    Active,
    Unmanaged,
    PasswordMismatch,
    MembershipMismatch,
    Terminating,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Role {
    pub state: RoleState,
    pub connection_limit: Option<i32>,
    pub restrictions: Vec<String> = Vec::new(),
    pub left: Vec<String> = Vec::new(),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoleChange {
    Create,
    ResetLogin,
    Disable,
    LimitConnections(i32),
    Restrict(Vec<String>),
    LeaveDatabases(Vec<String>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Server<'_> {
    pub async fn issued_logins<'login>(&self, logins: impl IntoIterator<Item = (&'login str, &'login str, &'login SecretString)>) -> Result<BTreeMap<String, Role>, PostgresError> {
        let expected = logins.into_iter().map(|(principal, user, password)| (user, (principal, password))).collect::<BTreeMap<_, _>>();
        if expected.is_empty() {
            return Ok(BTreeMap::new());
        }
        let names = expected.keys().copied().collect::<Vec<_>>();
        let catalog = self.with_cluster(self.endpoints.database, None, async |connection| Ok(ClusterCatalog::read(connection, self.endpoints.superuser, (&[], &names)).await?)).await?;
        let issued = catalog.roles.into_iter().filter_map(|(user, held)| Some((*expected.get(user.as_str())?, user, held)));
        let observing = stream::iter(issued).map(async |((principal, password), user, held)| {
            let state = match held.claim(self.owner) {
                Claim::Own => self.login_state(&user, &held, Some(password), Some(principal)).await?,
                Claim::Nobody | Claim::Another => RoleState::Unmanaged,
            };
            let restrictions = held.restrictions(Some(principal)).map(str::to_owned).collect();
            Ok((user, Role { state, connection_limit: held.connection_limit, restrictions, left: held.entered }))
        });
        observing.buffer_unordered(self.concurrency.get()).try_collect().await
    }

    pub(crate) async fn role(
        &self,
        name: &str,
        held: &RoleEntry,
        password: Option<&SecretString>,
        (required, adopted, databases): (&BTreeSet<&str>, &BTreeSet<&str>, &BTreeSet<&str>),
    ) -> Result<Role, PostgresError> {
        let state = match held.claim(self.owner) {
            Claim::Nobody if adopted.contains(name) => RoleState::PasswordMismatch,
            Claim::Nobody | Claim::Another if required.contains(name) && name != self.endpoints.administrator => return Err(unowned("role", name)),
            Claim::Nobody | Claim::Another => RoleState::Unmanaged,
            Claim::Own if held.is_enabled && password.is_none() && !required.contains(name) => RoleState::Active,
            Claim::Own => self.login_state(name, held, password, None).await?,
        };
        let left = held.entered.iter().filter(|database| !databases.contains(database.as_str())).cloned().collect();
        Ok(Role { state, connection_limit: held.connection_limit, restrictions: held.restrictions(None).map(str::to_owned).collect(), left })
    }

    async fn login_state(&self, name: &str, held: &RoleEntry, password: Option<&SecretString>, principal: Option<&str>) -> Result<RoleState, PostgresError> {
        Ok(match password {
            _ if !held.is_enabled && held.is_connected => RoleState::Terminating,
            _ if !held.is_enabled || principal.is_some() && held.connection_limit == Some(0) => RoleState::Disabled,
            _ if principal.is_some_and(|role| !held.inherits(role)) => RoleState::MembershipMismatch,
            Some(password) if !held.needs_password && self.accepts(name, password, held.verifier.as_ref()).await? => RoleState::Active,
            _ => RoleState::PasswordMismatch,
        })
    }

    async fn accepts(&self, role: &str, password: &SecretString, verifier: Option<&Verifier>) -> Result<bool, PostgresError> {
        match verifier {
            Some(verifier) => {
                let (verifier, password) = (verifier.clone(), password.clone());
                Ok(spawn_blocking(move || verifier.accepts(&password)).await.map_err(io::Error::from)?)
            }
            None => match self.endpoints.verify_login(role, password, self.endpoints.database).await {
                Ok(()) => Ok(true),
                Err(failure) => match failure.database_error().map(|answer| (answer.code(), answer.routine())) {
                    Some(("28P01", _)) => Ok(false),
                    Some(("42501", Some("CheckMyDatabase")) | ("53300", Some("InitPostgres" | "InitializeSessionUserId" | "CheckMyDatabase"))) => Ok(true),
                    _ => Err(failure),
                },
            },
        }
    }
}

// --- [PLANNING]

pub(crate) fn changes<'name>(names: impl Iterator<Item = &'name str>, required: &BTreeMap<&str, i32>, observed: &BTreeMap<String, Role>) -> BTreeMap<String, Vec<RoleChange>> {
    let changing = names.filter_map(|name| {
        let (wanted, held) = (required.get(name).copied(), observed.get(name));
        let login = match (held.map(|held| held.state), wanted) {
            (Some(RoleState::Unmanaged), _) | (None, None) => return None,
            (None, Some(_)) => Some(RoleChange::Create),
            (Some(RoleState::PasswordMismatch | RoleState::MembershipMismatch | RoleState::Terminating | RoleState::Disabled), Some(_)) => Some(RoleChange::ResetLogin),
            (Some(RoleState::Active | RoleState::PasswordMismatch | RoleState::MembershipMismatch | RoleState::Terminating), None) => Some(RoleChange::Disable),
            (Some(RoleState::Active), Some(_)) | (Some(RoleState::Disabled), None) => None,
        };
        let limit = wanted.filter(|&connections| held.and_then(|held| held.connection_limit) != Some(connections)).map(RoleChange::LimitConnections);
        let [restrictions, left] = held.map_or_default(|held| [held.restrictions.clone(), held.left.clone()]);
        let restriction = (!restrictions.is_empty()).then_some(RoleChange::Restrict(restrictions));
        let leaving = (!left.is_empty()).then_some(RoleChange::LeaveDatabases(left));
        let changes = [login, limit, restriction, leaving].into_iter().flatten().collect::<Vec<_>>();
        (!changes.is_empty()).then(|| (name.to_owned(), changes))
    });
    changing.collect()
}

// --- [EXECUTION]

fn password_literal(password: &SecretString) -> String { literal(&scram_sha_256(password.expose_secret().as_bytes())) }

pub(crate) fn login(verb: &str, role: &str, password: &SecretString, owner: &str) -> String {
    let (role, password, mark) = (identifier(role), password_literal(password), literal(&role_comment(owner)));
    format!("{verb} ROLE {role} LOGIN PASSWORD {password} VALID UNTIL 'infinity'; COMMENT ON ROLE {role} IS {mark}")
}

pub(crate) async fn assume(connection: &mut PgConnection, roles: &[&str]) -> Result<(), sqlx::Error> {
    let statement = sqlx::query_scalar(
        "SELECT string_agg(format('GRANT %I TO %I WITH SET TRUE, INHERIT TRUE', rolname, current_user), '; ') FROM pg_catalog.pg_roles
         WHERE rolname = ANY($1) AND NOT (pg_has_role(oid, 'SET') AND pg_has_role(oid, 'USAGE')) HAVING count(*) > 0",
    );
    execute_formatted(connection, statement.bind(roles)).await
}

impl Server<'_> {
    pub async fn issue_login(&self, database: &str, principal: &str, role: &str, password: &SecretString) -> Result<(), PostgresError> {
        self.configure_login(principal, role, password).await?;
        self.endpoints.verify_login(role, password, database).await
    }

    pub async fn configure_login(&self, principal: &str, role: &str, password: &SecretString) -> Result<(), PostgresError> {
        (!role.is_empty() && role != principal && role.len() <= crate::installation::MAX_IDENTIFIER_LENGTH)
            .ok_or_else(|| PostgresError::refused(format_args!("role `{role}`"), "must be a different PostgreSQL login name"))?;
        self.with_cluster(self.endpoints.database, None, async |connection| {
            let mut transaction = connection.begin().await?;
            let cluster = ClusterCatalog::read(&mut transaction, self.endpoints.superuser, (&[], &[principal, role])).await?;
            let stable = cluster.roles.get(principal).filter(|held| held.claim(self.owner) == Claim::Own).ok_or_else(|| unowned("role", principal))?;
            let prior = cluster.roles.get(role);
            let login_change = match prior {
                None => Some(login("CREATE", role, password, self.owner)),
                Some(held) if held.claim(self.owner) != Claim::Own => return Err(unowned("role", role)),
                Some(held) if !held.is_enabled || held.needs_password || !self.accepts(role, password, held.verifier.as_ref()).await? => Some(login("ALTER", role, password, self.owner)),
                Some(_) => None,
            };
            let restrictions = prior.into_iter().flat_map(|held| held.restrictions(Some(principal)));
            let commands = login_change.as_deref().into_iter().chain(restrictions).join("; ");
            let modified = !commands.is_empty();
            if modified {
                execute(&mut transaction, commands).await?;
            }
            let settings = sqlx::query_scalar::<_, String>(include_str!("roles/login.sql")).bind(principal).bind(role).bind(stable.connection_limit.unwrap_or(-1));
            let statement = settings.fetch_optional(&mut *transaction).await?;
            let refresh = self.endpoints.pooler.is_some() && prior.is_some_and(|held| modified || statement.is_some() || held.settings_pending(self.owner));
            let mark = |comment: String| format!("COMMENT ON ROLE {} IS {}", identifier(role), literal(&comment));
            let pending = refresh.then(|| mark(serde_json::json!({ "owner": self.owner, "settings_pending": true }).to_string()));
            if statement.is_some() || pending.is_some() {
                execute(&mut transaction, statement.into_iter().chain(pending).join("; ")).await?;
            }
            transaction.commit().await?;
            if refresh {
                let affected = sqlx::query_scalar::<_, String>("SELECT DISTINCT datname::text FROM pg_catalog.pg_stat_activity WHERE usename = $1 AND datname IS NOT NULL");
                for database in affected.bind(role).fetch_all(&mut *connection).await? {
                    self.endpoints
                        .reconnect_pooler(Some(&database), self.drain)
                        .await?
                        .ok_or_else(|| PostgresError::refused(role, format_args!("still has pooled sessions on database `{database}` with former settings")))?;
                }
                execute(connection, mark(role_comment(self.owner))).await?;
            }
            Ok(())
        })
        .await?;
        self.endpoints.login_limits(role, Some(principal)).await
    }

    pub async fn retire_login(&self, role: &str, replacement: Option<&SecretString>) -> Result<(), PostgresError> {
        self.with_cluster(self.endpoints.database, None, async |connection| {
            let cluster = ClusterCatalog::read(connection, self.endpoints.superuser, (&[], &[role])).await?;
            match cluster.roles.get(role) {
                None if replacement.is_none() => self.endpoints.disconnect_clients(role, self.drain).await,
                Some(held) if held.claim(self.owner) == Claim::Own => {
                    let change = replacement.map_or_else(|| "NOLOGIN PASSWORD NULL".to_owned(), |password| format!("PASSWORD {}", password_literal(password)));
                    execute(connection, format!("ALTER ROLE {} {change}", identifier(role))).await?;
                    self.disconnect_role(connection, role).await
                }
                None | Some(_) => Err(unowned("role", role)),
            }
        })
        .await
    }

    pub async fn change_password(&self, next: &SecretString) -> Result<(), PostgresError> {
        let current = self.endpoints;
        current.pooler.is_none().then_some(()).ok_or_else(|| PostgresError::refused(current.administrator, "needs a second login while the pooler uses its password"))?;
        let changed = self
            .with_cluster(current.database, None, async |connection| {
                let password = password_literal(next);
                Ok(execute(connection, format!("ALTER ROLE SESSION_USER PASSWORD {password}")).await?)
            })
            .await;
        match changed {
            Err(failure) if failure.code() != Some("28P01") => Err(failure),
            _ => {
                let active = Server { endpoints: crate::connection::Endpoints { password: next, ..current }, ..*self };
                active.with_cluster(current.database, None, async |connection| active.disconnect_role(connection, current.administrator).await).await
            }
        }
    }

    pub(crate) async fn disconnect_role(&self, connection: &mut PgConnection, role: &str) -> Result<(), PostgresError> {
        let mut waits = pauses(self.drain);
        while !sqlx::query_scalar::<_, bool>(
            "SELECT coalesce(bool_and(CASE WHEN xact_start IS NULL THEN pg_terminate_backend(pid) ELSE false END), true)
             FROM pg_stat_activity WHERE usename = $1 AND pid <> pg_backend_pid() AND ($2 OR client_addr IS NOT NULL)",
        )
        .bind(role)
        .bind(role != ADMINISTRATOR)
        .fetch_one(&mut *connection)
        .await?
        {
            tokio::time::sleep(waits.next().ok_or_else(|| PostgresError::refused(role, "still has active transactions"))?).await;
        }
        self.endpoints.disconnect_clients(role, self.drain).await
    }

    pub async fn retire_login_pair(&self, principal: &str, former: &str, standby: Option<&SecretString>) -> Result<(), PostgresError> {
        self.retire_login(principal, standby).await?;
        if principal != former {
            self.remove_login(former).await?;
        }
        Ok(())
    }

    pub async fn remove_login(&self, role: &str) -> Result<(), PostgresError> {
        self.retire_login(role, None).await?;
        self.with_cluster(self.endpoints.database, None, async |connection| {
            let cluster = ClusterCatalog::read(connection, self.endpoints.superuser, (&[], &[role])).await?;
            match cluster.roles.get(role) {
                None => Ok(()),
                Some(held) if held.claim(self.owner) == Claim::Own && !held.is_enabled => match execute(connection, format!("DROP ROLE IF EXISTS {}", identifier(role))).await {
                    Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("2BP01") => Ok(()),
                    result => result.map_err(PostgresError::from),
                },
                Some(_) => Err(unowned("role", role)),
            }
        })
        .await?;
        self.endpoints.login_limits(role, None).await
    }

    pub(crate) async fn change_role<'credentials>(
        &self,
        connection: &mut PgConnection,
        role: &str,
        change: &RoleChange,
        password: &(impl Fn(&str) -> Result<&'credentials SecretString, PostgresError> + Sync),
    ) -> Result<(), PostgresError> {
        const REVOKING: &str =
            concat!("WITH ", include_str!("roles/revocations.sql"), "SELECT string_agg(statement, '; ') FROM revocations WHERE role = to_regrole(quote_ident($1)) HAVING count(*) > 0");
        match change {
            RoleChange::Create => execute(connection, login("CREATE", role, password(role)?, self.owner)).await?,
            RoleChange::ResetLogin => execute(connection, login("ALTER", role, password(role)?, self.owner)).await?,
            RoleChange::Disable => {
                assume(connection, &[role]).await?;
                let (named, mark) = (identifier(role), literal(&role_comment(self.owner)));
                execute(connection, format!("ALTER ROLE {named} NOLOGIN PASSWORD NULL; COMMENT ON ROLE {named} IS {mark}")).await?;
                self.disconnect_role(connection, role).await?;
            }
            RoleChange::LimitConnections(connections) => execute(connection, format!("ALTER ROLE {} CONNECTION LIMIT {connections}", identifier(role))).await?,
            RoleChange::Restrict(statements) => execute(connection, statements.join("; ")).await?,
            RoleChange::LeaveDatabases(databases) =>
                for database in databases {
                    self.with_cluster(database, None, async |session| Ok(execute_formatted(session, sqlx::query_scalar(REVOKING).bind(role)).await?)).await?;
                },
        }
        Ok(())
    }
}
