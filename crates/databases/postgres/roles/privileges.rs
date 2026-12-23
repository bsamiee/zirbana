use itertools::Itertools;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Postgres, Transaction};

use super::RoleNames;
use crate::connection::{ADMINISTRATOR, execute_formatted, query_error};
use crate::errors::PostgresError;
use crate::ownership::{Mark, RecordedSchema, role_mark};
use crate::server::Server;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Routines<'schema> {
    All,
    Named(&'schema [&'schema str]),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchemaGrant<'schema> {
    pub schema: &'schema str,
    pub tables: &'schema [&'schema str],
    pub sequences: &'schema [&'schema str],
    pub routines: Routines<'schema>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PrivilegeScope<'scope> {
    pub(crate) owner: &'scope str,
    pub(crate) reserved_schemas: &'scope [&'scope str],
    pub(crate) transferred_from: &'scope [&'scope str],
}

impl SchemaGrant<'_> {
    pub async fn grant(&self, connection: &mut PgConnection, database: &str, role: &str) -> Result<(), PostgresError> { self.change(connection, database, role, "GRANT", "TO").await }

    pub async fn revoke(&self, connection: &mut PgConnection, database: &str, role: &str) -> Result<(), PostgresError> { self.change(connection, database, role, "REVOKE", "FROM").await }

    async fn change(&self, connection: &mut PgConnection, database: &str, role: &str, verb: &str, relation: &str) -> Result<(), PostgresError> {
        let (all, routines): (bool, &[&str]) = match self.routines {
            Routines::All => (true, &[]),
            Routines::Named(names) => (false, names),
        };
        let statement = sqlx::query_scalar(
            "WITH objects(phrase) AS (
                 SELECT format('CONNECT ON DATABASE %I', $1::text)
                 UNION ALL SELECT format('USAGE ON SCHEMA %I', $3::text)
                 UNION ALL SELECT format('%s ON ALL TABLES IN SCHEMA %I', $4::text, $3::text) WHERE $4::text <> ''
                 UNION ALL SELECT format('%s ON ALL SEQUENCES IN SCHEMA %I', $5::text, $3::text) WHERE $5::text <> ''
                 UNION ALL SELECT format('EXECUTE ON ALL FUNCTIONS IN SCHEMA %I', $3::text) WHERE $6::bool
                 UNION ALL SELECT format('EXECUTE ON FUNCTION %I.%I', $3::text, routine) FROM unnest($7::text[]) routine
             )
             SELECT string_agg(format('%s %s %s %I', $8::text, phrase, $9::text, $2::text), '; ') FROM objects",
        )
        .bind(database)
        .bind(role)
        .bind(self.schema)
        .bind(self.tables.iter().format(", ").to_string())
        .bind(self.sequences.iter().format(", ").to_string())
        .bind(all)
        .bind(routines)
        .bind(verb)
        .bind(relation);
        execute_formatted(connection, statement).await.map_err(query_error(ADMINISTRATOR, database))
    }

    pub async fn holders(&self, connection: &mut PgConnection, database: &str) -> Result<Vec<String>, PostgresError> {
        let (all, routines): (bool, &[&str]) = match self.routines {
            Routines::All => (true, &[]),
            Routines::Named(names) => (false, names),
        };
        sqlx::query_scalar(include_str!("privilege_holders.sql"))
            .bind(self.schema)
            .bind(self.tables)
            .bind(self.sequences)
            .bind(all)
            .bind(routines)
            .fetch_all(connection)
            .await
            .map_err(query_error(ADMINISTRATOR, database))
    }

    pub async fn grantees(&self, connection: &mut PgConnection, database: &str, owner: &str) -> Result<Vec<String>, PostgresError> {
        sqlx::query_scalar(
            "SELECT DISTINCT r.rolname::text FROM pg_catalog.pg_namespace n CROSS JOIN LATERAL aclexplode(n.nspacl) a JOIN pg_catalog.pg_roles r ON r.oid = a.grantee
             WHERE n.nspname = $1 AND r.oid <> n.nspowner AND shobj_description(r.oid, 'pg_authid') = $2 ORDER BY 1",
        )
        .bind(self.schema)
        .bind(role_mark(owner))
        .fetch_all(connection)
        .await
        .map_err(query_error(ADMINISTRATOR, database))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn pending(connection: &mut PgConnection, database: &str, roles: &RoleNames, scope: PrivilegeScope<'_>) -> Result<Vec<(i32, String)>, sqlx::Error> {
    let managed = core::iter::once(&roles.owner).chain(&roles.additional).collect::<Vec<_>>();
    sqlx::query_as(include_str!("privileges.sql"))
        .bind(database)
        .bind(&roles.writer)
        .bind(&roles.reader)
        .bind(managed)
        .bind(role_mark(scope.owner))
        .bind(scope.transferred_from)
        .bind(scope.reserved_schemas)
        .fetch_all(connection)
        .await
}

pub(crate) async fn reconcile(transaction: &mut Transaction<'_, Postgres>, database: &str, roles: &RoleNames, scope: PrivilegeScope<'_>) -> Result<(), sqlx::Error> {
    let mut remaining = pending(transaction, database, roles, scope).await?;
    for phase in [0, 1, 2] {
        let (selected, later): (Vec<_>, Vec<_>) = remaining.into_iter().partition(|(priority, _)| *priority == phase);
        remaining = later;
        if !selected.is_empty() {
            for (_, statement) in selected {
                sqlx::raw_sql(AssertSqlSafe(statement)).execute(&mut **transaction).await?;
            }
            remaining = pending(transaction, database, roles, scope).await?;
        }
    }
    let delegated = remaining.iter().filter(|(priority, _)| *priority == 3).cloned().collect::<Vec<_>>();
    for revoke in delegated {
        if remaining.contains(&revoke) {
            sqlx::raw_sql(AssertSqlSafe(revoke.1)).execute(&mut **transaction).await?;
            remaining = pending(transaction, database, roles, scope).await?;
        }
    }
    for (_, statement) in remaining {
        sqlx::raw_sql(AssertSqlSafe(statement)).execute(&mut **transaction).await?;
    }
    Ok(())
}

impl Server<'_> {
    pub(crate) const fn privilege_scope(&self) -> PrivilegeScope<'_> { PrivilegeScope { owner: self.owner, reserved_schemas: self.reserved_schemas, transferred_from: &[] } }

    pub(crate) async fn grant_privileges(&self, connection: &mut PgConnection, database: &str, roles: &RoleNames, declared_schema: bool) -> Result<(), sqlx::Error> {
        let mut transaction = connection.begin().await?;
        reconcile(&mut transaction, database, roles, self.privilege_scope()).await?;
        let mark = Mark::read(&mut transaction, database, self.owner).await?;
        let schema = mark.as_ref().and_then(|held| held.schema.clone()).or_else(|| declared_schema.then_some(RecordedSchema::Pending));
        let updated = Mark { schema, ..mark.clone().unwrap_or_else(|| Mark::new(self.owner)) };
        if mark.as_ref() != Some(&updated) {
            updated.write(&mut transaction, database).await?;
        }
        transaction.commit().await
    }

    pub async fn record_schema_digest(&self, database: &str, roles: &RoleNames, digest: &str) -> Result<(), PostgresError> {
        let failed = query_error(ADMINISTRATOR, database);
        self.endpoints
            .with_session(database, async |connection| {
                let mut transaction = connection.begin().await.map_err(&failed)?;
                reconcile(&mut transaction, database, roles, self.privilege_scope()).await.map_err(&failed)?;
                let mark = Mark::read(&mut transaction, database, self.owner).await.map_err(&failed)?.unwrap_or_else(|| Mark::new(self.owner));
                Mark { schema: Some(RecordedSchema::Applied(digest.to_owned())), ..mark }.write(&mut transaction, database).await.map_err(&failed)?;
                transaction.commit().await.map_err(&failed)
            })
            .await
    }
}
