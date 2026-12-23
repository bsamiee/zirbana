use core::iter;
use std::collections::BTreeMap;
use std::path::PathBuf;

use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgAdvisoryLock, PgArguments};
use sqlx::query::QueryScalar;
use sqlx::{Connection, PgConnection, Postgres};
use validated::Validated;

use crate::connection::execute_formatted;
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
        let marked = self.endpoints.with_session(self.endpoints.database, async |connection| {
            Ok(sqlx::query_scalar::<_, bool>("SELECT datistemplate FROM pg_database WHERE datname = $1").bind(database).fetch_optional(connection).await?)
        });
        Ok(match marked.await? {
            None => TemplateState::Absent,
            Some(false) => TemplateState::Incomplete,
            Some(true) => TemplateState::Ready,
        })
    }

    pub async fn mark_template(&self, database: &str) -> Result<(), PostgresError> {
        self.administer(sqlx::query_scalar("SELECT format('ALTER DATABASE %I IS_TEMPLATE true ALLOW_CONNECTIONS false', $1::text)").bind(database)).await
    }

    pub async fn drop_incomplete_template(&self, database: &str) -> Result<(), PostgresError> {
        self.administer(sqlx::query_scalar("SELECT format('DROP DATABASE IF EXISTS %I WITH (FORCE)', $1::text)").bind(database)).await
    }

    async fn administer(&self, statement: QueryScalar<'_, Postgres, String, PgArguments>) -> Result<(), PostgresError> {
        self.endpoints.with_session(self.endpoints.database, async |connection| Ok(execute_formatted(connection, statement).await?)).await
    }
}

// --- [CLONES]

impl Server<'_> {
    pub async fn next_clone_number(&self) -> Result<i64, PostgresError> {
        self.endpoints
            .with_session(self.endpoints.database, async |connection| {
                let next = async |session: &mut PgConnection| sqlx::query_scalar::<_, i64>("SELECT pg_catalog.nextval('public.fixtures')").fetch_one(session).await;
                match next(connection).await {
                    Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("42P01") => {
                        let mut guard = PgAdvisoryLock::new("public.fixtures").acquire(&mut *connection).await?;
                        sqlx::raw_sql("CREATE SEQUENCE IF NOT EXISTS public.fixtures").execute(guard.as_mut()).await?;
                        Ok(next(guard.release_now().await?).await?)
                    }
                    outcome => Ok(outcome?),
                }
            })
            .await
    }

    pub async fn clone_database(&self, spec: CloneSpec<'_>) -> Result<(), NEVec<PostgresError>> {
        let CloneSpec { database, roles, writer_password, reader_password, template, .. } = spec;
        let logins = sqlx::query_scalar("SELECT format('CREATE ROLE %I LOGIN PASSWORD %L; CREATE ROLE %I LOGIN PASSWORD %L', $1::text, $2::text, $3::text, $4::text)");
        let created = self.administer(logins.bind(&roles.writer).bind(writer_password.expose_secret()).bind(&roles.reader).bind(reader_password.expose_secret())).await;
        let refused = created.as_ref().err().and_then(PostgresError::query).is_some_and(|source| matches!(source, sqlx::Error::Database(_)));
        let cloned = async {
            created?;
            let copy = sqlx::query_scalar("SELECT format('CREATE DATABASE %I OWNER %I TEMPLATE %I STRATEGY WAL_LOG', $1::text, $2::text, $3::text)");
            self.administer(copy.bind(database).bind(&roles.writer).bind(template)).await?;
            self.initialize_clone(spec).await
        };
        match cloned.await {
            Err(failure) if !refused => Validated::<(), _>::fail(failure).map2(Validated::from(self.drop_clone(database, roles).await), |(), ()| ()).ok(),
            settled => settled.map_err(NEVec::new),
        }
    }

    async fn initialize_clone(&self, CloneSpec { database, roles, template_roles, settings, .. }: CloneSpec<'_>) -> Result<(), PostgresError> {
        let transferred = template_roles.iter().collect::<Vec<_>>();
        self.endpoints
            .with_session(database, async |connection| {
                let mut transaction = connection.begin().await?;
                privileges::reconcile(&mut transaction, database, roles, PrivilegeScope { transferred_from: &transferred, ..self.privilege_scope() }).await?;
                transaction.commit().await?;
                let runtime = roles.runtime().map(str::to_owned);
                if !settings.is_empty() && database_settings::apply(connection, database, &runtime, self.owner, settings).await? {
                    set_settings_pending(connection, database, self.owner, false).await?;
                }
                Ok(())
            })
            .await
    }

    pub async fn drop_clone(&self, database: &str, roles: &RoleNames) -> Result<(), PostgresError> {
        self.endpoints
            .with_session(self.endpoints.database, async |connection| {
                let owned = sqlx::query_scalar(
                    "SELECT format('DROP DATABASE %I WITH (FORCE)', d.datname) FROM pg_catalog.pg_database d JOIN pg_catalog.pg_roles r ON r.oid = d.datdba
                     WHERE d.datname = $1 AND r.rolname = $2",
                );
                execute_formatted(connection, owned.bind(database).bind(&roles.writer)).await?;
                let logins = sqlx::query_scalar("SELECT format('DROP ROLE IF EXISTS %I, %I', $1::text, $2::text)");
                Ok(execute_formatted(connection, logins.bind(&roles.writer).bind(&roles.reader)).await?)
            })
            .await
    }
}
