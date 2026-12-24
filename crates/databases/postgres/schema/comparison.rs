use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, Connection, FromRow, PgConnection};

use super::definition::digest;
use crate::connection::{LOCK_TIMEOUT, execute_formatted};
use crate::errors::PostgresError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaChange {
    Created,
    Unchanged,
    Repaired,
}

struct Observed {
    is_current: bool,
    live: BTreeMap<Object, Definition>,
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
    pub reconcile_checks_on: &'sql [&'sql str] = &[],
    pub lock_timeout: Duration = LOCK_TIMEOUT,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, sqlx::Type, derive_more::Display)]
#[sqlx(type_name = "text", rename_all = "snake_case")]
#[display(rename_all = "lowercase")]
enum ObjectKind {
    Type,
    Table,
    Column,
    Default,
    Nullability,
    Check,
    Constraint,
    Index,
    #[sqlx(rename = "foreign key")]
    #[display("foreign key")]
    ForeignKey,
    Routine,
    Trigger,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, FromRow)]
struct Object {
    kind: ObjectKind,
    parent: String,
    name: String,
}

impl core::fmt::Display for Object {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{} {}", self.kind, self.parent)?;
        (!self.name.is_empty()).then(|| write!(f, ".{}", self.name)).transpose().map(drop)
    }
}

#[derive(Debug, FromRow)]
struct Definition {
    #[sqlx(rename = "definition")]
    text: String,
    added: Option<String>,
    removed: Option<String>,
    data_type: Option<String>,
}

#[derive(FromRow)]
struct Statement {
    kind: ObjectKind,
    name: String,
    sql: String,
}

#[derive(Deserialize, Serialize)]
struct Installation {
    schema: String,
    signature: String,
    functions: BTreeMap<String, BTreeSet<String>>,
}

impl SchemaObjects<'_> {
    async fn statements(&self, connection: &mut PgConnection) -> Result<Vec<Statement>, sqlx::Error> { sqlx::query_as(AssertSqlSafe(self.objects)).fetch_all(connection).await }

    fn signature(&self, live: &BTreeMap<Object, Definition>) -> String {
        let declared = [self.objects, self.indexes, self.routines].map(str::to_owned);
        let observed = live.iter().flat_map(|(Object { kind, parent, name }, held)| [kind.to_string(), parent.clone(), name.clone(), held.text.clone()]);
        digest(declared.into_iter().chain(observed))
    }

    async fn observed(&self, connection: &mut PgConnection, statements: &[Statement]) -> Result<Option<Observed>, PostgresError> {
        let recorded = sqlx::query_scalar::<_, Option<String>>("SELECT obj_description(oid, 'pg_namespace') FROM pg_namespace WHERE nspname = $1").bind(self.name);
        let Some(recorded) = recorded.fetch_optional(&mut *connection).await? else { return Ok(None) };
        let live = live_objects(connection, self.name, statements).await?;
        let owned = self.identity_column.is_none_or(|(table, column, data_type)| {
            live.iter().any(|(object, held)| object.kind == ObjectKind::Column && object.parent == table && object.name == column && held.data_type.as_deref() == Some(data_type))
        });
        let receipt = recorded.and_then(|text| PostgresError::decode::<Installation>("comment", text.as_bytes()).ok()).filter(|receipt| owned && receipt.schema == self.name);
        let receipt = receipt.ok_or_else(|| PostgresError::UnmanagedSchema { schema: self.name.to_owned() })?;
        let foreign = live
            .iter()
            .filter(|(object, _)| object.kind == ObjectKind::Routine)
            .find(|(object, held)| held.removed.is_none() || receipt.functions.get(&object.parent).is_none_or(|signatures| !signatures.contains(&object.name)));
        foreign.map_or(Ok(()), |(object, _)| Err(PostgresError::refused(object, "the schema owner did not install this function")))?;
        Ok(Some(Observed { is_current: receipt.signature == self.signature(&live), live }))
    }

    async fn lock(&self, connection: &mut PgConnection) -> Result<Vec<Statement>, sqlx::Error> {
        execute(connection, &format!("SET LOCAL search_path = pg_catalog, pg_temp; SET LOCAL lock_timeout = {}", super::milliseconds(self.lock_timeout))).await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))").bind(self.name).execute(&mut *connection).await?;
        self.statements(connection).await
    }

    async fn create(&self, connection: &mut PgConnection, statements: &[Statement]) -> Result<(), sqlx::Error> {
        execute_formatted(connection, sqlx::query_scalar("SELECT format('CREATE SCHEMA %I', $1::text)").bind(self.name)).await?;
        let objects = statements.iter().map(|statement| statement.sql.as_str()).join("\n;\n");
        for text in [objects.as_str(), self.indexes] {
            execute(connection, text).await?;
        }
        self.define_functions(connection).await
    }

    async fn define(&self, connection: &mut PgConnection, statements: &[Statement]) -> Result<(), PostgresError> {
        self.create(connection, statements).await?;
        let created = live_objects(connection, self.name, statements).await?;
        self.record(connection, &created).await?;
        Ok(execute(connection, self.rows).await?)
    }

    async fn define_functions(&self, connection: &mut PgConnection) -> Result<(), sqlx::Error> {
        execute(connection, self.routines).await?;
        if self.private_functions {
            let revoke = sqlx::query_scalar(
                "SELECT format('REVOKE EXECUTE ON FUNCTION %s FROM PUBLIC', string_agg(p.oid::regprocedure::text, ', '))
                 FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
                 WHERE n.nspname = $1 AND p.prokind = 'f' AND p.proowner = n.nspowner
                   AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e')
                 HAVING count(*) > 0",
            )
            .bind(self.name);
            execute_formatted(connection, revoke).await?;
        }
        Ok(())
    }

    async fn record(&self, connection: &mut PgConnection, live: &BTreeMap<Object, Definition>) -> Result<(), sqlx::Error> {
        let mut functions = BTreeMap::<String, BTreeSet<String>>::new();
        for object in live.keys().filter(|object| object.kind == ObjectKind::Routine) {
            functions.entry(object.parent.clone()).or_default().insert(object.name.clone());
        }
        let installation = Installation { schema: self.name.to_owned(), signature: self.signature(live), functions };
        let comment = sqlx::query_scalar("SELECT format('COMMENT ON SCHEMA %I IS %L', $1::text, $2::jsonb::text)").bind(self.name).bind(Json(installation));
        execute_formatted(connection, comment).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn is_current(connection: &mut PgConnection, declared: &SchemaObjects<'_>) -> Result<Option<bool>, PostgresError> {
    let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY; SET LOCAL search_path = pg_catalog, pg_temp").await?;
    let statements = declared.statements(&mut transaction).await?;
    let observed = declared.observed(&mut transaction, &statements).await?;
    transaction.commit().await?;
    Ok(observed.map(|observed| observed.is_current))
}

pub async fn install(connection: &mut PgConnection, declared: &SchemaObjects<'_>) -> Result<bool, PostgresError> {
    let mut transaction = connection.begin().await?;
    let statements = declared.lock(&mut transaction).await?;
    let is_created = match declared.observed(&mut transaction, &statements).await? {
        None => declared.define(&mut transaction, &statements).await.map(|()| true)?,
        Some(Observed { is_current: true, .. }) => false,
        Some(_) => return Err(PostgresError::SchemaChanged { schema: declared.name.to_owned() }),
    };
    transaction.commit().await?;
    Ok(is_created)
}

pub async fn reconcile(connection: &mut PgConnection, declared: &SchemaObjects<'_>) -> Result<SchemaChange, PostgresError> {
    let mut transaction = connection.begin().await?;
    let change = reconcile_objects(&mut transaction, declared).await?;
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
    let change = reconcile_objects(&mut transaction, declared).await?;
    execute(&mut transaction, &restore).await?;
    transaction.commit().await?;
    Ok(change)
}

async fn reconcile_objects(connection: &mut PgConnection, declared: &SchemaObjects<'_>) -> Result<SchemaChange, PostgresError> {
    let statements = declared.lock(connection).await?;
    let change = match declared.observed(connection, &statements).await? {
        None => return declared.define(connection, &statements).await.map(|()| SchemaChange::Created),
        Some(Observed { is_current: true, .. }) => SchemaChange::Unchanged,
        Some(Observed { live, .. }) => repair(connection, declared, &statements, live).await.map(|()| SchemaChange::Repaired)?,
    };
    execute(connection, declared.rows).await?;
    Ok(change)
}

async fn repair(connection: &mut PgConnection, declared: &SchemaObjects<'_>, statements: &[Statement], previous: BTreeMap<Object, Definition>) -> Result<(), PostgresError> {
    let wanted = declared_objects(connection, declared, statements).await?;
    let missing = {
        let existing = previous.keys().map(|object| (object.kind, object.parent.as_str())).collect::<BTreeSet<_>>();
        statements.iter().filter(|statement| !existing.contains(&(statement.kind, statement.name.as_str()))).map(|statement| statement.sql.as_str()).join("\n;\n")
    };
    let found = if missing.is_empty() {
        previous
    } else {
        execute(connection, &missing).await?;
        live_objects(connection, declared.name, statements).await?
    };
    let drift = |object: &Object| PostgresError::refused(object, "cannot change to its declaration without being replaced");
    let mut removed = found
        .iter()
        .filter(|(object, _)| {
            let obsolete = match object.kind {
                ObjectKind::ForeignKey => true,
                ObjectKind::Check => declared.reconcile_checks_on.contains(&object.parent.as_str()),
                _ => false,
            };
            obsolete && !wanted.contains_key(*object)
        })
        .filter_map(|(object, held)| held.removed.as_deref().map(|statement| (object, statement)))
        .collect::<BTreeMap<_, _>>();
    let mut added = Vec::new();
    for (object, desired) in wanted.iter().filter(|(object, _)| object.kind != ObjectKind::Routine) {
        match found.get(object) {
            Some(current) if current.text == desired.text => {}
            Some(Definition { removed: None, .. }) if !matches!(object.kind, ObjectKind::Default | ObjectKind::Nullability) => return Err(drift(object)),
            current => {
                added.push((object.kind, desired.added.as_deref().ok_or_else(|| drift(object))?));
                removed.extend(current.and_then(|held| held.removed.as_deref()).map(|statement| (object, statement)));
            }
        }
    }
    let (columns, dependents) = added.into_iter().partition::<Vec<_>, _>(|(kind, _)| *kind == ObjectKind::Column);
    let replaced = found.iter().filter(|(object, held)| object.kind == ObjectKind::Routine && wanted.get(*object).is_none_or(|target| target.added != held.added));
    let replaced = replaced.filter_map(|(_, held)| held.removed.as_deref());
    let additions = columns.into_iter().chain(dependents).map(|(_, statement)| statement);
    for statement in removed.into_values().rev().chain(additions).chain(replaced) {
        execute(connection, statement).await?;
    }
    declared.define_functions(connection).await?;
    let repaired = live_objects(connection, declared.name, statements).await?;
    let changed = wanted.iter().find(|(object, desired)| repaired.get(*object).is_none_or(|held| held.text != desired.text)).map(|(object, _)| object);
    match changed.or_else(|| repaired.keys().find(|object| !wanted.contains_key(*object))) {
        Some(object) => Err(drift(object)),
        None => Ok(declared.record(connection, &wanted).await?),
    }
}

async fn declared_objects(connection: &mut PgConnection, declared: &SchemaObjects<'_>, statements: &[Statement]) -> Result<BTreeMap<Object, Definition>, sqlx::Error> {
    let mut scratch = connection.begin().await?;
    let set_aside = sqlx::query_scalar("SELECT format('ALTER SCHEMA %I RENAME TO %I', $1::text, left($1::text, 52) || '_' || pg_backend_pid())").bind(declared.name);
    execute_formatted(&mut scratch, set_aside).await?;
    declared.create(&mut scratch, statements).await?;
    let objects = live_objects(&mut scratch, declared.name, statements).await?;
    scratch.rollback().await?;
    Ok(objects)
}

async fn live_objects(connection: &mut PgConnection, schema: &str, statements: &[Statement]) -> Result<BTreeMap<Object, Definition>, sqlx::Error> {
    #[derive(FromRow)]
    struct Row {
        #[sqlx(flatten)]
        object: Object,
        #[sqlx(flatten)]
        definition: Definition,
    }
    let names = |kind| statements.iter().filter(|statement| statement.kind == kind).map(|statement| statement.name.as_str()).collect::<Vec<_>>();
    let rows = sqlx::query_as::<_, Row>(include_str!("objects.sql")).bind(schema).bind(names(ObjectKind::Table)).bind(names(ObjectKind::Type)).fetch_all(connection).await?;
    Ok(rows.into_iter().map(|Row { object, definition }| (object, definition)).collect())
}

async fn execute(connection: &mut PgConnection, statement: &str) -> Result<(), sqlx::Error> { sqlx::raw_sql(AssertSqlSafe(statement)).execute(connection).await.map(drop) }
