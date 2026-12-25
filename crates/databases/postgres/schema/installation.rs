use core::time::Duration;
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection};

use super::changes::{Catalog, HazardKind};
use super::digest;
use crate::connection::{LOCK_TIMEOUT, execute, identifier, literal, milliseconds};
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
    pub declaration: &'sql str,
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
    let (database, administrator) = sqlx::query_as::<_, (String, String)>("SELECT current_database()::text, current_user::text").fetch_one(&mut *transaction).await?;
    execute(&mut transaction, format!("GRANT CONNECT, CREATE ON DATABASE {} TO {1}; SET LOCAL ROLE {1}", identifier(&database), identifier(owner))).await?;
    let change = declared.settle(&mut transaction).await?;
    execute(&mut transaction, format!("SET LOCAL ROLE {}", identifier(&administrator))).await?;
    transaction.commit().await?;
    Ok(change)
}

impl SchemaObjects<'_> {
    async fn lock(&self, connection: &mut PgConnection) -> Result<(), sqlx::Error> {
        let settings = format!("SET LOCAL search_path = pg_catalog, pg_temp; SET LOCAL check_function_bodies = off; SET LOCAL lock_timeout = {}", milliseconds(self.lock_timeout));
        execute(connection, settings).await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))").bind(self.name).execute(connection).await.map(drop)
    }

    async fn settle(&self, connection: &mut PgConnection) -> Result<SchemaChange, PostgresError> {
        self.lock(connection).await?;
        let change = match self.observed(connection).await? {
            None => return self.define(connection).await.map(|()| SchemaChange::Created),
            Some(Observed { is_current: true, .. }) => SchemaChange::Unchanged,
            Some(Observed { receipt, live, .. }) => self.repair(connection, &receipt, live).await.map(|()| SchemaChange::Repaired)?,
        };
        execute(connection, self.rows.to_owned()).await?;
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
        let live = live.installed(&receipt.objects).map_err(Self::foreign)?;
        let is_current = receipt.signature == self.signature(&live) && (!self.private_functions || self.exposed(connection).await?.is_none());
        Ok(Some(Observed { receipt, live, is_current }))
    }

    fn signature(&self, live: &Catalog) -> String { digest(core::iter::once(self.declaration.to_owned()).chain(live.stated())) }

    async fn create(&self, connection: &mut PgConnection) -> Result<(), PostgresError> { Ok(execute(connection, format!("CREATE SCHEMA {};\n{}", identifier(self.name), self.declaration)).await?) }

    async fn define(&self, connection: &mut PgConnection) -> Result<(), PostgresError> {
        self.create(connection).await?;
        self.record(connection, None).await?;
        Ok(execute(connection, self.rows.to_owned()).await?)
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

    async fn record(&self, connection: &mut PgConnection, declared: Option<&BTreeSet<String>>) -> Result<Catalog, PostgresError> {
        if let Some(revoke) = self.exposed(connection).await?.filter(|_| self.private_functions) {
            execute(connection, revoke).await?;
        }
        let live = self.catalog(connection).await?;
        let live = match declared {
            Some(names) => live.installed(names).map_err(Self::replaced)?,
            None => live,
        };
        let receipt = Receipt { schema: self.name.to_owned(), signature: self.signature(&live), objects: live.names().map(str::to_owned).collect() };
        let receipt = serde_json::to_string(&receipt).map_err(|source| sqlx::Error::Encode(source.into()))?;
        execute(connection, format!("COMMENT ON SCHEMA {} IS {}", identifier(self.name), literal(&receipt))).await?;
        Ok(live)
    }

    fn foreign(object: impl core::fmt::Display) -> PostgresError { PostgresError::refused(object, "exists in this schema and its owner did not install it") }

    fn replaced(object: impl core::fmt::Display) -> PostgresError { PostgresError::refused(object, "cannot change to its declaration without being replaced") }

    async fn repair(&self, connection: &mut PgConnection, receipt: &Receipt, live: Catalog) -> Result<(), PostgresError> {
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
        execute(connection, [changes.before, changes.together].concat().join(";\n")).await?;
        let repaired = self.record(connection, Some(&declared)).await?;
        let [held, stated] = [&repaired, &wanted].map(|catalog| catalog.stated().collect::<BTreeSet<_>>());
        let differing = held.symmetric_difference(&stated).next().and_then(|object| object.split('\0').next());
        differing.map_or(Ok(()), |object| Err(Self::replaced(object)))
    }
}
