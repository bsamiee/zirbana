use sqlx::postgres::PgArguments;
use sqlx::query::QueryScalar;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Postgres};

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
    pub async fn grant(&self, connection: &mut PgConnection, database: &str, role: &str) -> Result<(), sqlx::Error> { self.change(connection, Some(database), role, "GRANT", "TO").await }

    pub async fn revoke(&self, connection: &mut PgConnection, database: &str, role: &str) -> Result<(), sqlx::Error> { self.change(connection, Some(database), role, "REVOKE", "FROM").await }

    pub async fn revoke_in_schema(&self, connection: &mut PgConnection, role: &str) -> Result<(), sqlx::Error> { self.change(connection, None, role, "REVOKE", "FROM").await }

    async fn change(&self, connection: &mut PgConnection, database: Option<&str>, role: &str, verb: &str, relation: &str) -> Result<(), sqlx::Error> {
        let statement = sqlx::query_scalar(
            "WITH objects(phrase) AS (
                 SELECT format('CONNECT ON DATABASE %I', $1::text) WHERE $1::text IS NOT NULL
                 UNION ALL SELECT format('USAGE ON SCHEMA %I', $3::text)
                 UNION ALL SELECT format('%s ON ALL TABLES IN SCHEMA %I', string_agg(format('%I', lower(privilege)), ', '), $3::text)
                     FROM unnest($4::text[]) privilege HAVING count(*) > 0
                 UNION ALL SELECT format('%s ON ALL SEQUENCES IN SCHEMA %I', string_agg(format('%I', lower(privilege)), ', '), $3::text)
                     FROM unnest($5::text[]) privilege HAVING count(*) > 0
                 UNION ALL SELECT format('EXECUTE ON ALL ROUTINES IN SCHEMA %I', $3::text) WHERE $6::text[] IS NULL
                 UNION ALL SELECT 'EXECUTE ON ROUTINE ' || coalesce((pg_identify_object('pg_proc'::regclass, p.oid, 0)).identity, format('%I.%I', $3::text, routine.name))
                     FROM unnest($6::text[]) routine(name) LEFT JOIN pg_namespace n ON n.nspname = $3::text
                     LEFT JOIN pg_proc p ON p.proname = routine.name AND p.pronamespace = n.oid
                     WHERE p.oid IS NOT NULL OR $7::text = 'GRANT'
             )
             SELECT string_agg(format('%s %s %s %I', $7::text, phrase, $8::text, $2::text), '; ') FROM objects",
        )
        .bind(database)
        .bind(role)
        .bind(self.schema)
        .bind(self.tables)
        .bind(self.sequences)
        .bind(self.routines)
        .bind(verb)
        .bind(relation);
        execute_formatted(connection, statement).await
    }

    pub async fn holders(&self, connection: &mut PgConnection) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(include_str!("privilege_holders.sql")).bind(self.schema).bind(self.tables).bind(self.sequences).bind(self.routines).fetch_all(connection).await
    }

    pub async fn has_excess_object_privileges(&self, connection: &mut PgConnection, role: &str) -> Result<bool, sqlx::Error> {
        self.excess_object_privileges(role).fetch_optional(connection).await.map(|statements| statements.is_some())
    }

    pub async fn revoke_excess_object_privileges(&self, connection: &mut PgConnection, role: &str) -> Result<(), sqlx::Error> {
        execute_formatted(connection, self.excess_object_privileges(role)).await
    }

    fn excess_object_privileges(&self, role: &str) -> QueryScalar<'_, Postgres, String, PgArguments> {
        sqlx::query_scalar(
            "WITH objects AS (
                 SELECT 'pg_class'::regclass AS catalog, c.oid, c.relowner AS owner, c.relacl AS acl,
                        CASE WHEN c.relkind = 'S' THEN 'SEQUENCE' ELSE 'TABLE' END AS kind,
                        CASE WHEN c.relkind = 'S' THEN $4::text[] ELSE $3::text[] END AS wanted
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S')
                 UNION ALL
                 SELECT 'pg_proc'::regclass, p.oid, p.proowner, p.proacl, 'ROUTINE',
                        CASE WHEN $5::text[] IS NULL OR p.proname = ANY($5::text[]) THEN ARRAY['EXECUTE'] ELSE ARRAY[]::text[] END
                 FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = $1
             )
             SELECT string_agg(format('REVOKE %s ON %s %s FROM %I GRANTED BY %I',
                                      a.privilege_type, o.kind, (pg_identify_object(o.catalog, o.oid, 0)).identity,
                                      r.rolname, pg_get_userbyid(a.grantor)), '; ')
             FROM objects o CROSS JOIN LATERAL aclexplode(o.acl) a JOIN pg_roles r ON r.oid = a.grantee
             WHERE r.rolname = $2 AND a.grantee <> o.owner AND a.privilege_type <> ALL(o.wanted)
             HAVING count(*) > 0",
        )
        .bind(self.schema)
        .bind(role.to_owned())
        .bind(self.tables)
        .bind(self.sequences)
        .bind(self.routines)
    }

    pub async fn grantees(&self, connection: &mut PgConnection, owner: &str) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT DISTINCT r.rolname::text FROM pg_catalog.pg_namespace n CROSS JOIN LATERAL aclexplode(n.nspacl) a JOIN pg_catalog.pg_roles r ON r.oid = a.grantee
             WHERE n.nspname = $1 AND a.privilege_type = 'USAGE' AND r.oid <> n.nspowner AND shobj_description(r.oid, 'pg_authid') = $2 ORDER BY 1",
        )
        .bind(self.schema)
        .bind(role_mark(owner))
        .fetch_all(connection)
        .await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    pub(crate) async fn pending_privileges(&self, connection: &mut PgConnection, roles: &RoleNames, transferred_from: &[&str]) -> Result<Vec<String>, sqlx::Error> {
        let managed = core::iter::once(&roles.owner).chain(&roles.additional).collect::<Vec<_>>();
        sqlx::query_scalar(include_str!("privileges.sql"))
            .bind(&roles.writer)
            .bind(&roles.reader)
            .bind(managed)
            .bind(role_mark(self.owner))
            .bind(transferred_from)
            .bind(self.reserved_schemas)
            .fetch_all(connection)
            .await
    }

    pub(crate) async fn reconcile_privileges(&self, connection: &mut PgConnection, roles: &RoleNames, transferred_from: &[&str]) -> Result<(), sqlx::Error> {
        let mut applied = Vec::new();
        loop {
            let pending = self.pending_privileges(connection, roles, transferred_from).await?;
            if pending.is_empty() {
                break Ok(());
            }
            (pending != applied).ok_or_else(|| sqlx::Error::protocol(format!("PostgreSQL accepted `{}` without effect", pending.join("; "))))?;
            sqlx::raw_sql(AssertSqlSafe(pending.join("; "))).execute(&mut *connection).await?;
            applied = pending;
        }
    }

    pub(crate) async fn grant_privileges(&self, connection: &mut PgConnection, database: &str, roles: &RoleNames, declared_schema: bool) -> Result<(), sqlx::Error> {
        let mut transaction = connection.begin().await?;
        super::assume(&mut transaction, &roles.iter().collect::<Vec<_>>()).await?;
        self.reconcile_privileges(&mut transaction, roles, &[]).await?;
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
                self.reconcile_privileges(&mut transaction, roles, &[]).await?;
                let mark = Mark::read(&mut transaction, database, self.owner).await?.unwrap_or_else(|| Mark::new(self.owner));
                Mark { schema: Some(SchemaState::Applied(digest.to_owned())), ..mark }.write(&mut transaction, database).await?;
                Ok(transaction.commit().await?)
            })
            .await
    }
}
