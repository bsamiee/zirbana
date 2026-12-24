use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use backon::{ExponentialBuilder, Retryable};
use itertools::Itertools;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, Connection, FromRow, PgConnection};

use super::definition::digest;
use crate::connection::{Endpoints, LOCK_TIMEOUT, execute_formatted};
use crate::errors::PostgresError;
use crate::server::Server;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct SchemaObjects<'sql> {
    pub name: &'sql str,
    pub objects: &'sql str,
    pub indexes: &'sql str,
    pub routines: &'sql str,
    pub rows: &'sql str,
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
}

#[derive(FromRow)]
struct Statement {
    kind: ObjectKind,
    name: String,
    sql: String,
}

impl SchemaObjects<'_> {
    async fn statements(&self, connection: &mut PgConnection) -> Result<Vec<Statement>, sqlx::Error> {
        sqlx::query_as(AssertSqlSafe(self.objects)).fetch_all(connection).await
    }

    fn signature(&self, live: &BTreeMap<Object, Definition>) -> String {
        let declared = [self.objects, self.indexes, self.routines].map(str::to_owned);
        let observed = live.iter().flat_map(|(Object { kind, parent, name }, held)| [kind.to_string(), parent.clone(), name.clone(), held.text.clone()]);
        digest(declared.into_iter().chain(observed))
    }

    async fn create(&self, connection: &mut PgConnection, statements: &[Statement]) -> Result<(), sqlx::Error> {
        execute_formatted(connection, sqlx::query_scalar("SELECT format('CREATE SCHEMA %I', $1::text)").bind(self.name)).await?;
        let objects = statements.iter().map(|statement| statement.sql.as_str()).join("\n;\n");
        for text in [objects.as_str(), self.indexes, self.routines] {
            execute(connection, text).await?;
        }
        Ok(())
    }

    async fn record(&self, connection: &mut PgConnection, signature: &str) -> Result<(), sqlx::Error> {
        execute_formatted(connection, sqlx::query_scalar("SELECT format('COMMENT ON SCHEMA %I IS %L', $1::text, $2::text)").bind(self.name).bind(signature)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn is_current(connection: &mut PgConnection, declared: &SchemaObjects<'_>) -> Result<Option<bool>, PostgresError> {
    let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY; SET LOCAL search_path = pg_catalog, pg_temp").await?;
    let current = match recorded_signature(&mut transaction, declared.name).await? {
        Some(Some(recorded)) => {
            let statements = declared.statements(&mut transaction).await?;
            Some(declared.signature(&live_objects(&mut transaction, declared.name, &statements).await?) == recorded)
        }
        Some(None) => Some(false),
        None => None,
    };
    transaction.commit().await?;
    Ok(current)
}

pub async fn reconcile(connection: &mut PgConnection, declared: &SchemaObjects<'_>) -> Result<bool, PostgresError> {
    let mut transaction = connection.begin().await?;
    let created = reconcile_objects(&mut transaction, declared).await?;
    transaction.commit().await?;
    Ok(created)
}

pub async fn reconcile_owned(connection: &mut PgConnection, owner: &str, declared: &SchemaObjects<'_>) -> Result<bool, PostgresError> {
    let mut transaction = connection.begin().await?;
    let (assume, restore): (String, String) = sqlx::query_as(
        "SELECT format('GRANT CONNECT, CREATE ON DATABASE %I TO %I; SET LOCAL ROLE %I', current_database(), $1::text, $1::text),
                format('SET LOCAL ROLE %I', current_user)",
    )
    .bind(owner)
    .fetch_one(&mut *transaction)
    .await?;
    execute(&mut transaction, &assume).await?;
    let created = reconcile_objects(&mut transaction, declared).await?;
    execute(&mut transaction, &restore).await?;
    transaction.commit().await?;
    Ok(created)
}

async fn reconcile_objects(connection: &mut PgConnection, declared: &SchemaObjects<'_>) -> Result<bool, PostgresError> {
    execute(connection, &format!("SET LOCAL search_path = pg_catalog, pg_temp; SET LOCAL lock_timeout = {}", super::milliseconds(declared.lock_timeout))).await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))").bind(declared.name).execute(&mut *connection).await?;
    let statements = declared.statements(connection).await?;
    let recorded = recorded_signature(connection, declared.name).await?;
    match &recorded {
        None => {
            declared.create(connection, &statements).await?;
            let created = live_objects(connection, declared.name, &statements).await?;
            declared.record(connection, &declared.signature(&created)).await?;
        }
        Some(recorded) => {
            let live = live_objects(connection, declared.name, &statements).await?;
            if recorded.as_deref() != Some(declared.signature(&live).as_str()) {
                repair(connection, declared, &statements, live).await?;
            }
        }
    }
    execute(connection, declared.rows).await?;
    Ok(recorded.is_none())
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
    let replaced =
        found.iter().filter(|(object, live)| object.kind == ObjectKind::Routine && wanted.get(*object).is_none_or(|target| target.added != live.added)).filter_map(|(_, live)| live.removed.as_deref());
    let additions = columns.into_iter().chain(dependents).map(|(_, statement)| statement);
    for statement in removed.into_values().rev().chain(additions).chain(replaced).chain([declared.routines]) {
        execute(connection, statement).await?;
    }
    let repaired = live_objects(connection, declared.name, statements).await?;
    let changed = wanted.iter().find(|(object, desired)| repaired.get(*object).is_none_or(|held| held.text != desired.text)).map(|(object, _)| object);
    match changed.or_else(|| repaired.keys().find(|object| !wanted.contains_key(*object))) {
        Some(object) => Err(drift(object)),
        None => Ok(declared.record(connection, &declared.signature(&wanted)).await?),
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

async fn recorded_signature(connection: &mut PgConnection, schema: &str) -> Result<Option<Option<String>>, sqlx::Error> {
    sqlx::query_scalar("SELECT obj_description(oid, 'pg_namespace') FROM pg_namespace WHERE nspname = $1").bind(schema).fetch_optional(connection).await
}

async fn execute(connection: &mut PgConnection, statement: &str) -> Result<(), sqlx::Error> { sqlx::raw_sql(AssertSqlSafe(statement)).execute(connection).await.map(drop) }

impl Server<'_> {
    pub async fn has_current_schema(&self, database: &str, declared: &SchemaObjects<'_>) -> Result<Option<bool>, PostgresError> {
        self.endpoints.with_session(database, async |connection| is_current(connection, declared).await).await
    }

    pub async fn reconcile_schema(&self, database: &str, owner: &str, password: &SecretString, declared: &SchemaObjects<'_>) -> Result<(), PostgresError> {
        let grant = sqlx::query_scalar("SELECT format('GRANT CONNECT, CREATE ON DATABASE %I TO %I', $1::text, $2::text)").bind(database).bind(owner);
        self.endpoints.with_session(database, async |connection| Ok(execute_formatted(connection, grant).await?)).await?;
        let endpoints = Endpoints { administrator: owner, superuser: false, password, ..self.endpoints };
        let attempt = async || {
            endpoints.with_session(database, async |connection| reconcile(connection, declared).await.map(drop)).await
        };
        let is_blocked = |failure: &PostgresError| failure.query().and_then(sqlx::Error::as_database_error).and_then(sqlx::error::DatabaseError::code).as_deref() == Some("55P03");
        attempt.retry(ExponentialBuilder::default().with_jitter()).when(is_blocked).await
    }
}
