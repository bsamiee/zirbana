use core::time::Duration;
use std::collections::BTreeSet;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgArguments;
use sqlx::query::QueryScalar;
use sqlx::{Connection, PgConnection, Postgres};

use super::changes::Catalog;
use super::digest;
use crate::connection::{execute, execute_formatted, identifier, literal, milliseconds};
use crate::errors::PostgresError;
use crate::hazards::HazardKind;
use crate::installation::LOCK_TIMEOUT;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaChange {
    Created,
    Unchanged,
    Repaired,
}

#[derive(Debug, Clone, Copy)]
pub struct SchemaObjects<'sql> {
    pub name: &'sql str,
    pub declaration: &'sql str,
    pub rows: &'sql str,
    pub private_functions: bool = false,
    pub identity_column: Option<IdentityColumn<'sql>> = None,
    pub lock_timeout: Duration = LOCK_TIMEOUT,
}

#[derive(Debug, Clone, Copy)]
pub struct IdentityColumn<'sql> {
    pub table: &'sql str,
    pub name: &'sql str,
    pub data_type: &'sql str,
}

#[derive(Deserialize, Serialize)]
struct Receipt {
    schema: String,
    signature: String,
    objects: BTreeSet<String>,
}

struct Observed {
    receipt: Receipt,
    live: Catalog,
    is_current: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn is_current(connection: &mut PgConnection, declared: &SchemaObjects<'_>) -> Result<Option<bool>, PostgresError> {
    let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY").await?;
    let observed = declared.observed(&mut transaction).await?;
    transaction.commit().await?;
    Ok(observed.map(|observed| observed.is_current))
}

pub async fn install(connection: &mut PgConnection, declared: &SchemaObjects<'_>) -> Result<bool, PostgresError> { Ok(declared.settle(connection, None, false).await? == SchemaChange::Created) }

pub async fn reconcile(connection: &mut PgConnection, declared: &SchemaObjects<'_>) -> Result<SchemaChange, PostgresError> { declared.settle(connection, None, true).await }

pub async fn reconcile_owned(connection: &mut PgConnection, owner: &str, declared: &SchemaObjects<'_>) -> Result<SchemaChange, PostgresError> { declared.settle(connection, Some(owner), true).await }

impl SchemaObjects<'_> {
    async fn settle(&self, connection: &mut PgConnection, owner: Option<&str>, repairs: bool) -> Result<SchemaChange, PostgresError> {
        let mut transaction = connection.begin().await?;
        let former = self.enter(&mut transaction, owner).await?;
        let change = match self.observed(&mut transaction).await? {
            None => {
                self.create(&mut transaction).await?;
                execute_formatted(&mut transaction, self.exposed()).await?;
                let created = self.catalog(&mut transaction).await?;
                self.record(&mut transaction, &created).await.map(|()| SchemaChange::Created)?
            }
            Some(Observed { is_current: true, .. }) => SchemaChange::Unchanged,
            Some(Observed { receipt, live, .. }) if repairs => self.repair(&mut transaction, &receipt, &live).await.map(|()| SchemaChange::Repaired)?,
            Some(_) => return Err(PostgresError::SchemaChanged { schema: self.name.to_owned() }),
        };
        let rows = if repairs || change == SchemaChange::Created { self.rows } else { "" };
        execute(&mut transaction, format!("{rows};\n{former}")).await?;
        transaction.commit().await?;
        Ok(change)
    }

    async fn enter(&self, connection: &mut PgConnection, owner: Option<&str>) -> Result<String, sqlx::Error> {
        let entering = sqlx::query_as::<_, (String, String, String, String)>(
            "SELECT format('SELECT set_config(''role'', %L, true), set_config(''search_path'', %L, true), set_config(''check_function_bodies'', %L, true), set_config(''lock_timeout'', %L, true)',
                           current_setting('role'), current_setting('search_path'), current_setting('check_function_bodies'), current_setting('lock_timeout')),
                    set_config('search_path', 'pg_catalog, pg_temp', true), set_config('check_function_bodies', 'off', true), set_config('lock_timeout', $1, true)",
        );
        let (former, ..) = entering.bind(milliseconds(self.lock_timeout).to_string()).fetch_one(&mut *connection).await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))").bind(self.name).execute(&mut *connection).await?;
        if let Some(owner) = owner {
            let granting = sqlx::query_scalar(
                "SELECT format('GRANT CONNECT, CREATE ON DATABASE %I TO %I', current_database(), $1)
                 WHERE NOT (has_database_privilege($1::name, current_database(), 'CONNECT') AND has_database_privilege($1::name, current_database(), 'CREATE'))",
            );
            execute_formatted(connection, granting.bind(owner)).await?;
            execute(connection, format!("SET LOCAL ROLE {}", identifier(owner))).await?;
        }
        Ok(former)
    }

    async fn catalog(&self, connection: &mut PgConnection) -> Result<Catalog, sqlx::Error> { Catalog::read(connection, &[], Some(self.name)).await.map(Catalog::offline) }

    async fn observed(&self, connection: &mut PgConnection) -> Result<Option<Observed>, PostgresError> {
        let recorded = sqlx::query_scalar::<_, Option<String>>("SELECT obj_description(oid, 'pg_namespace') FROM pg_catalog.pg_namespace WHERE nspname = $1").bind(self.name);
        let Some(recorded) = recorded.fetch_optional(&mut *connection).await? else { return Ok(None) };
        let live = self.catalog(connection).await?;
        let is_owned = self.identity_column.is_none_or(|IdentityColumn { table, name, data_type }| live.columns(table).any(|held| held == (name, data_type)));
        let receipt = recorded.and_then(|text| PostgresError::decode::<Receipt>("comment", text.as_bytes()).ok()).filter(|receipt| is_owned && receipt.schema == self.name);
        let receipt = receipt.ok_or_else(|| PostgresError::UnmanagedSchema { schema: self.name.to_owned() })?;
        let live = live.installed(&receipt.objects).map_err(Self::foreign)?;
        let is_current = receipt.signature == self.signature(&live) && self.exposed().fetch_optional(connection).await?.is_none();
        Ok(Some(Observed { receipt, live, is_current }))
    }

    fn signature(&self, held: &Catalog) -> String { digest(core::iter::once(self.declaration.to_owned()).chain(held.stated())) }

    fn exposed(&self) -> QueryScalar<'_, Postgres, String, PgArguments> {
        let revoking = sqlx::query_scalar(
            "SELECT 'REVOKE EXECUTE ON ROUTINE ' || string_agg(p.oid::regprocedure::text, ', ') || ' FROM PUBLIC'
             FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
             WHERE $2 AND n.nspname = $1 AND p.prokind <> 'a' AND p.proowner = n.nspowner AND has_function_privilege('public', p.oid, 'EXECUTE')
               AND NOT EXISTS (SELECT FROM pg_catalog.pg_depend d WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e') HAVING count(*) > 0",
        );
        revoking.bind(self.name).bind(self.private_functions)
    }

    async fn create(&self, connection: &mut PgConnection) -> Result<(), sqlx::Error> { execute(connection, format!("CREATE SCHEMA {};\n{}", identifier(self.name), self.declaration)).await }

    async fn record(&self, connection: &mut PgConnection, held: &Catalog) -> Result<(), sqlx::Error> {
        let receipt = Receipt { schema: self.name.to_owned(), signature: self.signature(held), objects: held.names().map(str::to_owned).collect() };
        let receipt = serde_json::to_string(&receipt).map_err(|source| sqlx::Error::Encode(source.into()))?;
        execute(connection, format!("COMMENT ON SCHEMA {} IS {}", identifier(self.name), literal(&receipt))).await
    }

    async fn repair(&self, connection: &mut PgConnection, receipt: &Receipt, live: &Catalog) -> Result<(), PostgresError> {
        let mut scratch = connection.begin().await?;
        execute(&mut scratch, format!("ALTER SCHEMA {} RENAME TO {}", identifier(self.name), identifier(&format!("former {:.16}", digest([self.name]))))).await?;
        self.create(&mut scratch).await?;
        let wanted = self.catalog(&mut scratch).await?;
        scratch.rollback().await?;
        let declared = wanted.names().map(str::to_owned).collect::<BTreeSet<_>>();
        live.added([&receipt.objects, &declared]).map_or(Ok(()), |added| Err(Self::foreign(added)))?;
        let changes = live.changes(&wanted, self.name, &BTreeSet::from([HazardKind::ExposeRows])).map_err(|failure| match failure {
            PostgresError::Hazards { hazards, .. } => Self::replaced(&hazards.first().path),
            other => other,
        })?;
        execute(connection, changes.statements().join(";\n")).await?;
        execute_formatted(connection, self.exposed()).await?;
        let repaired = self.catalog(connection).await?.installed(&declared).map_err(Self::replaced)?;
        let [held, stated] = [&repaired, &wanted].map(|catalog| catalog.stated().collect::<BTreeSet<_>>());
        let differing = held.symmetric_difference(&stated).next().and_then(|object| object.split('\0').next());
        differing.map_or(Ok(()), |object| Err(Self::replaced(object)))?;
        Ok(self.record(connection, &wanted).await?)
    }

    fn foreign(object: impl core::fmt::Display) -> PostgresError { PostgresError::refused(object, "exists in this schema and its owner did not install it") }

    fn replaced(object: impl core::fmt::Display) -> PostgresError { PostgresError::refused(object, "cannot change to its declaration without being replaced") }
}
