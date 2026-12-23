use std::collections::{BTreeMap, BTreeSet};

use backon::{ExponentialBuilder, Retryable};
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, Connection, FromRow, PgConnection};

use super::definition::digest;
use crate::connection::{ADMINISTRATOR, LOCK_TIMEOUT, execute_formatted, maintenance_options, open, query_error, with_session};
use crate::errors::PostgresError;
use crate::server::Server;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct SchemaObjects<'sql> {
    pub name: &'sql str,
    pub types: &'sql str,
    pub tables: &'sql str,
    pub indexes: &'sql str,
    pub routines: &'sql str,
    pub rows: &'sql str,
}

#[derive(Debug, thiserror::Error)]
pub enum DriftError {
    #[error("cannot change {object} of the declared schema without replacing it")]
    Drift { object: String },
    #[error("expected `create type`, `create domain` or `create table` in the declared schema, found `{statement}`")]
    Statement { statement: String },
    #[error(transparent)]
    Query(#[from] sqlx::Error),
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

struct Statement<'sql> {
    kind: ObjectKind,
    name: &'sql str,
    sql: &'sql str,
}

impl<'sql> SchemaObjects<'sql> {
    fn statements(&self) -> Result<Vec<Statement<'sql>>, DriftError> {
        let Self { name: schema, types, tables, .. } = *self;
        [types, tables]
            .into_iter()
            .flat_map(|text| text.split(';'))
            .map(str::trim)
            .filter(|sql| !sql.is_empty())
            .map(|sql| {
                let mut words = sql.split_whitespace();
                let kind = match (words.next(), words.next()) {
                    (Some("create"), Some("type" | "domain")) => Some(ObjectKind::Type),
                    (Some("create"), Some("table")) => Some(ObjectKind::Table),
                    _ => None,
                };
                let name = words.next().and_then(|path| path.split_once('.')).filter(|(namespace, _)| namespace.trim_matches('"') == schema).map(|(_, name)| name.trim_end_matches('('));
                kind.zip(name).map(|(kind, name)| Statement { kind, name, sql }).ok_or_else(|| DriftError::Statement { statement: sql.to_owned() })
            })
            .collect()
    }

    fn signature(&self, live: &BTreeMap<Object, Definition>) -> String {
        let declared = [self.types, self.tables, self.indexes, self.routines].map(str::to_owned);
        let observed = live.iter().flat_map(|(Object { kind, parent, name }, held)| [kind.to_string(), parent.clone(), name.clone(), held.text.clone()]);
        let pieces = declared.into_iter().chain(observed).collect::<Vec<_>>();
        digest(pieces.iter().map(String::as_bytes))
    }

    async fn create(&self, connection: &mut PgConnection) -> Result<(), sqlx::Error> {
        execute_formatted(connection, sqlx::query_scalar("SELECT format('CREATE SCHEMA %I', $1::text)").bind(self.name)).await?;
        for text in [self.types, self.tables, self.indexes, self.routines] {
            execute(connection, text).await?;
        }
        Ok(())
    }

    async fn record(&self, connection: &mut PgConnection, signature: &str) -> Result<(), sqlx::Error> {
        execute_formatted(connection, sqlx::query_scalar("SELECT format('COMMENT ON SCHEMA %I IS %L', $1::text, $2::text)").bind(self.name).bind(signature)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn is_current(connection: &mut PgConnection, declared: &SchemaObjects<'_>) -> Result<Option<bool>, DriftError> {
    let statements = declared.statements()?;
    let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY; SET LOCAL search_path = pg_catalog, pg_temp").await?;
    let current = match recorded_signature(&mut transaction, declared.name).await? {
        Some(Some(recorded)) => Some(declared.signature(&live_objects(&mut transaction, declared.name, &statements).await?) == recorded),
        Some(None) => Some(false),
        None => None,
    };
    transaction.commit().await?;
    Ok(current)
}

pub async fn reconcile(connection: &mut PgConnection, declared: &SchemaObjects<'_>) -> Result<(), DriftError> {
    let statements = declared.statements()?;
    let mut transaction = connection.begin().await?;
    execute(&mut transaction, "SET LOCAL search_path = pg_catalog, pg_temp").await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))").bind(declared.name).execute(&mut *transaction).await?;
    match recorded_signature(&mut transaction, declared.name).await? {
        None => {
            declared.create(&mut transaction).await?;
            let created = live_objects(&mut transaction, declared.name, &statements).await?;
            declared.record(&mut transaction, &declared.signature(&created)).await?;
        }
        Some(recorded) => {
            let live = live_objects(&mut transaction, declared.name, &statements).await?;
            if recorded.as_deref() != Some(declared.signature(&live).as_str()) {
                repair(&mut transaction, declared, &statements, live).await?;
            }
        }
    }
    execute(&mut transaction, declared.rows).await?;
    Ok(transaction.commit().await?)
}

async fn repair(connection: &mut PgConnection, declared: &SchemaObjects<'_>, statements: &[Statement<'_>], previous: BTreeMap<Object, Definition>) -> Result<(), DriftError> {
    let wanted = declared_objects(connection, declared, statements).await?;
    let missing = {
        let existing = previous.keys().map(|object| (object.kind, object.parent.as_str())).collect::<BTreeSet<_>>();
        statements.iter().filter(|statement| !existing.contains(&(statement.kind, statement.name))).collect::<Vec<_>>()
    };
    for statement in &missing {
        execute(connection, statement.sql).await?;
    }
    let found = if missing.is_empty() { previous } else { live_objects(connection, declared.name, statements).await? };
    let drift = |object: &Object| DriftError::Drift { object: object.to_string() };
    let mut removed = found
        .iter()
        .filter(|(object, _)| object.kind == ObjectKind::ForeignKey && !wanted.contains_key(*object))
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

async fn declared_objects(connection: &mut PgConnection, declared: &SchemaObjects<'_>, statements: &[Statement<'_>]) -> Result<BTreeMap<Object, Definition>, sqlx::Error> {
    let mut scratch = connection.begin().await?;
    let set_aside = sqlx::query_scalar("SELECT format('ALTER SCHEMA %I RENAME TO %I', $1::text, left($1::text, 52) || '_' || pg_backend_pid())").bind(declared.name);
    execute_formatted(&mut scratch, set_aside).await?;
    declared.create(&mut scratch).await?;
    let objects = live_objects(&mut scratch, declared.name, statements).await?;
    scratch.rollback().await?;
    Ok(objects)
}

async fn live_objects(connection: &mut PgConnection, schema: &str, statements: &[Statement<'_>]) -> Result<BTreeMap<Object, Definition>, sqlx::Error> {
    #[derive(FromRow)]
    struct Row {
        #[sqlx(flatten)]
        object: Object,
        #[sqlx(flatten)]
        definition: Definition,
    }
    let names = statements.iter().map(|statement| statement.name).collect::<Vec<_>>();
    let rows = sqlx::query_as::<_, Row>(include_str!("objects.sql")).bind(schema).bind(names).fetch_all(connection).await?;
    Ok(rows.into_iter().map(|Row { object, definition }| (object, definition)).collect())
}

async fn recorded_signature(connection: &mut PgConnection, schema: &str) -> Result<Option<Option<String>>, sqlx::Error> {
    sqlx::query_scalar("SELECT obj_description(oid, 'pg_namespace') FROM pg_namespace WHERE nspname = $1").bind(schema).fetch_optional(connection).await
}

async fn execute(connection: &mut PgConnection, statement: &str) -> Result<(), sqlx::Error> { sqlx::raw_sql(AssertSqlSafe(statement)).execute(connection).await.map(drop) }

impl Server<'_> {
    pub async fn has_current_schema(&self, database: &str, declared: &SchemaObjects<'_>) -> Result<Option<bool>, PostgresError> {
        self.endpoints.with_session(database, async |connection| is_current(connection, declared).await.map_err(|source| PostgresError::Drift { database: database.to_owned(), source })).await
    }

    pub async fn reconcile_schema(&self, database: &str, owner: &str, password: &SecretString, declared: &SchemaObjects<'_>) -> Result<(), PostgresError> {
        self.endpoints
            .with_session(database, async |connection| {
                let grant = sqlx::query_scalar("SELECT format('GRANT CONNECT, CREATE ON DATABASE %I TO %I', $1::text, $2::text)").bind(database).bind(owner);
                execute_formatted(connection, grant).await.map_err(query_error(ADMINISTRATOR, database))
            })
            .await?;
        let options = maintenance_options(self.endpoints.server, owner, password, database)?.options([("lock_timeout", LOCK_TIMEOUT.as_millis())]);
        let attempt = async || {
            let session = open(&options, owner, database).await?;
            with_session(session, owner, database, async |connection| reconcile(connection, declared).await.map_err(|source| PostgresError::Drift { database: database.to_owned(), source })).await
        };
        attempt.retry(ExponentialBuilder::default().with_jitter()).when(PostgresError::is_lock_timeout).await
    }
}
