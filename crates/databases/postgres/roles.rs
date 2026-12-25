use std::collections::{BTreeMap, BTreeSet};
use std::io;

use itertools::Itertools;
use secrecy::SecretString;
use sqlx::PgConnection;
use tokio::task::spawn_blocking;

use crate::connection::{execute, execute_formatted, identifier, literal};
use crate::databases::{Claim, DatabaseChange};
use crate::errors::PostgresError;
use crate::ownership::{HeldRole, Verifier, role_mark, verifier};
use crate::server::Server;

// --- [MODULES] -------------------------------------------------------------------------

pub mod connection_limits;
pub mod privileges;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleNames {
    pub writer: String,
    pub reader: String,
    pub owner: String,
    pub additional: Vec<String>,
}

impl RoleNames {
    #[must_use]
    pub fn derived(database: &str) -> Self { Self { writer: database.to_owned(), reader: format!("{database}_read"), owner: format!("{database}_owner"), additional: Vec::new() } }

    pub fn iter(&self) -> impl Iterator<Item = &str> { [&self.writer, &self.reader, &self.owner].into_iter().chain(&self.additional).map(String::as_str) }

    #[must_use]
    pub fn runtime(&self) -> [&str; 2] { [&self.writer, &self.reader] }
}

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
    Foreign,
    PasswordMismatch,
    Terminating,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Role {
    pub state: RoleState,
    pub connection_limit: Option<i32>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Server<'_> {
    pub(crate) async fn role(&self, name: &str, held: &HeldRole, password: Option<&SecretString>, (required, adopted): (&BTreeSet<&str>, &BTreeSet<&str>)) -> Result<Role, PostgresError> {
        let state = match held.claim(self.owner) {
            Claim::Another => RoleState::Foreign,
            Claim::Nobody if adopted.contains(name) => RoleState::PasswordMismatch,
            Claim::Nobody => RoleState::Unmanaged,
            Claim::Own if !held.is_enabled && held.is_connected => RoleState::Terminating,
            Claim::Own if !held.is_enabled => RoleState::Disabled,
            Claim::Own if !required.contains(name) => RoleState::Active,
            Claim::Own => match password {
                Some(password) if !held.needs_password && self.accepts(name, password, held.verifier.as_ref()).await? => RoleState::Active,
                _ => RoleState::PasswordMismatch,
            },
        };
        Ok(Role { state, connection_limit: held.connection_limit })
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

pub(crate) fn changes(required: &BTreeMap<&str, i32>, observed: &BTreeMap<String, Role>) -> Vec<DatabaseChange> {
    let names = required.keys().copied().merge(observed.keys().map(String::as_str)).dedup();
    let changing = names.flat_map(|name| {
        let (role, wanted, held) = (name.to_owned(), required.get(name), observed.get(name));
        let drifted = wanted.filter(|&&connections| held.and_then(|held| held.connection_limit) != Some(connections));
        let limit = drifted.map(|&connections| DatabaseChange::LimitConnections { role: name.to_owned(), connections });
        match (held.map(|held| held.state), wanted) {
            (None, Some(_)) => [Some(DatabaseChange::CreateRole { role }), limit],
            (Some(RoleState::PasswordMismatch), Some(_)) => [Some(DatabaseChange::ResetPassword { role }), limit],
            (Some(RoleState::Terminating | RoleState::Disabled), Some(_)) => [Some(DatabaseChange::EnableLogin { role }), limit],
            (Some(RoleState::Active), Some(_)) => [None, limit],
            (Some(RoleState::Active | RoleState::PasswordMismatch | RoleState::Terminating), None) => [Some(DatabaseChange::DisableRole { role }), None],
            (Some(RoleState::Unmanaged | RoleState::Foreign | RoleState::Disabled) | None, _) => [None, None],
        }
    });
    changing.flatten().collect()
}

// --- [EXECUTION]

pub(crate) fn login(verb: &str, role: &str, password: &SecretString, owner: &str) -> String {
    let (role, password, mark) = (identifier(role), literal(&verifier(password)), literal(&role_mark(owner)));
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
    pub(crate) async fn disable(&self, connection: &mut PgConnection, role: &str) -> Result<(), PostgresError> {
        assume(connection, &[role]).await?;
        execute(connection, format!("ALTER ROLE {} NOLOGIN PASSWORD NULL", identifier(role))).await?;
        let direct = sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = $1").bind(role).execute(connection);
        let (direct, pooled) = tokio::join!(direct, self.endpoints.disconnect_clients(role));
        direct?;
        pooled
    }
}
