use std::collections::{BTreeMap, BTreeSet};

use md5::{Digest, Md5};
use sqlx::{AssertSqlSafe, Connection, FromRow, PgConnection};

use crate::error::WorkerError;
use crate::protocol::{Channel, PositiveDuration};

const MODELS: &str = include_str!("schema/models.sql");
const INDEXES: &str = include_str!("schema/indexes.sql");
const ROUTINES: &str = concat!(
    include_str!("schema/database.sql"),
    include_str!("schema/jobs.sql"),
    include_str!("schema/journal.sql"),
    include_str!("schema/transfer.sql"),
    include_str!("schema/streams.sql"),
    include_str!("schema/retention.sql"),
    "revoke execute on all functions in schema zirbana from public;",
);

#[derive(Debug, Clone, Copy)]
pub struct Home<'name> {
    pub name: &'name str,
    pub channel: Channel,
    pub retention: PositiveDuration,
    pub senders: &'name [&'name str],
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
    History,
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
struct Part {
    definition: String,
    added: Option<String>,
    removed: Option<String>,
}

#[derive(FromRow)]
struct Found {
    #[sqlx(flatten)]
    object: Object,
    #[sqlx(flatten)]
    part: Part,
}

struct Model {
    kind: ObjectKind,
    name: &'static str,
    statement: &'static str,
}

fn models() -> impl Iterator<Item = Result<Model, WorkerError>> {
    MODELS.split(';').map(str::trim).filter(|statement| !statement.is_empty()).map(|statement| {
        let unsupported = || WorkerError::Structure { object: statement.to_owned() };
        let (head, tail) = statement.split_once(" zirbana.").ok_or_else(unsupported)?;
        let name = tail.split_whitespace().next().ok_or_else(unsupported)?;
        let kind = match head {
            "create type" | "create domain" => Ok(ObjectKind::Type),
            "create table" => Ok(ObjectKind::Table),
            _ => Err(unsupported()),
        }?;
        Ok(Model { kind, name, statement })
    })
}

async fn catalog(connection: &mut PgConnection, namespace: &str) -> Result<BTreeMap<Object, Part>, WorkerError> {
    let names = models().map(|model| model.map(|model| model.name)).collect::<Result<Vec<_>, _>>()?;
    let rows = sqlx::query_as::<_, Found>(include_str!("schema/catalog.sql")).bind(namespace).bind(names).fetch_all(connection).await?;
    Ok(rows
        .into_iter()
        .map(|Found { object: Object { kind, parent, name }, part: Part { definition, added, removed } }| {
            let canonical = |text: String| text.replace(namespace, "zirbana");
            let key = Object { kind, parent, name: canonical(name) };
            let part = Part { definition: canonical(definition), added: added.map(canonical), removed: removed.map(canonical) };
            (key, part)
        })
        .collect())
}

fn signature(catalog: &BTreeMap<Object, Part>) -> String {
    let mut digest = Md5::new();
    let mut feed = |piece: &str| {
        digest.update((piece.len() as u64).to_be_bytes());
        digest.update(piece);
    };
    [MODELS, INDEXES, ROUTINES].into_iter().for_each(&mut feed);
    catalog.iter().for_each(|(key, part)| {
        [key.kind.to_string().as_str(), &key.parent, &key.name, &part.definition].into_iter().for_each(&mut feed);
    });
    format!("{:032x}", u128::from_be_bytes(digest.finalize().into()))
}

async fn comment(connection: &mut PgConnection) -> Result<Option<Option<String>>, sqlx::Error> {
    sqlx::query_scalar("select obj_description(oid, 'pg_namespace') from pg_namespace where nspname = 'zirbana'").fetch_optional(connection).await
}

pub async fn schema_current(connection: &mut PgConnection) -> Result<Option<bool>, WorkerError> {
    let mut transaction = connection.begin().await?;
    sqlx::raw_sql("set transaction isolation level repeatable read, read only; set local search_path = pg_catalog, pg_temp").execute(&mut *transaction).await?;
    let current = match comment(&mut transaction).await? {
        Some(Some(seen)) => Some(signature(&catalog(&mut transaction, "zirbana").await?) == seen),
        Some(None) => Some(false),
        None => None,
    };
    transaction.commit().await?;
    Ok(current)
}

pub async fn install(connection: &mut PgConnection, homes: impl IntoIterator<Item = Home<'_>>) -> Result<(), WorkerError> {
    let mut transaction = connection.begin().await?;
    sqlx::raw_sql("set local search_path = pg_catalog, pg_temp; select pg_advisory_xact_lock(hashtextextended('zirbana.schema', 0));").execute(&mut *transaction).await?;
    match comment(&mut transaction).await? {
        None => {
            sqlx::raw_sql("create schema zirbana").execute(&mut *transaction).await?;
            sqlx::raw_sql(MODELS).execute(&mut *transaction).await?;
            sqlx::raw_sql(INDEXES).execute(&mut *transaction).await?;
            sqlx::raw_sql(ROUTINES).execute(&mut *transaction).await?;
            let digest = signature(&catalog(&mut transaction, "zirbana").await?);
            record(&mut transaction, &digest).await?;
        }
        Some(seen) => {
            let found = catalog(&mut transaction, "zirbana").await?;
            if seen.as_deref() != Some(signature(&found).as_str()) {
                reconcile(&mut transaction, found).await?;
            }
        }
    }
    sqlx::raw_sql("insert into zirbana.self default values on conflict (one) do nothing; insert into zirbana.high default values on conflict (one) do nothing;").execute(&mut *transaction).await?;
    for Home { name, channel, retention, senders } in homes {
        sqlx::query("select zirbana.home($1, $2, $3, $4)").bind(name).bind(channel == Channel::Stream).bind(retention.get()).bind(senders).execute(&mut *transaction).await?;
    }
    transaction.commit().await?;
    Ok(())
}

async fn record(connection: &mut PgConnection, digest: &str) -> Result<(), sqlx::Error> {
    let statement = sqlx::query_scalar::<_, String>("select format('comment on schema zirbana is %L', $1::text)").bind(digest).fetch_one(&mut *connection).await?;
    sqlx::raw_sql(AssertSqlSafe(statement)).execute(connection).await.map(drop)
}

async fn reconcile(connection: &mut PgConnection, previous: BTreeMap<Object, Part>) -> Result<(), WorkerError> {
    let xid = sqlx::query_scalar::<_, String>("select pg_current_xact_id()::text").fetch_one(&mut *connection).await?;
    let namespace = format!("zirbana_definition_{xid}");
    let mut definition = connection.begin().await?;
    sqlx::raw_sql(AssertSqlSafe(format!("create schema {namespace}"))).execute(&mut *definition).await?;
    let declared = [MODELS, INDEXES, ROUTINES].join("\n").replace("zirbana.", &format!("{namespace}.")).replace("schema zirbana", &format!("schema {namespace}"));
    sqlx::raw_sql(AssertSqlSafe(declared)).execute(&mut *definition).await?;
    let wanted = catalog(&mut definition, &namespace).await?;
    definition.rollback().await?;

    let existing = previous.keys().map(|key| (key.kind, key.parent.as_str())).collect::<BTreeSet<_>>();
    let missing = models().filter(|model| !model.as_ref().is_ok_and(|model| existing.contains(&(model.kind, model.name))));
    for model in missing {
        sqlx::raw_sql(AssertSqlSafe(model?.statement)).execute(&mut *connection).await?;
    }
    let found = catalog(connection, "zirbana").await?;
    let drift = |object: &Object| WorkerError::Structure { object: object.to_string() };
    let mut removed = found
        .iter()
        .filter(|(object, _)| object.kind == ObjectKind::ForeignKey && !wanted.contains_key(*object))
        .filter_map(|(object, part)| part.removed.as_deref().map(|statement| (object, statement)))
        .collect::<BTreeMap<_, _>>();
    let mut added = Vec::new();
    for (object, desired) in wanted.iter().filter(|(object, _)| object.kind != ObjectKind::Routine) {
        match found.get(object) {
            Some(current) if current.definition == desired.definition => {}
            Some(Part { removed: None, .. }) if !matches!(object.kind, ObjectKind::Default | ObjectKind::Nullability) => return Err(drift(object)),
            current => {
                added.push(desired.added.as_deref().ok_or_else(|| drift(object))?);
                removed.extend(current.and_then(|part| part.removed.as_deref()).map(|statement| (object, statement)));
            }
        }
    }
    for statement in removed.into_values().rev().chain(added) {
        sqlx::raw_sql(AssertSqlSafe(statement)).execute(&mut *connection).await?;
    }
    sqlx::raw_sql("drop function if exists zirbana.version(); drop table if exists zirbana.migrations;").execute(&mut *connection).await?;
    sqlx::raw_sql(ROUTINES).execute(&mut *connection).await?;
    let repaired = catalog(connection, "zirbana").await?;
    match wanted
        .iter()
        .find(|(key, part)| repaired.get(*key).is_none_or(|held| held.definition != part.definition))
        .map(|(key, _)| key)
        .or_else(|| repaired.keys().find(|key| !wanted.contains_key(*key)))
    {
        Some(object) => Err(drift(object)),
        None => Ok(record(connection, &signature(&wanted)).await?),
    }
}
