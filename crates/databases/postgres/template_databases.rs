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
use crate::roles::{RoleNames, assume};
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
        let CloneSpec { database, roles, writer_password, reader_password, template, template_roles, .. } = spec;
        let template_owner = self
            .endpoints
            .with_session(self.endpoints.database, async |connection| {
                Ok(sqlx::query_scalar::<_, String>("SELECT pg_get_userbyid(datdba)::text FROM pg_catalog.pg_database WHERE datname = $1").bind(template).fetch_optional(connection).await?)
            })
            .await?;
        let owner = match template_owner.as_deref() {
            Some(owner) if owner == template_roles.owner => roles.owner.as_str(),
            Some(owner) if owner == template_roles.writer => roles.writer.as_str(),
            Some(owner) => return Err(PostgresError::refused(format_args!("template `{template}`"), format_args!("has an unrecognized owner `{owner}`")).into()),
            None => return Err(PostgresError::refused(format_args!("template `{template}`"), "does not exist").into()),
        };
        let logins = sqlx::query_scalar(
            "SELECT format('CREATE ROLE %I LOGIN PASSWORD %L; CREATE ROLE %I LOGIN PASSWORD %L', $1::text, $2::text, $3::text, $4::text) ||
                    CASE WHEN $5::text = $1 THEN '' ELSE format('; CREATE ROLE %1$I NOLOGIN; COMMENT ON ROLE %1$I IS %2$L', $5::text, $6::text) END",
        );
        let created = self
            .administer(logins.bind(&roles.writer).bind(writer_password.expose_secret()).bind(&roles.reader).bind(reader_password.expose_secret()).bind(owner).bind(clone_mark(self.owner, database)))
            .await;
        let refused = created.as_ref().err().and_then(PostgresError::query).is_some_and(|source| matches!(source, sqlx::Error::Database(_)));
        let cloned = async {
            created?;
            self.endpoints
                .with_session(self.endpoints.database, async |connection| {
                    assume(connection, &[owner]).await?;
                    let copy = sqlx::query_scalar("SELECT format('CREATE DATABASE %I OWNER %I TEMPLATE %I STRATEGY WAL_LOG', $1::text, $2::text, $3::text)");
                    Ok(execute_formatted(connection, copy.bind(database).bind(owner).bind(template)).await?)
                })
                .await?;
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
                self.reconcile_privileges(&mut transaction, roles, &transferred).await?;
                database_settings::apply(&mut transaction, database, settings).await?;
                Ok(transaction.commit().await?)
            })
            .await
    }

    pub async fn drop_clone(&self, database: &str, roles: &RoleNames) -> Result<(), PostgresError> {
        self.endpoints
            .with_session(self.endpoints.database, async |connection| {
                let owner = sqlx::query_scalar::<_, String>(
                    "SELECT rolname::text FROM pg_catalog.pg_roles WHERE rolname = $1 AND shobj_description(oid, 'pg_authid') = $2",
                )
                .bind(&roles.owner)
                .bind(clone_mark(self.owner, database))
                .fetch_optional(&mut *connection)
                .await?;
                let owners = iter::once(roles.writer.as_str()).chain(owner.as_deref()).collect::<Vec<_>>();
                let drop_database = sqlx::query_scalar(
                    "SELECT format('DROP DATABASE %I WITH (FORCE)', d.datname) FROM pg_catalog.pg_database d JOIN pg_catalog.pg_roles r ON r.oid = d.datdba
                     WHERE d.datname = $1 AND r.rolname::text = ANY($2)",
                );
                execute_formatted(connection, drop_database.bind(database).bind(&owners)).await?;
                let logins = sqlx::query_scalar(
                    "SELECT format('DROP ROLE IF EXISTS %s', string_agg(format('%I', role), ', ')) FROM (SELECT DISTINCT unnest($1::text[]) AS role) AS roles",
                );
                let roles = owners.into_iter().chain([roles.reader.as_str()]).collect::<Vec<_>>();
                Ok(execute_formatted(connection, logins.bind(roles)).await?)
            })
            .await
    }
}

fn clone_mark(owner: &str, database: &str) -> String { serde_json::json!({ "owner": owner, "clone": database }).to_string() }
