use std::collections::{BTreeMap, BTreeSet};
use std::io;

use itertools::{EitherOrBoth, Itertools};
use secrecy::{ExposeSecret, SecretString};
use sqlx::PgConnection;
use tokio::task::spawn_blocking;

use crate::connection::{execute, execute_formatted, identifier, literal};
use crate::databases::{Claim, DatabaseChange};
use crate::errors::PostgresError;
use crate::ownership::{HeldRole, Verifier, role_mark};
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
    pub is_widened: bool = false,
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
                Some(password) if !held.is_expiring => self.opens(name, password, held.verifier.as_ref()).await?,
                _ => RoleState::PasswordMismatch,
            },
        };
        let is_widened = held.is_widened && !matches!(state, RoleState::Unmanaged | RoleState::Foreign);
        Ok(Role { state, connection_limit: held.connection_limit, is_widened })
    }

    async fn opens(&self, role: &str, password: &SecretString, verifier: Option<&Verifier>) -> Result<RoleState, PostgresError> {
        let is_accepted = match verifier {
            Some(verifier) if password.expose_secret().is_ascii() => {
                let (verifier, password) = (verifier.clone(), password.clone());
                spawn_blocking(move || verifier.accepts(&password)).await.map_err(io::Error::from)?
            }
            _ => match self.endpoints.verify_login(role, password, self.endpoints.database).await {
                Ok(()) => true,
                Err(failure) => match failure.answer().map(|answer| (answer.code(), answer.routine())) {
                    Some(("28P01", _)) => false,
                    Some(("42501", Some("CheckMyDatabase")) | ("53300", Some("InitializeSessionUserId" | "CheckMyDatabase"))) => true,
                    _ => return Err(failure),
                },
            },
        };
        Ok(if is_accepted { RoleState::Active } else { RoleState::PasswordMismatch })
    }
}

// --- [PLANNING]

pub(crate) fn changes(required: &BTreeMap<&str, i32>, observed: &BTreeMap<String, Role>) -> Vec<DatabaseChange> {
    let limit = |role: &str, connections, previous| (previous != Some(connections)).then(|| DatabaseChange::LimitConnections { role: role.to_owned(), connections });
    required
        .iter()
        .merge_join_by(observed, |(role, _), (held, _)| (**role).cmp(held.as_str()))
        .flat_map(|joined| match joined {
            EitherOrBoth::Left((role, &connections)) => [Some(DatabaseChange::CreateRole { role: (*role).to_owned() }), limit(role, connections, None)],
            EitherOrBoth::Both((role, &connections), (_, held)) => match held.state {
                RoleState::PasswordMismatch => [Some(DatabaseChange::ResetPassword { role: (*role).to_owned() }), limit(role, connections, held.connection_limit)],
                RoleState::Terminating | RoleState::Disabled => [Some(DatabaseChange::EnableLogin { role: (*role).to_owned() }), limit(role, connections, held.connection_limit)],
                RoleState::Active => [None, limit(role, connections, held.connection_limit)],
                RoleState::Unmanaged | RoleState::Foreign => [None, None],
            },
            EitherOrBoth::Right((role, held)) =>
                [matches!(held.state, RoleState::Active | RoleState::PasswordMismatch | RoleState::Terminating).then(|| DatabaseChange::DisableRole { role: role.clone() }), None],
        })
        .flatten()
        .chain(observed.iter().filter(|(_, held)| held.is_widened).map(|(role, _)| DatabaseChange::RestrictRole { role: role.clone() }))
        .collect()
}

// --- [EXECUTION]

pub(crate) fn login(verb: &str, role: &str, password: &SecretString, owner: &str) -> String {
    let (role, password, mark) = (identifier(role), literal(password.expose_secret()), literal(&role_mark(owner)));
    format!("{verb} ROLE {role} LOGIN PASSWORD {password} VALID UNTIL 'infinity'; COMMENT ON ROLE {role} IS {mark}")
}

pub(crate) async fn assume(connection: &mut PgConnection, roles: &[&str]) -> Result<(), sqlx::Error> {
    let statement = sqlx::query_scalar(
        "SELECT string_agg(format('GRANT %I TO %I WITH SET TRUE, INHERIT TRUE', rolname, current_user), '; ') FROM pg_catalog.pg_roles
         WHERE rolname = ANY($1) AND NOT (pg_has_role(oid, 'SET') AND pg_has_role(oid, 'USAGE')) HAVING count(*) > 0",
    );
    execute_formatted(connection, statement.bind(roles)).await
}

pub(crate) async fn restrict(connection: &mut PgConnection, role: &str) -> Result<(), sqlx::Error> {
    let statement = sqlx::query_scalar(
        "SELECT string_agg(action, '; ') FROM pg_catalog.pg_roles r CROSS JOIN LATERAL (
             SELECT format('ALTER ROLE %I %s', rolname, attributes) FROM concat_ws(' ', CASE WHEN rolsuper THEN 'NOSUPERUSER' END, CASE WHEN rolcreatedb THEN 'NOCREATEDB' END,
                 CASE WHEN rolcreaterole THEN 'NOCREATEROLE' END, CASE WHEN rolreplication THEN 'NOREPLICATION' END, CASE WHEN rolbypassrls THEN 'NOBYPASSRLS' END) attributes WHERE attributes <> ''
             UNION ALL SELECT format('REVOKE %I FROM %I GRANTED BY %I CASCADE', pg_get_userbyid(roleid), rolname, pg_get_userbyid(grantor))
             FROM pg_catalog.pg_auth_members WHERE member = r.oid AND pg_has_role(grantor, 'USAGE')
         ) widened(action) WHERE rolname = $1 HAVING count(*) > 0",
    );
    execute_formatted(connection, statement.bind(role)).await
}

impl Server<'_> {
    pub(crate) async fn disable(&self, connection: &mut PgConnection, role: &str) -> Result<(), PostgresError> {
        assume(connection, &[role]).await?;
        let (named, mark) = (identifier(role), literal(&role_mark(self.owner)));
        execute(connection, format!("ALTER ROLE {named} NOLOGIN PASSWORD NULL; COMMENT ON ROLE {named} IS {mark}")).await?;
        let direct = sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = $1").bind(role).execute(connection);
        let (direct, pooled) = tokio::join!(direct, self.endpoints.disconnect_clients(role));
        direct?;
        pooled
    }
}
