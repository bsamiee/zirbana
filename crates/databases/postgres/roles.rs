use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::{EitherOrBoth, Itertools};
use secrecy::{ExposeSecret, SecretString};
use sqlx::{Connection, FromRow, PgConnection};

use crate::connection::{execute_formatted, login_error};
use crate::databases::DatabaseChange;
use crate::errors::PostgresError;
use crate::ownership::role_mark;
use crate::pgbouncer;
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
    pub fn iter(&self) -> impl Iterator<Item = &str> { [&self.writer, &self.reader, &self.owner].into_iter().chain(&self.additional).map(String::as_str) }

    pub(crate) fn runtime(&self) -> [&str; 2] { [&self.writer, &self.reader] }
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

impl RoleState {
    pub(crate) const fn is_marked(self) -> bool { matches!(self, Self::Active | Self::PasswordMismatch | Self::Terminating | Self::Disabled) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Role {
    pub state: RoleState,
    pub connection_limit: Option<i32>,
}

#[derive(Debug, FromRow)]
pub(crate) struct Account {
    pub(crate) name: String,
    pub(crate) enabled: bool,
    connections: Option<i32>,
    comment: Option<String>,
    expiring: bool,
    pub(crate) active: bool,
}

impl Account {
    pub(crate) fn is_marked(&self, owner: &str) -> bool { self.comment.as_deref() == Some(role_mark(owner).as_str()) }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LoginProbe<'probe> {
    pub(crate) database: &'probe str,
    pub(crate) password: Option<&'probe SecretString>,
    pub(crate) required: bool,
    pub(crate) libraries_drifted: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

pub(crate) async fn accounts(connection: &mut PgConnection, names: &[&str]) -> Result<Vec<Account>, sqlx::Error> {
    sqlx::query_as(
        "SELECT rolname::text AS name, rolcanlogin AS enabled, nullif(rolconnlimit, -1) AS connections, shobj_description(oid, 'pg_authid') AS comment,
                coalesce(rolvaliduntil <> 'infinity'::timestamptz, false) AS expiring, EXISTS (SELECT FROM pg_stat_activity a WHERE a.usesysid = r.oid) AS active
         FROM pg_roles r WHERE rolname = ANY($1)",
    )
    .bind(names)
    .fetch_all(connection)
    .await
}

impl Server<'_> {
    pub(crate) async fn role(&self, account: &Account, LoginProbe { database, password, required, libraries_drifted }: LoginProbe<'_>) -> Result<Role, PostgresError> {
        let (role, marked) = (account.name.as_str(), account.is_marked(self.owner));
        let (accepted, rejected) = match (marked, account.expiring) {
            (true, false) => (RoleState::Active, RoleState::PasswordMismatch),
            (true, true) => (RoleState::PasswordMismatch, RoleState::PasswordMismatch),
            (false, _) => (RoleState::Unmanaged, RoleState::Foreign),
        };
        let state = match (account.enabled, password) {
            (false, _) if !marked => RoleState::Foreign,
            (false, _) if account.active => RoleState::Terminating,
            (false, _) => RoleState::Disabled,
            (true, _) if !required =>
                if marked {
                    RoleState::Active
                } else {
                    RoleState::Foreign
                },
            (true, None) => rejected,
            (true, Some(password)) => match PgConnection::connect_with(&self.endpoints.login(role, password, database)?).await {
                Ok(probe) => probe.close().await.map(|()| accepted)?,
                Err(source) => match login_error(&source) {
                    Some(("28P01", _)) => rejected,
                    Some(("42501", Some("CheckMyDatabase"))) if marked => accepted,
                    Some(("53300", Some("InitializeSessionUserId" | "CheckMyDatabase"))) => accepted,
                    Some((_, Some("internal_load_library"))) if libraries_drifted => accepted,
                    _ => return Err(PostgresError::from(source).within(role, database)),
                },
            },
        };
        Ok(Role { state, connection_limit: account.connections })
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
                RoleState::Unmanaged => [None, limit(role, connections, None)],
                RoleState::Foreign => [None, None],
            },
            EitherOrBoth::Right((role, held)) =>
                [matches!(held.state, RoleState::Active | RoleState::PasswordMismatch | RoleState::Terminating).then(|| DatabaseChange::DisableRole { role: role.clone() }), None],
        })
        .flatten()
        .collect()
}

// --- [EXECUTION]

pub(crate) async fn assume(connection: &mut PgConnection, roles: &[&str]) -> Result<(), sqlx::Error> {
    let statement = sqlx::query_scalar(
        "SELECT string_agg(format('GRANT %I TO %I WITH SET TRUE, INHERIT TRUE', rolname, current_user), '; ') FROM pg_catalog.pg_roles
         WHERE rolname = ANY($1) AND NOT (pg_has_role(oid, 'SET') AND pg_has_role(oid, 'USAGE')) HAVING count(*) > 0",
    );
    execute_formatted(connection, statement.bind(roles)).await
}

impl Server<'_> {
    pub(crate) async fn set_login(&self, connection: &mut PgConnection, verb: &str, role: &str, password: &SecretString) -> Result<(), sqlx::Error> {
        let statement = sqlx::query_scalar("SELECT format('%4$s ROLE %1$I LOGIN PASSWORD %2$L VALID UNTIL ''infinity''; COMMENT ON ROLE %1$I IS %3$L', $1::text, $2::text, $3::text, $4::text)");
        execute_formatted(connection, statement.bind(role).bind(password.expose_secret()).bind(role_mark(self.owner)).bind(verb)).await
    }

    pub(crate) async fn limit_connections(&self, connection: &mut PgConnection, role: &str, connections: i32) -> Result<(), sqlx::Error> {
        let statement = sqlx::query_scalar("SELECT format('ALTER ROLE %1$I CONNECTION LIMIT %2$s; COMMENT ON ROLE %1$I IS %3$L', $1::text, $2::int, $3::text)");
        execute_formatted(connection, statement.bind(role).bind(connections).bind(role_mark(self.owner))).await
    }

    pub(crate) async fn disable(&self, connection: &mut PgConnection, role: &str) -> Result<(), PostgresError> {
        assume(connection, &[role]).await?;
        execute_formatted(connection, sqlx::query_scalar("SELECT format('ALTER ROLE %I NOLOGIN PASSWORD NULL', $1::text)").bind(role)).await?;
        OptionFuture::from(self.endpoints.pooler.map(|port| pgbouncer::disconnect_clients(port, self.endpoints.password, role))).await.transpose()?;
        sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = $1").bind(role).execute(connection).await?;
        Ok(())
    }
}

pub(crate) fn foreign<'role>(required: impl IntoIterator<Item = &'role str>, observed: &BTreeMap<String, Role>) -> BTreeSet<&'role str> {
    required.into_iter().filter(|role| observed.get(*role).is_some_and(|held| held.state == RoleState::Foreign)).collect()
}
