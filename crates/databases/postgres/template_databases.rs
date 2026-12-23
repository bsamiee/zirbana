use core::iter;
use std::collections::BTreeMap;
use std::path::PathBuf;

use futures::future::OptionFuture;
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::PgAdvisoryLock;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Postgres};
use validated::Validated;

use crate::connection::{ADMINISTRATOR, execute_formatted, query_error};
use crate::database_settings;
use crate::errors::PostgresError;
use crate::ownership::set_settings_pending;
use crate::roles::RoleNames;
use crate::roles::privileges::{self, PrivilegeScope};
use crate::schema::definition::digest;
use crate::server::Server;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateState {
    Absent,
    Incomplete,
    Ready,
}

#[derive(Debug, Clone, Copy)]
pub struct CloneSpec<'spec> {
    pub database: &'spec str,
    pub roles: &'spec RoleNames,
    pub writer_password: &'spec SecretString,
    pub reader_password: &'spec SecretString,
    pub template: &'spec str,
    pub template_roles: &'spec RoleNames,
    pub settings: &'spec BTreeMap<String, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn template_name(request: &[u8], files: Option<&BTreeMap<PathBuf, Vec<u8>>>) -> String {
    let pieces = files.into_iter().flatten().flat_map(|(path, bytes)| [path.as_os_str().as_encoded_bytes(), bytes.as_slice()]);
    format!("t_{:.16}", digest(iter::chain([request], pieces)))
}

// --- [TEMPLATES]

impl Server<'_> {
    pub async fn template_state(&self, database: &str) -> Result<TemplateState, PostgresError> {
        let marked = self
            .endpoints
            .with_session(ADMINISTRATOR, async |connection| {
                sqlx::query_scalar::<_, bool>("SELECT datistemplate FROM pg_database WHERE datname = $1")
                    .bind(database)
                    .fetch_optional(connection)
                    .await
                    .map_err(query_error(ADMINISTRATOR, ADMINISTRATOR))
            })
            .await?;
        Ok(match marked {
            None => TemplateState::Absent,
            Some(false) => TemplateState::Incomplete,
            Some(true) => TemplateState::Ready,
        })
    }

    pub async fn mark_template(&self, database: &str) -> Result<(), PostgresError> {
        self.endpoints
            .with_session(ADMINISTRATOR, async |connection| {
                let statement = sqlx::query_scalar("SELECT format('ALTER DATABASE %I IS_TEMPLATE true ALLOW_CONNECTIONS false', $1::text)").bind(database);
                execute_formatted(connection, statement).await.map_err(query_error(ADMINISTRATOR, ADMINISTRATOR))
            })
            .await
    }

    pub async fn drop_incomplete_template(&self, database: &str) -> Result<(), PostgresError> { self.drop_database(database, None).await }

    pub async fn next_clone_number(&self) -> Result<i64, PostgresError> {
        let failed = query_error(ADMINISTRATOR, ADMINISTRATOR);
        self.endpoints
            .with_session(ADMINISTRATOR, async |connection| {
                let next = async |session: &mut PgConnection| sqlx::query_scalar::<_, i64>("SELECT pg_catalog.nextval('public.fixtures')").fetch_one(session).await;
                match next(connection).await {
                    Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("42P01") => {
                        let mut guard = PgAdvisoryLock::new("public.fixtures").acquire(&mut *connection).await.map_err(&failed)?;
                        sqlx::raw_sql("CREATE SEQUENCE IF NOT EXISTS public.fixtures").execute(guard.as_mut()).await.map_err(&failed)?;
                        let released = guard.release_now().await.map_err(&failed)?;
                        next(released).await.map_err(&failed)
                    }
                    outcome => outcome.map_err(&failed),
                }
            })
            .await
    }

    pub async fn clone_database(&self, spec: CloneSpec<'_>) -> Result<(), NEVec<PostgresError>> {
        let CloneSpec { database, roles, writer_password, reader_password, template, .. } = spec;
        let format = |statement: &'static str| sqlx::query_scalar::<Postgres, String>(statement);
        let failed = query_error(ADMINISTRATOR, ADMINISTRATOR);
        let mut connection = self.endpoints.connect(ADMINISTRATOR).await?;
        let mut transaction = connection.begin().await.map_err(&failed)?;
        let logins = format("SELECT pg_catalog.format('CREATE ROLE %I LOGIN PASSWORD %L; CREATE ROLE %I LOGIN PASSWORD %L', $1::text, $2::text, $3::text, $4::text)")
            .bind(&roles.writer)
            .bind(writer_password.expose_secret())
            .bind(&roles.reader)
            .bind(reader_password.expose_secret());
        execute_formatted(&mut transaction, logins).await.map_err(&failed)?;
        match transaction.commit().await {
            Ok(()) => (),
            Err(error @ sqlx::Error::Database(_)) => return Err(NEVec::new(failed(error))),
            Err(error) => {
                drop(connection);
                let cleared = self.endpoints.with_session(ADMINISTRATOR, async |session| drop_roles(session, roles).await).await;
                return Validated::<(), PostgresError>::fail(failed(error)).map2(Validated::from(cleared), |(), ()| ()).ok();
            }
        }
        let create = format("SELECT pg_catalog.format('CREATE DATABASE %I OWNER %I TEMPLATE %I STRATEGY WAL_LOG', $1::text, $2::text, $3::text)").bind(database).bind(&roles.writer).bind(template);
        let created = execute_formatted(&mut connection, create).await.map_err(&failed);
        let closed = connection.close().await.map_err(failed);
        let exists = created.is_ok();
        let changed = match created {
            Ok(()) => self.initialize_clone(spec).await,
            Err(failure) => Err(failure),
        };
        match Validated::from(changed).map2(Validated::from(closed), |(), ()| ()).ok() {
            Ok(()) => Ok(()),
            Err(failures) => {
                let cleared = if exists { self.drop_clone(database, roles).await } else { self.drop_uncertain_clone(database, roles).await };
                Validated::<(), PostgresError>::Fail(failures).map2(Validated::from(cleared), |(), ()| ()).ok()
            }
        }
    }

    pub async fn drop_clone(&self, database: &str, roles: &RoleNames) -> Result<(), PostgresError> { self.drop_database(database, Some(roles)).await }

    async fn initialize_clone(&self, CloneSpec { database, roles, template_roles, settings, .. }: CloneSpec<'_>) -> Result<(), PostgresError> {
        let failed = query_error(ADMINISTRATOR, database);
        let transferred = template_roles.iter().collect::<Vec<_>>();
        self.endpoints
            .with_session(database, async |connection| {
                let mut transaction = connection.begin().await.map_err(&failed)?;
                privileges::reconcile(&mut transaction, database, roles, PrivilegeScope { transferred_from: &transferred, ..self.privilege_scope() }).await.map_err(&failed)?;
                transaction.commit().await.map_err(&failed)?;
                let runtime = roles.runtime().map(str::to_owned);
                if !settings.is_empty() && database_settings::apply(connection, database, &runtime, self.owner, settings).await? {
                    set_settings_pending(connection, database, self.owner, false).await.map_err(&failed)?;
                }
                Ok(())
            })
            .await
    }

    async fn drop_uncertain_clone(&self, database: &str, roles: &RoleNames) -> Result<(), PostgresError> {
        let failed = query_error(ADMINISTRATOR, ADMINISTRATOR);
        self.endpoints
            .with_session(ADMINISTRATOR, async |connection| {
                let found = sqlx::query_scalar::<_, String>(
                    "SELECT pg_catalog.format('DROP DATABASE %I WITH (FORCE)', d.datname)
                     FROM pg_catalog.pg_database d JOIN pg_catalog.pg_roles r ON r.oid = d.datdba
                     WHERE d.datname = $1 AND r.rolname = $2",
                )
                .bind(database)
                .bind(&roles.writer)
                .fetch_optional(&mut *connection)
                .await
                .map_err(&failed)?;
                OptionFuture::from(found.map(|sql| sqlx::raw_sql(AssertSqlSafe(sql)).execute(&mut *connection))).await.transpose().map_err(&failed)?;
                drop_roles(connection, roles).await
            })
            .await
    }

    async fn drop_database(&self, database: &str, roles: Option<&RoleNames>) -> Result<(), PostgresError> {
        self.endpoints
            .with_session(ADMINISTRATOR, async |connection| {
                let statement = sqlx::query_scalar("SELECT format('DROP DATABASE IF EXISTS %I WITH (FORCE)', $1::text)").bind(database);
                execute_formatted(connection, statement).await.map_err(query_error(ADMINISTRATOR, ADMINISTRATOR))?;
                match roles {
                    Some(roles) => drop_roles(connection, roles).await,
                    None => Ok(()),
                }
            })
            .await
    }
}

async fn drop_roles(connection: &mut PgConnection, roles: &RoleNames) -> Result<(), PostgresError> {
    let statement = sqlx::query_scalar("SELECT format('DROP ROLE IF EXISTS %I, %I', $1::text, $2::text)").bind(&roles.writer).bind(&roles.reader);
    execute_formatted(connection, statement).await.map_err(query_error(ADMINISTRATOR, ADMINISTRATOR))
}
