use core::{fmt, iter};
use std::collections::BTreeMap;

use itertools::{Either, EitherOrBoth, Itertools};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::errors::PostgresError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SNAPSHOT]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub database: String,
    pub captured: Timestamp,
    pub system: u64,
    pub image: String,
    pub settings: BTreeMap<String, String>,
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
    Sequence(String),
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
            Self::Sequence(name) => write!(out, "position of sequence {name}"),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl VerifiedRestore {
    pub fn compare(source: &[u8], restored: &[u8]) -> Result<Self, PostgresError> {
        let (dumped, loaded) = (Inventory::read("the source inventory", source)?, Inventory::read("the restored inventory", restored)?);
        let differences = dumped.objects.into_iter().merge_join_by(loaded.objects, |(left, _), (right, _)| left.cmp(right)).filter_map(|entry| {
            let (object, expected, actual) = match entry {
                EitherOrBoth::Both((object, expected), (_, actual)) => (object, Some(expected), Some(actual)),
                EitherOrBoth::Left((object, expected)) => (object, Some(expected), None),
                EitherOrBoth::Right((object, actual)) => (object, None, Some(actual)),
            };
            let is_reached = matches!(object, InventoryObject::Sequence(_)) && expected.as_ref().map(position) <= actual.as_ref().map(position);
            (expected != actual && !is_reached).then(|| InventoryDifference { object: object.to_string(), expected, actual })
        });
        NEVec::try_from_vec(differences.collect()).map_or(Ok(loaded.totals), |differences| Err(PostgresError::Restore(differences)))
    }
}

impl Inventory {
    fn read(source: &'static str, answer: &[u8]) -> Result<Self, PostgresError> {
        #[derive(Deserialize)]
        struct Catalog {
            large_objects: [u64; 2],
            extensions: BTreeMap<String, String>,
            database: BTreeMap<String, Value>,
            sequences: BTreeMap<String, (i64, bool)>,
        }
        let mut lines = answer.trim_ascii_end().split(|&byte| byte == b'\n');
        let Catalog { large_objects, extensions, database, sequences } = PostgresError::decode(source, lines.next().unwrap_or_default())?;
        let relations = lines.map(|line| PostgresError::decode::<(String, String, Option<u64>)>(source, line)).collect::<Result<Vec<_>, _>>()?;
        let totals = VerifiedRestore { relations: relations.len(), rows: relations.iter().filter_map(|(.., rows)| rows.map(u128::from)).sum(), large_objects: large_objects[0] };
        let objects = iter::once((InventoryObject::LargeObjects, Value::from(large_objects.to_vec())))
            .chain(extensions.into_iter().map(|(name, version)| (InventoryObject::Extension(name), version.into())))
            .chain(database.into_iter().map(|(name, value)| (InventoryObject::DatabaseSetting(name), value)))
            .chain(sequences.into_iter().map(|(name, (last, is_called))| (InventoryObject::Sequence(name), Value::from(vec![Value::from(last), is_called.into()]))))
            .chain(relations.into_iter().map(|(schema, relation, rows)| (InventoryObject::Relation(schema, relation), rows.into())))
            .collect();
        Ok(Self { objects, totals })
    }
}

fn value(held: Option<&Value>) -> impl fmt::Display { held.map_or(Either::Left("nothing"), Either::Right) }

fn position(held: &Value) -> Option<(i64, bool)> { held.get(0).and_then(Value::as_i64).zip(held.get(1).and_then(Value::as_bool)) }
