use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::error::Report;

use itertools::{EitherOrBoth, Itertools};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Connection;
use validated::Validated;

use crate::connection::{ADMINISTRATOR, administer, query_error};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationRows {
    Missing,
    Unpopulated,
    Count(u64),
}

impl From<Option<&Option<u64>>> for RelationRows {
    fn from(count: Option<&Option<u64>>) -> Self {
        match count {
            Some(Some(rows)) => Self::Count(*rows),
            Some(None) => Self::Unpopulated,
            None => Self::Missing,
        }
    }
}

impl fmt::Display for RelationRows {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Count(rows) => write!(out, "has {rows} rows"),
            Self::Unpopulated => out.write_str("is unpopulated"),
            Self::Missing => out.write_str("is missing"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Side {
    Source,
    Restored,
}

#[derive(Debug, thiserror::Error)]
pub enum InventoryDifference {
    #[error("PostgreSQL returned no {0} inventory")]
    Empty(Side),
    #[error("could not decode the {side} inventory")]
    Decode { side: Side, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("the {side} inventory lists {schema}.{relation} more than once")]
    Duplicate { side: Side, schema: String, relation: String },
    #[error("restored {schema}.{relation} {actual} and source {schema}.{relation} {expected}")]
    Relation { schema: String, relation: String, expected: RelationRows, actual: RelationRows },
    #[error("restored large-object inventory {actual:?} differs from source {expected:?}")]
    LargeObjects { expected: [u64; 2], actual: [u64; 2] },
    #[error("restored extension {name} version {actual:?} differs from source {expected:?}")]
    Extension { name: String, expected: Option<String>, actual: Option<String> },
    #[error("restored database setting {setting} value {actual:?} differs from source {expected:?}")]
    Setting { setting: String, expected: Option<Value>, actual: Option<Value> },
}

#[derive(Debug, thiserror::Error)]
pub enum RestoreError {
    #[error("the archive holds no snapshot inventory")]
    NoInventory,
    #[error("{}", _0.iter().format_with("\n", |difference, out| out(&Report::new(difference))))]
    Different(NEVec<InventoryDifference>),
}

#[derive(Debug, Serialize)]
pub struct VerifiedRestore {
    pub relations: usize,
    pub rows: u128,
    pub large_objects: u64,
}

#[derive(Deserialize)]
struct Catalog {
    large_objects: [u64; 2],
    extensions: BTreeMap<String, String>,
    database: BTreeMap<String, Value>,
}

struct DatabaseInventory {
    catalog: Catalog,
    rows: BTreeMap<(String, String), Option<u64>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DUMP AND RESTORE]

impl Snapshot<'_> {
    pub async fn hold<T, E>(port: NonZero<u16>, administrator: &SecretString, database: &str, read: impl for<'snapshot> AsyncFnOnce(Snapshot<'snapshot>) -> Result<T, E>) -> Result<T, E>
    where E: From<PostgresError> {
        let failed = query_error(ADMINISTRATOR, database);
        let mut connection = administer(port, administrator, database).await?;
        let outcome = async {
            let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await.map_err(&failed)?;
            let found = sqlx::query_as::<_, (String, jiff_sqlx::Timestamp, i64)>(
                "SELECT pg_catalog.pg_export_snapshot(), pg_catalog.transaction_timestamp(), (pg_catalog.pg_control_system()).system_identifier",
            )
            .fetch_one(&mut *transaction)
            .await
            .map_err(&failed);
            let outcome = match found {
                Ok((identity, captured, system)) => read(Snapshot { identity: &identity, captured: captured.to_jiff(), system: system.cast_unsigned() }).await,
                Err(source) => Err(E::from(source)),
            };
            let released = transaction.rollback().await.map_err(&failed);
            outcome.and_then(|value| released.map(|()| value).map_err(E::from))
        }
        .await;
        let closed = connection.close().await.map_err(failed);
        outcome.and_then(|value| closed.map(|()| value).map_err(E::from))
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
    let expected = administrator.tools.read(INVENTORY_FILE).await?.ok_or(RestoreError::NoInventory).map_err(PostgresError::from)?;
    administrator.psql(&[], &["-f", ROLES]).await?;
    let target = format!("--dbname={}", administrator.database);
    administrator.run("pg_restore", &[&target, "--create", "--no-owner", "--no-privileges", "--no-tablespaces", "--exit-on-error", DATABASE]).await?;
    let restored = ToolSession { database, ..administrator };
    let actual = restored.psql(INVENTORY.as_bytes(), &[]).await?;
    let verified = VerifiedRestore::compare(&expected, &actual).map_err(PostgresError::from)?;
    restored.run("pg_amcheck", &["--install-missing", "--heapallindexed", "--checkunique"]).await?;
    Ok(verified)
}

// --- [VERIFICATION]

impl VerifiedRestore {
    pub fn compare(source: &[u8], restored: &[u8]) -> Result<Self, RestoreError> {
        let inventories =
            Validated::from(DatabaseInventory::read(source, Side::Source)).map2(Validated::from(DatabaseInventory::read(restored, Side::Restored)), |expected, actual| (expected, actual));
        let (dumped, loaded) = inventories.ok().map_err(RestoreError::Different)?;
        let [dumped_objects, loaded_objects] = [&dumped, &loaded].map(|inventory| inventory.catalog.large_objects);
        let objects = (dumped_objects != loaded_objects).then_some(InventoryDifference::LargeObjects { expected: dumped_objects, actual: loaded_objects });
        let settings = differences(dumped.catalog.database.iter(), loaded.catalog.database.iter()).map(|(setting, expected, actual)| InventoryDifference::Setting {
            setting: setting.clone(),
            expected: expected.cloned(),
            actual: actual.cloned(),
        });
        let extensions = differences(dumped.catalog.extensions.iter(), loaded.catalog.extensions.iter()).map(|(name, expected, actual)| InventoryDifference::Extension {
            name: name.clone(),
            expected: expected.cloned(),
            actual: actual.cloned(),
        });
        let relations = differences(dumped.rows.iter(), loaded.rows.iter()).map(|((schema, relation), expected, actual)| InventoryDifference::Relation {
            schema: schema.clone(),
            relation: relation.clone(),
            expected: expected.into(),
            actual: actual.into(),
        });
        let found = objects.into_iter().chain(settings).chain(extensions).chain(relations).collect();
        NEVec::try_from_vec(found).map_or(Ok(()), |found| Err(RestoreError::Different(found)))?;
        let [large_objects, _] = loaded_objects;
        Ok(Self { relations: dumped.rows.len(), rows: dumped.rows.values().copied().flatten().map(u128::from).sum(), large_objects })
    }
}

impl DatabaseInventory {
    fn read(answer: &[u8], side: Side) -> Result<Self, InventoryDifference> {
        let undecoded = |source| InventoryDifference::Decode { side, source };
        let mut lines = answer.trim_ascii_end().split(|&byte| byte == b'\n');
        let catalog = decode(lines.next().filter(|line| !line.is_empty()).ok_or(InventoryDifference::Empty(side))?).map_err(undecoded)?;
        let mut rows = BTreeMap::new();
        for line in lines {
            let (schema, relation, count) = decode::<(String, String, Option<u64>)>(line).map_err(undecoded)?;
            match rows.entry((schema, relation)) {
                Entry::Vacant(row) => {
                    row.insert(count);
                }
                Entry::Occupied(row) => {
                    let (namespace, name) = row.key().clone();
                    return Err(InventoryDifference::Duplicate { side, schema: namespace, relation: name });
                }
            }
        }
        Ok(Self { catalog, rows })
    }
}

fn differences<'inventory, K: Ord + 'inventory, V: PartialEq + 'inventory>(
    source: impl Iterator<Item = (&'inventory K, &'inventory V)>,
    restored: impl Iterator<Item = (&'inventory K, &'inventory V)>,
) -> impl Iterator<Item = (&'inventory K, Option<&'inventory V>, Option<&'inventory V>)> {
    source.merge_join_by(restored, |(left, _), (right, _)| left.cmp(right)).filter_map(|entry| match entry {
        EitherOrBoth::Both((key, expected), (_, actual)) => (expected != actual).then_some((key, Some(expected), Some(actual))),
        EitherOrBoth::Left((key, expected)) => Some((key, Some(expected), None)),
        EitherOrBoth::Right((key, actual)) => Some((key, None, Some(actual))),
    })
}
