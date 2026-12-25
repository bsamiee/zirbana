use std::collections::{BTreeMap, BTreeSet};
use std::io;

use itertools::Itertools;
use postgres_protocol::password::scram_sha_256;
use secrecy::{ExposeSecret, SecretString};
use sqlx::PgConnection;
use tokio::task::spawn_blocking;

use crate::connection::{Server, execute, execute_formatted, identifier, literal};
use crate::databases::Claim;
use crate::errors::PostgresError;
use crate::ownership::{HeldRole, Verifier, role_mark, unowned};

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
    pub(crate) async fn role(
        &self,
        name: &str,
        held: &HeldRole,
        password: Option<&SecretString>,
        (required, adopted, databases): (&BTreeSet<&str>, &BTreeSet<&str>, &BTreeSet<&str>),
    ) -> Result<Role, PostgresError> {
        let state = match held.claim(self.owner) {
            Claim::Nobody if adopted.contains(name) => RoleState::PasswordMismatch,
            Claim::Nobody | Claim::Another if required.contains(name) && name != self.endpoints.administrator => return Err(unowned("role", name)),
            Claim::Nobody | Claim::Another => RoleState::Unmanaged,
            Claim::Own if !held.is_enabled && held.is_connected => RoleState::Terminating,
            Claim::Own if !held.is_enabled => RoleState::Disabled,
            Claim::Own if !required.contains(name) => RoleState::Active,
            Claim::Own => match password {
                Some(password) if !held.needs_password && self.accepts(name, password, held.verifier.as_ref()).await? => RoleState::Active,
                _ => RoleState::PasswordMismatch,
            },
        };
        let left = held.entered.iter().filter(|database| !databases.contains(database.as_str())).cloned().collect();
        Ok(Role { state, connection_limit: held.connection_limit, restrictions: held.restrictions.clone(), left })
    }

    async fn accepts(&self, role: &str, password: &SecretString, verifier: Option<&Verifier>) -> Result<bool, PostgresError> {
        match verifier {
            Some(verifier) => {
                let (verifier, password) = (verifier.clone(), password.clone());
                Ok(spawn_blocking(move || verifier.accepts(&password)).await.map_err(io::Error::from)?)
            }
            None => match self.endpoints.verify_login(role, password, self.endpoints.database).await {
                Ok(()) => Ok(true),
                Err(failure) => match failure.answer().map(|answer| (answer.code(), answer.routine())) {
                    Some(("28P01", _)) => Ok(false),
                    Some(("42501", Some("CheckMyDatabase")) | ("53300", Some("InitPostgres" | "InitializeSessionUserId" | "CheckMyDatabase"))) => Ok(true),
                    _ => Err(failure),
                },
            },
        }
    }
}

// --- [PLANNING]

pub(crate) fn changes(required: &BTreeMap<&str, i32>, observed: &BTreeMap<String, Role>) -> BTreeMap<String, Vec<RoleChange>> {
    let names = required.keys().copied().merge(observed.keys().map(String::as_str)).dedup();
    let changing = names.filter_map(|name| {
        let (wanted, held) = (required.get(name).copied(), observed.get(name));
        let login = match (held.map(|held| held.state), wanted) {
            (Some(RoleState::Unmanaged), _) => return None,
            (None, _) => Some(RoleChange::Create),
            (Some(RoleState::PasswordMismatch | RoleState::Terminating | RoleState::Disabled), Some(_)) => Some(RoleChange::ResetLogin),
            (Some(RoleState::Active | RoleState::PasswordMismatch | RoleState::Terminating), None) => Some(RoleChange::Disable),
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

pub(crate) fn login(verb: &str, role: &str, password: &SecretString, owner: &str) -> String {
    let (role, password, mark) = (identifier(role), literal(&scram_sha_256(password.expose_secret().as_bytes())), literal(&role_mark(owner)));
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
                let (named, mark) = (identifier(role), literal(&role_mark(self.owner)));
                execute(connection, format!("ALTER ROLE {named} NOLOGIN PASSWORD NULL; COMMENT ON ROLE {named} IS {mark}")).await?;
                let direct = sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = $1").bind(role).execute(connection);
                let (direct, pooled) = tokio::join!(direct, self.endpoints.disconnect_clients(role, self.drain));
                direct?;
                pooled?;
            }
            RoleChange::LimitConnections(connections) => execute(connection, format!("ALTER ROLE {} CONNECTION LIMIT {connections}", identifier(role))).await?,
            RoleChange::Restrict(statements) => execute(connection, statements.join("; ")).await?,
            RoleChange::LeaveDatabases(databases) => {
                for database in databases {
                    self.endpoints.with_session(database, async |session| Ok(execute_formatted(session, sqlx::query_scalar(REVOKING).bind(role)).await?)).await?;
                }
            }
        }
        Ok(())
    }
}
