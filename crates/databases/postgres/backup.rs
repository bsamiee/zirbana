use core::{fmt, iter};
use std::collections::BTreeMap;

use itertools::{Either, EitherOrBoth, Itertools};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Connection;

use crate::connection::Endpoints;
use crate::errors::PostgresError;
use crate::tools::{ToolSession, Tools, decode};

// --- [VALUES] --------------------------------------------------------------------------

pub const DIRECTORY: &str = "postgres-snapshot";
const DATABASE: &str = "postgres-snapshot/database.dump";
const INVENTORY_FILE: &str = "postgres-snapshot/inventory";
const ROLES: &str = "postgres-snapshot/roles.sql";
const INVENTORY: &str = include_str!("backup.sql");

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SNAPSHOT]

#[derive(Debug, Clone, Copy)]
pub struct Snapshot<'transaction> {
    pub identity: &'transaction str,
    pub captured: Timestamp,
    pub system: u64,
}

// --- [INVENTORY]

#[derive(Debug, derive_more::Display)]
#[display("restored {object} holds {}, and its source {}", value(actual.as_ref()), value(expected.as_ref()))]
pub struct InventoryDifference {
    pub object: String,
    pub expected: Option<Value>,
    pub actual: Option<Value>,
}

#[derive(Debug, Serialize)]
pub struct VerifiedRestore {
    pub relations: usize,
    pub rows: u128,
    pub large_objects: u64,
}

struct Inventory {
    objects: BTreeMap<InventoryObject, Value>,
    totals: VerifiedRestore,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum InventoryObject {
    DatabaseSetting(String),
    Extension(String),
    LargeObjects,
    Relation(String, String),
}

impl fmt::Display for InventoryObject {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn identifier(name: &str) -> std::borrow::Cow<'_, str> {
            match name.find(['.', '"']) {
                Some(_) => std::borrow::Cow::Owned(format!("\"{}\"", name.replace('"', "\"\""))),
                None => std::borrow::Cow::Borrowed(name),
            }
        }
        match self {
            Self::DatabaseSetting(name) => write!(out, "database setting {name}"),
            Self::Extension(name) => write!(out, "extension {name}"),
            Self::LargeObjects => out.write_str("large objects"),
            Self::Relation(schema, relation) => write!(out, "rows of {}.{}", identifier(schema), identifier(relation)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DUMP_AND_RESTORE]

impl Snapshot<'_> {
    pub async fn hold<T, E>(endpoints: Endpoints<'_>, database: &str, read: impl for<'snapshot> AsyncFnOnce(Snapshot<'snapshot>) -> Result<T, E>) -> Result<T, E>
    where E: From<PostgresError> {
        let held = endpoints.with_session(database, async |connection| {
            let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await?;
            let (identity, captured, system) = sqlx::query_as::<_, (String, jiff_sqlx::Timestamp, i64)>(
                "SELECT pg_catalog.pg_export_snapshot(), pg_catalog.transaction_timestamp(), (pg_catalog.pg_control_system()).system_identifier",
            )
            .fetch_one(&mut *transaction)
            .await?;
            let outcome = read(Snapshot { identity: &identity, captured: captured.to_jiff(), system: system.cast_unsigned() }).await;
            let released = transaction.rollback().await;
            Ok(outcome.and_then(|value| released.map(|()| value).map_err(|source| PostgresError::from(source).into())))
        });
        held.await?
    }

    pub async fn dump<T: Tools>(self, session: ToolSession<'_, T>) -> Result<(), T::Failure> {
        session.run("mkdir", &["-m", "700", DIRECTORY]).await?;
        session.run("pg_dump", &["--format=custom", "--snapshot", self.identity, "--file", DATABASE]).await?;
        session.psql(INVENTORY.as_bytes(), &["-v", &format!("snapshot={}", self.identity), "-o", INVENTORY_FILE]).await?;
        let roles = b"SELECT pg_catalog.format('CREATE ROLE %I NOLOGIN;', rolname)
             FROM pg_catalog.pg_roles
             WHERE rolname <> current_user AND NOT pg_catalog.starts_with(rolname, 'pg_')
             ORDER BY rolname";
        session.psql(roles, &["-o", ROLES]).await.map(drop)
    }
}

pub async fn restore<T: Tools>(administrator: ToolSession<'_, T>, database: &str) -> Result<VerifiedRestore, T::Failure> {
    let expected = administrator.tools.read(INVENTORY_FILE).await?.ok_or_else(|| PostgresError::refused("backup", format_args!("holds no `{INVENTORY_FILE}`")))?;
    administrator.psql(&[], &["-f", ROLES]).await?;
    let target = format!("--dbname={}", administrator.database);
    administrator.run("pg_restore", &[&target, "--create", "--no-owner", "--no-privileges", "--no-tablespaces", "--exit-on-error", DATABASE]).await?;
    let restored = ToolSession { database, ..administrator };
    let actual = restored.psql(INVENTORY.as_bytes(), &[]).await?;
    let verified = VerifiedRestore::compare(&expected, &actual)?;
    restored.run("pg_amcheck", &["--install-missing", "--heapallindexed", "--checkunique"]).await?;
    Ok(verified)
}

// --- [VERIFICATION]

impl VerifiedRestore {
    fn compare(source: &[u8], restored: &[u8]) -> Result<Self, PostgresError> {
        let read = |tool, answer| Inventory::read(answer).map_err(|failure| PostgresError::Decode { tool, source: failure });
        let (dumped, loaded) = (read("the source inventory", source)?, read("the restored inventory", restored)?);
        let differences = dumped.objects.into_iter().merge_join_by(loaded.objects, |(left, _), (right, _)| left.cmp(right)).filter_map(|entry| {
            let (object, expected, actual) = match entry {
                EitherOrBoth::Both((object, expected), (_, actual)) => (object, Some(expected), Some(actual)),
                EitherOrBoth::Left((object, expected)) => (object, Some(expected), None),
                EitherOrBoth::Right((object, actual)) => (object, None, Some(actual)),
            };
            (expected != actual).then(|| InventoryDifference { object: object.to_string(), expected, actual })
        });
        NEVec::try_from_vec(differences.collect()).map_or(Ok(loaded.totals), |differences| Err(PostgresError::Restore(differences)))
    }
}

impl Inventory {
    fn read(answer: &[u8]) -> Result<Self, serde_path_to_error::Error<serde_json::Error>> {
        #[derive(Deserialize)]
        struct Catalog {
            large_objects: [u64; 2],
            extensions: BTreeMap<String, String>,
            database: BTreeMap<String, Value>,
        }
        let mut lines = answer.trim_ascii_end().split(|&byte| byte == b'\n');
        let Catalog { large_objects, extensions, database } = decode(lines.next().unwrap_or_default())?;
        let relations = lines.map(decode::<(String, String, Option<u64>)>).collect::<Result<Vec<_>, _>>()?;
        let totals = VerifiedRestore { relations: relations.len(), rows: relations.iter().filter_map(|(.., rows)| rows.map(u128::from)).sum(), large_objects: large_objects[0] };
        let objects = iter::once((InventoryObject::LargeObjects, Value::from(large_objects.to_vec())))
            .chain(extensions.into_iter().map(|(name, version)| (InventoryObject::Extension(name), version.into())))
            .chain(database.into_iter().map(|(name, value)| (InventoryObject::DatabaseSetting(name), value)))
            .chain(relations.into_iter().map(|(schema, relation, rows)| (InventoryObject::Relation(schema, relation), rows.into())))
            .collect();
        Ok(Self { objects, totals })
    }
}

fn value(held: Option<&Value>) -> impl fmt::Display { held.map_or(Either::Left("nothing"), Either::Right) }
