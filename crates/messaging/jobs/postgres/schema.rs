use std::collections::{BTreeMap, BTreeSet};

use md5::{Digest, Md5};
use sqlx::{AssertSqlSafe, Connection, FromRow, PgConnection};

use crate::errors::Fault;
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

fn models() -> impl Iterator<Item = Result<Model, Fault>> {
    MODELS.split(';').map(str::trim).filter(|statement| !statement.is_empty()).map(|statement| {
        let unsupported = || Fault::Structure { object: statement.to_owned() };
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

async fn catalog(connection: &mut PgConnection, namespace: &str) -> Result<BTreeMap<Object, Part>, Fault> {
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

pub async fn current(connection: &mut PgConnection) -> Result<Option<bool>, Fault> {
    let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY; SET LOCAL search_path = pg_catalog, pg_temp").await?;
    let observed = observed_current(&mut transaction).await?;
    transaction.commit().await?;
    Ok(observed)
}

async fn observed_current(connection: &mut PgConnection) -> Result<Option<bool>, Fault> {
    match comment(connection).await? {
        Some(Some(seen)) => Ok(Some(signature(&catalog(connection, "zirbana").await?) == seen)),
        Some(None) => Ok(Some(false)),
        None => Ok(None),
    }
}

pub async fn install(connection: &mut PgConnection, homes: impl IntoIterator<Item = Home<'_>>) -> Result<(), Fault> {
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
    sqlx::raw_sql(
        "insert into zirbana.self default values on conflict (one) do nothing; insert into zirbana.high default values on conflict (one) do nothing;
                  update zirbana.partition p set high = zirbana.partition_high(p.relation) where p.high is null and
                    exists (select from pg_inherits i where i.inhrelid = p.relation and i.inhparent = 'zirbana.log'::regclass)",
    )
    .execute(&mut *transaction)
    .await?;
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

async fn reconcile(connection: &mut PgConnection, previous: BTreeMap<Object, Part>) -> Result<(), Fault> {
    let pid = sqlx::query_scalar::<_, i32>("select pg_backend_pid()").fetch_one(&mut *connection).await?;
    let namespace = format!("zirbana_definition_{pid}");
    let mut definition = connection.begin().await?;
    sqlx::raw_sql(AssertSqlSafe(format!("create schema {namespace}"))).execute(&mut *definition).await?;
    let declared = [MODELS, INDEXES, ROUTINES].join("\n").replace("zirbana.", &format!("{namespace}.")).replace("schema zirbana", &format!("schema {namespace}"));
    sqlx::raw_sql(AssertSqlSafe(declared)).execute(&mut *definition).await?;
    let wanted = catalog(&mut definition, &namespace).await?;
    definition.rollback().await?;

    let missing = {
        let existing = previous.keys().map(|key| (key.kind, key.parent.as_str())).collect::<BTreeSet<_>>();
        models().filter(|model| !model.as_ref().is_ok_and(|model| existing.contains(&(model.kind, model.name)))).collect::<Result<Vec<_>, _>>()?
    };
    for model in &missing {
        sqlx::raw_sql(AssertSqlSafe(model.statement)).execute(&mut *connection).await?;
    }
    let found = match missing.as_slice() {
        [] => previous,
        _ => catalog(connection, "zirbana").await?,
    };
    let drift = |object: &Object| Fault::Structure { object: object.to_string() };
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
                added.push((object.kind, desired.added.as_deref().ok_or_else(|| drift(object))?));
                removed.extend(current.and_then(|part| part.removed.as_deref()).map(|statement| (object, statement)));
            }
        }
    }
    for statement in removed.into_values().rev() {
        sqlx::raw_sql(AssertSqlSafe(statement)).execute(&mut *connection).await?;
    }
    let (columns, structure) = added.into_iter().partition::<Vec<_>, _>(|(kind, _)| *kind == ObjectKind::Column);
    for (_, statement) in columns {
        sqlx::raw_sql(AssertSqlSafe(statement)).execute(&mut *connection).await?;
    }
    sqlx::raw_sql(
        "WITH matched AS (
            SELECT j.id, coalesce(q.stream, false) AS stream
            FROM zirbana.job j
            LEFT JOIN zirbana.queue q ON q.name = j.queue
            WHERE j.state = 'dead' AND j.dead_cause IS NULL
         )
         UPDATE zirbana.job j SET dead_cause = CASE j.headers->>'dead'
            WHEN 'attempts' THEN 'attempts' WHEN 'diverged' THEN 'diverged' ELSE 'failed' END::zirbana.cause,
            stream_group = coalesce(j.stream_group, CASE WHEN s.stream THEN j.headers->>'group' END),
            stream_position = coalesce(j.stream_position, CASE WHEN s.stream AND pg_input_is_valid(j.headers->>'position', 'bigint')
                THEN (j.headers->>'position')::bigint END),
            headers = CASE WHEN s.stream THEN j.headers::jsonb - ARRAY['dead', 'group', 'position'] ELSE j.headers::jsonb - 'dead' END
         FROM matched s WHERE j.id = s.id",
    )
    .execute(&mut *connection)
    .await?;
    for (_, statement) in structure {
        sqlx::raw_sql(AssertSqlSafe(statement)).execute(&mut *connection).await?;
    }
    for statement in
        found.iter().filter(|(object, live)| object.kind == ObjectKind::Routine && wanted.get(*object).is_none_or(|target| target.added != live.added)).filter_map(|(_, live)| live.removed.as_deref())
    {
        sqlx::raw_sql(AssertSqlSafe(statement)).execute(&mut *connection).await?;
    }
    sqlx::raw_sql("drop table if exists zirbana.migrations").execute(&mut *connection).await?;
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

#[derive(Debug)]
pub struct Topology {
    pub current: bool,
    pub routes: Vec<Route>,
    pub used: bool,
    pub senders: Vec<String>,
    pub sender_grants: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub name: String,
    pub channel: Channel,
    pub destination: Destination,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    Here { retention: jiff::SignedDuration, senders: Vec<String> },
    Remote { receiver: String },
}

pub async fn inspect_topology(connection: &mut PgConnection, owner: &str, excluded_roles: &[String], claim: &str) -> Result<Option<Topology>, Fault> {
    let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY; SET LOCAL search_path = pg_catalog, pg_temp").await?;
    let topology = match observed_current(&mut transaction).await? {
        None => None,
        Some(false) => Some(Topology { current: false, routes: Vec::new(), used: false, senders: Vec::new(), sender_grants: Vec::new() }),
        Some(true) => {
            let (used, senders, sender_grants) =
                sqlx::query_as::<_, (bool, Vec<String>, Vec<String>)>(include_str!("schema/privileges.sql")).bind(excluded_roles).bind(claim).bind(owner).fetch_one(&mut *transaction).await?;
            let routes = sqlx::query_as::<_, (String, bool, Option<String>, i64, Vec<String>)>(
                "SELECT name, stream, receiver, (extract(epoch FROM retention) * 1000000)::bigint, senders FROM zirbana.queue ORDER BY name",
            )
            .fetch_all(&mut *transaction)
            .await?
            .into_iter()
            .map(|(name, stream, receiver, micros, producers)| Route {
                name,
                channel: if stream { Channel::Stream } else { Channel::Queue },
                destination: match receiver {
                    Some(receiver) => Destination::Remote { receiver },
                    None => Destination::Here { retention: jiff::SignedDuration::from_micros(micros), senders: producers },
                },
            })
            .collect();
            Some(Topology { current: true, routes, used, senders, sender_grants })
        }
    };
    transaction.commit().await?;
    Ok(topology)
}

pub async fn reconcile_route(connection: &mut PgConnection, route: &Route) -> Result<(), Fault> {
    let Route { name, channel, destination } = route;
    let stream = *channel == Channel::Stream;
    match destination {
        Destination::Here { retention, senders } => {
            let interval = retention
                .is_positive()
                .then(|| PositiveDuration::new(retention.unsigned_abs()))
                .flatten()
                .ok_or_else(|| sqlx::Error::Encode(format!("retention for {name} must be positive whole microseconds within PostgreSQL interval range").into()))?;
            sqlx::query("SELECT zirbana.home($1, $2, $3, $4)").bind(name).bind(stream).bind(interval.get()).bind(senders).execute(connection).await?;
        }
        Destination::Remote { receiver } => {
            sqlx::query(
                "INSERT INTO zirbana.queue (name, stream, receiver) VALUES ($1, $2, $3)
                         ON CONFLICT (name) DO UPDATE SET stream = excluded.stream, receiver = excluded.receiver, senders = '{}'",
            )
            .bind(name)
            .bind(stream)
            .bind(receiver)
            .execute(connection)
            .await?;
        }
    }
    Ok(())
}

pub async fn grant_worker(connection: &mut PgConnection, role: &str) -> Result<(), Fault> {
    let query = sqlx::query_scalar(
        "SELECT format('GRANT USAGE ON SCHEMA zirbana TO %1$I;
                        GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA zirbana TO %1$I;
                        GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA zirbana TO %1$I;
                        GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA zirbana TO %1$I', $1::text)",
    )
    .bind(role);
    let statement: String = query.fetch_one(&mut *connection).await?;
    sqlx::raw_sql(AssertSqlSafe(statement)).execute(connection).await?;
    Ok(())
}

pub async fn grant_sender(connection: &mut PgConnection, database: &str, role: &str) -> Result<(), Fault> { sender_grant(connection, database, role, true).await }

pub async fn revoke_sender(connection: &mut PgConnection, database: &str, role: &str) -> Result<(), Fault> { sender_grant(connection, database, role, false).await }

async fn sender_grant(connection: &mut PgConnection, database: &str, role: &str, grant: bool) -> Result<(), Fault> {
    let (verb, relation) = if grant { ("GRANT", "TO") } else { ("REVOKE", "FROM") };
    let statement = sqlx::query_scalar::<_, String>(
        "SELECT format('%3$s CONNECT ON DATABASE %1$I %4$s %2$I; %3$s USAGE ON SCHEMA zirbana %4$s %2$I;
                       %3$s EXECUTE ON FUNCTION zirbana.send, zirbana.emit %4$s %2$I', $1::text, $2::text, $3::text, $4::text)",
    )
    .bind(database)
    .bind(role)
    .bind(verb)
    .bind(relation)
    .fetch_one(&mut *connection)
    .await?;
    sqlx::raw_sql(AssertSqlSafe(statement)).execute(connection).await?;
    Ok(())
}
