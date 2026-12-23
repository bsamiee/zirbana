use core::num::NonZero;
use std::collections::BTreeMap;

use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{Connection, FromRow, PgConnection};

use crate::connection::{Endpoints, execute_formatted, login_error, open, query_error, with_session};
use crate::databases::Database;
use crate::errors::{OwnedObject, PostgresError};
use crate::extensions::ExtensionChange;
use crate::ownership::role_mark;
use crate::roles::{Role, RoleNames, create, enable, privileges, verify_login};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Server<'server> {
    pub endpoints: Endpoints<'server>,
    pub owner: &'server str,
    pub reserved_schemas: &'server [&'server str],
    pub concurrency: NonZero<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capacity {
    pub max_connections: u32,
    pub superuser_reserved_connections: u32,
    pub reserved_connections: u32,
    pub open_files: u64,
}

impl Capacity {
    pub(crate) async fn read(connection: &mut PgConnection, open_files: u64) -> Result<Self, sqlx::Error> {
        #[derive(FromRow)]
        struct Row {
            maximum: i32,
            superusers: i32,
            reserved: i32,
        }
        let Row { maximum, superusers, reserved } = sqlx::query_as(
            "SELECT current_setting('max_connections')::int AS maximum, current_setting('superuser_reserved_connections')::int AS superusers,
                    current_setting('reserved_connections')::int AS reserved",
        )
        .fetch_one(connection)
        .await?;
        Ok(Self { max_connections: maximum.cast_unsigned(), superuser_reserved_connections: superusers.cast_unsigned(), reserved_connections: reserved.cast_unsigned(), open_files })
    }
}

#[derive(Debug, Clone)]
pub struct LiveState {
    pub free_bytes: Option<u64>,
    pub capacity: Capacity,
    pub extension_changes: BTreeMap<String, Vec<ExtensionChange>>,
    pub roles: BTreeMap<String, Role>,
    pub databases: BTreeMap<String, Database>,
}

// --- [MANAGED]

#[derive(Debug, Clone)]
pub struct ManagedInstance {
    options: PgConnectOptions,
    administrator: String,
    maintenance: String,
    owner: String,
}

impl ManagedInstance {
    pub fn new(host: &str, port: NonZero<u16>, administrator: &str, password: &SecretString, maintenance: &str, owner: &str) -> Result<Self, PostgresError> {
        let options = PgConnectOptions::new_without_pgpass()
            .host(host)
            .port(port.get())
            .username(administrator)
            .password(password.expose_secret())
            .database(maintenance)
            .ssl_mode(PgSslMode::Require)
            .application_name(env!("CARGO_PKG_NAME"));
        options.get_options().is_none().then_some(()).ok_or(PostgresError::SessionOptions)?;
        Ok(Self { options, administrator: administrator.to_owned(), maintenance: maintenance.to_owned(), owner: owner.to_owned() })
    }

    async fn administer<T>(&self, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        with_session(open(&self.options, &self.administrator, &self.maintenance).await?, &self.administrator, &self.maintenance, run).await
    }

    pub async fn reconcile(&self, database: &str, roles: &RoleNames, writer: &SecretString, reader: &SecretString) -> Result<(), PostgresError> {
        let logins = [(roles.writer.as_str(), writer), (roles.reader.as_str(), reader)];
        self.administer(async |admin| {
            for (role, password) in logins {
                self.reconcile_role(admin, role, password).await?;
            }
            self.reconcile_database(admin, database, &roles.writer).await
        })
        .await?;
        let failed = query_error(&self.administrator, database);
        let options = self.options.clone().database(database);
        with_session(open(&options, &self.administrator, database).await?, &self.administrator, database, async |connection| {
            let mut transaction = connection.begin().await.map_err(&failed)?;
            let scope = privileges::PrivilegeScope { owner: &self.owner, reserved_schemas: &[], transferred_from: &[] };
            privileges::reconcile(&mut transaction, database, roles, scope).await.map_err(&failed)?;
            transaction.commit().await.map_err(&failed)
        })
        .await?;
        for (role, password) in logins {
            verify_login(&self.login_options(database, role, password), role, database).await?;
        }
        Ok(())
    }

    async fn reconcile_role(&self, admin: &mut PgConnection, role: &str, password: &SecretString) -> Result<(), PostgresError> {
        let failed = query_error(&self.administrator, &self.maintenance);
        let existing: Option<(Option<String>, bool, bool)> =
            sqlx::query_as("SELECT shobj_description(oid, 'pg_authid'), rolcanlogin, coalesce(rolvaliduntil <> 'infinity'::timestamptz, false) FROM pg_roles WHERE rolname = $1")
                .bind(role)
                .fetch_optional(&mut *admin)
                .await
                .map_err(&failed)?;
        match existing {
            None => create(admin, role, password, &self.owner).await.map_err(failed),
            Some((mark, enabled, expiring)) if mark.as_deref() == Some(role_mark(&self.owner).as_str()) => {
                let current = enabled && !expiring && self.accepts(role, password).await?;
                if current { Ok(()) } else { enable(admin, role, password, &self.owner).await.map_err(failed) }
            }
            Some(_) => Err(PostgresError::Unowned { kind: OwnedObject::Role, name: role.to_owned() }),
        }
    }

    async fn reconcile_database(&self, admin: &mut PgConnection, database: &str, writer: &str) -> Result<(), PostgresError> {
        let failed = query_error(&self.administrator, &self.maintenance);
        let found: Option<(String, bool)> = sqlx::query_as("SELECT pg_get_userbyid(datdba)::text, pg_has_role($2, 'SET') AND pg_has_role($2, 'USAGE') FROM pg_database WHERE datname = $1")
            .bind(database)
            .bind(writer)
            .fetch_optional(&mut *admin)
            .await
            .map_err(&failed)?;
        let (member, exists) = match &found {
            Some((owner, _)) if owner != writer => return Err(PostgresError::Unowned { kind: OwnedObject::Database, name: database.to_owned() }),
            Some((_, member)) => (*member, true),
            None => (false, false),
        };
        if !member {
            let grant = sqlx::query_scalar("SELECT format('GRANT %I TO %I WITH SET TRUE, INHERIT TRUE', $1::text, current_user)").bind(writer);
            execute_formatted(admin, grant).await.map_err(&failed)?;
        }
        if !exists {
            let create = sqlx::query_scalar("SELECT format('CREATE DATABASE %I OWNER %I', $1::text, $2::text)").bind(database).bind(writer);
            execute_formatted(admin, create).await.map_err(failed)?;
        }
        Ok(())
    }

    pub async fn available_connections(&self) -> Result<i32, PostgresError> {
        self.administer(async |connection| {
            sqlx::query_scalar(
                "SELECT current_setting('max_connections')::int - current_setting('superuser_reserved_connections')::int - coalesce(current_setting('reserved_connections', true)::int, 0) - 1",
            )
            .fetch_one(connection)
            .await
            .map_err(query_error(&self.administrator, &self.maintenance))
        })
        .await
    }

    pub async fn verify_pool(&self, host: &str, port: NonZero<u16>, database: &str, role: &str, password: &SecretString) -> Result<(), PostgresError> {
        let options = self.login_options(database, role, password).host(host).port(port.get()).statement_cache_capacity(0);
        verify_login(&options, role, database).await
    }

    fn login_options(&self, database: &str, role: &str, password: &SecretString) -> PgConnectOptions { self.options.clone().database(database).username(role).password(password.expose_secret()) }

    async fn accepts(&self, role: &str, password: &SecretString) -> Result<bool, PostgresError> {
        let failed = query_error(role, &self.maintenance);
        match PgConnection::connect_with(&self.login_options(&self.maintenance, role, password)).await {
            Ok(connection) => connection.close().await.map(|()| true).map_err(failed),
            Err(source) => match login_error(&source) {
                Some(("28P01", _)) => Ok(false),
                Some(("42501", Some("CheckMyDatabase")) | ("53300", Some("InitializeSessionUserId" | "CheckMyDatabase"))) => Ok(true),
                _ => Err(failed(source)),
            },
        }
    }
}
