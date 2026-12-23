use itertools::Itertools;
use sqlx::{AssertSqlSafe, Connection, PgConnection};

use super::RoleNames;
use crate::connection::execute_formatted;
use crate::databases::SchemaState;
use crate::errors::PostgresError;
use crate::ownership::{Mark, role_mark};
use crate::server::Server;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchemaGrant<'schema> {
    pub schema: &'schema str,
    pub tables: &'schema [&'schema str],
    pub sequences: &'schema [&'schema str],
    pub routines: Option<&'schema [&'schema str]>,
}

impl SchemaGrant<'_> {
    pub async fn grant(&self, connection: &mut PgConnection, database: &str, role: &str) -> Result<(), sqlx::Error> { self.change(connection, database, role, "GRANT", "TO").await }

    pub async fn revoke(&self, connection: &mut PgConnection, database: &str, role: &str) -> Result<(), sqlx::Error> { self.change(connection, database, role, "REVOKE", "FROM").await }

    async fn change(&self, connection: &mut PgConnection, database: &str, role: &str, verb: &str, relation: &str) -> Result<(), sqlx::Error> {
        let statement = sqlx::query_scalar(
            "WITH objects(phrase) AS (
                 SELECT format('CONNECT ON DATABASE %I', $1::text)
                 UNION ALL SELECT format('USAGE ON SCHEMA %I', $3::text)
                 UNION ALL SELECT format('%s ON ALL TABLES IN SCHEMA %I', $4::text, $3::text) WHERE $4::text <> ''
                 UNION ALL SELECT format('%s ON ALL SEQUENCES IN SCHEMA %I', $5::text, $3::text) WHERE $5::text <> ''
                 UNION ALL SELECT format('EXECUTE ON ALL FUNCTIONS IN SCHEMA %I', $3::text) WHERE $6::text[] IS NULL
                 UNION ALL SELECT format('EXECUTE ON FUNCTION %I.%I', $3::text, routine) FROM unnest($6::text[]) routine
             )
             SELECT string_agg(format('%s %s %s %I', $7::text, phrase, $8::text, $2::text), '; ') FROM objects",
        )
        .bind(database)
        .bind(role)
        .bind(self.schema)
        .bind(self.tables.iter().format(", ").to_string())
        .bind(self.sequences.iter().format(", ").to_string())
        .bind(self.routines)
        .bind(verb)
        .bind(relation);
        execute_formatted(connection, statement).await
    }

    pub async fn holders(&self, connection: &mut PgConnection) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(include_str!("privilege_holders.sql")).bind(self.schema).bind(self.tables).bind(self.sequences).bind(self.routines).fetch_all(connection).await
    }

    pub async fn grantees(&self, connection: &mut PgConnection, owner: &str) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT DISTINCT r.rolname::text FROM pg_catalog.pg_namespace n CROSS JOIN LATERAL aclexplode(n.nspacl) a JOIN pg_catalog.pg_roles r ON r.oid = a.grantee
             WHERE n.nspname = $1 AND r.oid <> n.nspowner AND shobj_description(r.oid, 'pg_authid') = $2 ORDER BY 1",
        )
        .bind(self.schema)
        .bind(role_mark(owner))
        .fetch_all(connection)
        .await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    pub(crate) async fn pending_privileges(&self, connection: &mut PgConnection, database: &str, roles: &RoleNames, transferred_from: &[&str]) -> Result<Vec<(i32, String)>, sqlx::Error> {
        let managed = core::iter::once(&roles.owner).chain(&roles.additional).collect::<Vec<_>>();
        sqlx::query_as(include_str!("privileges.sql"))
            .bind(database)
            .bind(&roles.writer)
            .bind(&roles.reader)
            .bind(managed)
            .bind(role_mark(self.owner))
            .bind(transferred_from)
            .bind(self.reserved_schemas)
            .fetch_all(connection)
            .await
    }

    pub(crate) async fn reconcile_privileges(&self, connection: &mut PgConnection, database: &str, roles: &RoleNames, transferred_from: &[&str]) -> Result<(), sqlx::Error> {
        let mut remaining = self.pending_privileges(connection, database, roles, transferred_from).await?;
        for phase in 0..3 {
            let (selected, later) = remaining.into_iter().partition::<Vec<_>, _>(|(priority, _)| *priority == phase);
            remaining = later;
            if !selected.is_empty() {
                for (_, statement) in selected {
                    sqlx::raw_sql(AssertSqlSafe(statement)).execute(&mut *connection).await?;
                }
                remaining = self.pending_privileges(connection, database, roles, transferred_from).await?;
            }
        }
        let delegated = remaining.iter().filter(|(priority, _)| *priority == 3).cloned().collect::<Vec<_>>();
        for revoke in delegated {
            if remaining.contains(&revoke) {
                sqlx::raw_sql(AssertSqlSafe(revoke.1)).execute(&mut *connection).await?;
                remaining = self.pending_privileges(connection, database, roles, transferred_from).await?;
            }
        }
        for (_, statement) in remaining {
            sqlx::raw_sql(AssertSqlSafe(statement)).execute(&mut *connection).await?;
        }
        Ok(())
    }

    pub(crate) async fn grant_privileges(&self, connection: &mut PgConnection, database: &str, roles: &RoleNames, declared_schema: bool) -> Result<(), sqlx::Error> {
        let mut transaction = connection.begin().await?;
        super::assume(&mut transaction, &roles.iter().collect::<Vec<_>>()).await?;
        self.reconcile_privileges(&mut transaction, database, roles, &[]).await?;
        let mark = Mark::read(&mut transaction, database, self.owner).await?;
        let schema = mark.as_ref().and_then(|held| held.schema.clone()).or_else(|| declared_schema.then_some(SchemaState::Pending));
        let updated = Mark { schema, ..mark.clone().unwrap_or_else(|| Mark::new(self.owner)) };
        if mark.as_ref() != Some(&updated) {
            updated.write(&mut transaction, database).await?;
        }
        transaction.commit().await
    }

    pub async fn record_schema_digest(&self, database: &str, roles: &RoleNames, digest: &str) -> Result<(), PostgresError> {
        self.endpoints
            .with_session(database, async |connection| {
                let mut transaction = connection.begin().await?;
                self.reconcile_privileges(&mut transaction, database, roles, &[]).await?;
                let mark = Mark::read(&mut transaction, database, self.owner).await?.unwrap_or_else(|| Mark::new(self.owner));
                Mark { schema: Some(SchemaState::Applied(digest.to_owned())), ..mark }.write(&mut transaction, database).await?;
                Ok(transaction.commit().await?)
            })
            .await
    }
}
