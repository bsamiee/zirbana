use core::time::Duration;
use std::collections::BTreeSet;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Row};

use super::changes::Catalog;
use super::digest;
use crate::connection::{LOCK_TIMEOUT, execute_formatted};
use crate::errors::PostgresError;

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
    pub objects: &'sql str,
    pub indexes: &'sql str,
    pub routines: &'sql str,
    pub rows: &'sql str,
    pub private_functions: bool = false,
    pub identity_column: Option<(&'sql str, &'sql str, &'sql str)> = None,
    pub lock_timeout: Duration = LOCK_TIMEOUT,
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

pub async fn install(connection: &mut PgConnection, declared: &SchemaObjects<'_>) -> Result<bool, PostgresError> {
    let mut transaction = connection.begin().await?;
    declared.lock(&mut transaction).await?;
    let is_created = match declared.observed(&mut transaction).await? {
        None => declared.define(&mut transaction).await.map(|()| true)?,
        Some(Observed { is_current: true, .. }) => false,
        Some(_) => return Err(PostgresError::SchemaChanged { schema: declared.name.to_owned() }),
    };
    transaction.commit().await?;
    Ok(is_created)
}

pub async fn reconcile(connection: &mut PgConnection, declared: &SchemaObjects<'_>) -> Result<SchemaChange, PostgresError> {
    let mut transaction = connection.begin().await?;
    let change = declared.settle(&mut transaction).await?;
    transaction.commit().await?;
    Ok(change)
}

pub async fn reconcile_owned(connection: &mut PgConnection, owner: &str, declared: &SchemaObjects<'_>) -> Result<SchemaChange, PostgresError> {
    let mut transaction = connection.begin().await?;
    let (assume, restore): (String, String) = sqlx::query_as(
        "SELECT format('GRANT CONNECT, CREATE ON DATABASE %I TO %I; SET LOCAL ROLE %I', current_database(), $1::text, $1::text),
                format('SET LOCAL ROLE %I', current_user)",
    )
    .bind(owner)
    .fetch_one(&mut *transaction)
    .await?;
    execute(&mut transaction, &assume).await?;
    let change = declared.settle(&mut transaction).await?;
    execute(&mut transaction, &restore).await?;
    transaction.commit().await?;
    Ok(change)
}

impl SchemaObjects<'_> {
    async fn lock(&self, connection: &mut PgConnection) -> Result<(), sqlx::Error> {
        execute(connection, &format!("SET LOCAL search_path = pg_catalog, pg_temp; SET LOCAL check_function_bodies = off; SET LOCAL lock_timeout = {}", super::milliseconds(self.lock_timeout)))
            .await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))").bind(self.name).execute(connection).await.map(drop)
    }

    async fn settle(&self, connection: &mut PgConnection) -> Result<SchemaChange, PostgresError> {
        self.lock(connection).await?;
        let change = match self.observed(connection).await? {
            None => return self.define(connection).await.map(|()| SchemaChange::Created),
            Some(Observed { is_current: true, .. }) => SchemaChange::Unchanged,
            Some(Observed { receipt, live, .. }) => self.repair(connection, &receipt, live).await.map(|()| SchemaChange::Repaired)?,
        };
        execute(connection, self.rows).await?;
        Ok(change)
    }

    async fn catalog(&self, connection: &mut PgConnection) -> Result<Catalog, sqlx::Error> { Catalog::read(connection, &[], Some(self.name)).await.map(Catalog::offline) }

    async fn observed(&self, connection: &mut PgConnection) -> Result<Option<Observed>, PostgresError> {
        let recorded = sqlx::query_scalar::<_, Option<String>>("SELECT obj_description(oid, 'pg_namespace') FROM pg_catalog.pg_namespace WHERE nspname = $1").bind(self.name);
        let Some(recorded) = recorded.fetch_optional(&mut *connection).await? else { return Ok(None) };
        let live = self.catalog(connection).await?;
        let is_owned = self.identity_column.is_none_or(|(table, column, data_type)| live.columns(table).any(|held| held == (column, data_type)));
        let receipt = recorded.and_then(|text| PostgresError::decode::<Receipt>("comment", text.as_bytes()).ok()).filter(|receipt| is_owned && receipt.schema == self.name);
        let receipt = receipt.ok_or_else(|| PostgresError::UnmanagedSchema { schema: self.name.to_owned() })?;
        let live = live.installed(&receipt.objects).map_err(|foreign| PostgresError::refused(foreign, "exists in this schema and its owner did not install it"))?;
        let is_current = receipt.signature == self.signature(&live) && (!self.private_functions || self.exposed(connection).await?.is_none());
        Ok(Some(Observed { receipt, live, is_current }))
    }

    fn signature(&self, live: &Catalog) -> String { digest([self.objects, self.indexes, self.routines].map(str::to_owned).into_iter().chain(live.stated())) }

    async fn create(&self, connection: &mut PgConnection) -> Result<(), PostgresError> {
        execute_formatted(connection, sqlx::query_scalar("SELECT format('CREATE SCHEMA %I', $1::text)").bind(self.name)).await?;
        let objects = sqlx::query(AssertSqlSafe(self.objects)).fetch_all(&mut *connection).await?;
        let objects = objects.iter().map(|row| row.try_get::<String, _>("sql")).collect::<Result<Vec<_>, _>>()?;
        Ok(execute(connection, &[&objects.iter().join("\n;\n"), self.indexes, self.routines].join("\n;\n")).await?)
    }

    async fn define(&self, connection: &mut PgConnection) -> Result<(), PostgresError> {
        self.create(connection).await?;
        self.record(connection).await?;
        Ok(execute(connection, self.rows).await?)
    }

    async fn exposed(&self, connection: &mut PgConnection) -> Result<Option<String>, sqlx::Error> {
        let revoke = sqlx::query_scalar::<_, Option<String>>(
            "SELECT 'REVOKE EXECUTE ON FUNCTION ' || string_agg(p.oid::regprocedure::text, ', ') || ' FROM PUBLIC'
             FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
             WHERE n.nspname = $1 AND p.prokind = 'f' AND p.proowner = n.nspowner AND has_function_privilege('public', p.oid, 'EXECUTE')
               AND NOT EXISTS (SELECT FROM pg_catalog.pg_depend d WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e')",
        );
        revoke.bind(self.name).fetch_one(connection).await
    }

    async fn record(&self, connection: &mut PgConnection) -> Result<(), PostgresError> {
        if let Some(revoke) = self.exposed(connection).await?.filter(|_| self.private_functions) {
            execute(connection, &revoke).await?;
        }
        let live = self.catalog(connection).await?;
        let receipt = Receipt { schema: self.name.to_owned(), signature: self.signature(&live), objects: live.names().map(str::to_owned).collect() };
        let comment = sqlx::query_scalar("SELECT format('COMMENT ON SCHEMA %I IS %L', $1::text, $2::jsonb::text)").bind(self.name).bind(Json(receipt));
        Ok(execute_formatted(connection, comment).await?)
    }

    async fn repair(&self, connection: &mut PgConnection, receipt: &Receipt, live: Catalog) -> Result<(), PostgresError> {
        let mut scratch = connection.begin().await?;
        let set_aside = sqlx::query_scalar("SELECT format('ALTER SCHEMA %I RENAME TO %I', $1::text, left($1::text, 52) || '_' || pg_backend_pid())").bind(self.name);
        execute_formatted(&mut scratch, set_aside).await?;
        self.create(&mut scratch).await?;
        let wanted = self.catalog(&mut scratch).await?;
        scratch.rollback().await?;
        let replaced = |object: &str| PostgresError::refused(object, "cannot change to its declaration without being replaced");
        if let Some(foreign) = live.names().find(|name| !receipt.objects.contains(*name) && !wanted.names().contains(name)) {
            return Err(replaced(foreign));
        }
        let changes = live.changes(&wanted, self.name, &BTreeSet::new()).map_err(|failure| match failure {
            PostgresError::Hazards { hazards, .. } => replaced(&hazards.first().path),
            other => other,
        })?;
        execute(connection, &changes.together.join(";\n")).await?;
        self.record(connection).await?;
        let repaired = self.catalog(connection).await?.installed(&wanted.names().map(str::to_owned).collect()).map_err(|foreign| replaced(&foreign))?;
        repaired.stated().eq(wanted.stated()).ok_or_else(|| replaced(self.name))
    }
}

async fn execute(connection: &mut PgConnection, statement: &str) -> Result<(), sqlx::Error> { sqlx::raw_sql(AssertSqlSafe(statement)).execute(connection).await.map(drop) }
