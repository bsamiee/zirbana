use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{EitherOrBoth, Itertools, chain};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::errors::PostgresError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Snapshot {
    pub database: String,
    #[cfg_attr(feature = "schema", schemars(with = "String", extend("format" = "date-time")))]
    pub captured: Timestamp,
    pub system: u64,
    pub image: String,
    pub settings: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub excluded: BTreeSet<ExcludedExtension>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ExcludedExtension {
    pub name: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub tables: BTreeSet<String>,
}

impl fmt::Display for ExcludedExtension {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, version, tables } = self;
        write!(out, "extension {name} {version}")?;
        tables.first().map_or(Ok(()), |_| write!(out, " and its rows in {}", tables.iter().format(", ")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inventory {
    pub large_objects: LargeObjects,
    pub locale: BTreeMap<String, Option<String>>,
    pub sequences: BTreeMap<String, (i64, bool)>,
    #[serde(default)]
    pub relations: BTreeMap<String, (u64, String)>,
    #[serde(default)]
    pub supplied: BTreeSet<String>,
    pub extensions: BTreeMap<String, BTreeMap<String, Option<String>>>,
    pub views: BTreeMap<String, BTreeMap<String, bool>>,
    pub subscriptions: BTreeMap<String, BTreeMap<String, Option<String>>>,
}

impl Inventory {
    pub fn changes<'inventory>(&'inventory self, restored: &'inventory Self) -> impl Iterator<Item = InventoryDifference> + 'inventory {
        let relations = paired(&self.relations, &restored.relations).filter_map(move |(table, relations)| {
            let is_supplied = self.supplied.contains(table) || restored.supplied.contains(table);
            let [counted, compared]: [fn(String) -> Object; 2] = if is_supplied { [Object::ExtensionTable, Object::ExtensionTable] } else { [Object::Table, Object::Contents] };
            let [(expected_rows, expected_contents), (rows, contents)] = relations.map(|relation| relation.map(|(rows, contents)| (rows, contents)).unzip());
            InventoryDifference::between(counted(table.clone()), expected_rows, rows).or_else(|| InventoryDifference::between(compared(table.clone()), expected_contents, contents))
        });
        chain!(
            InventoryDifference::between(Object::LargeObjects, Some(&self.large_objects), Some(&restored.large_objects)),
            differences(&self.locale, &restored.locale, Object::Locale),
            differences(&self.sequences, &restored.sequences, Object::Sequence),
            relations,
            differences(&self.extensions, &restored.extensions, Object::Extension),
            differences(&self.views, &restored.views, Object::MaterializedView),
            differences(&self.subscriptions, &restored.subscriptions, Object::Subscription),
        )
    }

    pub fn verify(&self, restored: &Self) -> Result<VerifiedRestore, PostgresError> {
        let has_advanced = |name: &String| self.sequences.get(name).zip(restored.sequences.get(name)).is_some_and(|(captured, position)| position > captured);
        let is_ahead = |object: &Object| matches!(object, Object::Sequence(name) if has_advanced(name));
        let (lost, changed) = self.changes(restored).filter(|difference| !is_ahead(&difference.object)).partition::<Vec<_>, _>(|difference| difference.object.is_data());
        NEVec::try_from_vec(lost).map_or(Ok(()), |lost| Err(PostgresError::Restore(lost)))?;
        Ok(VerifiedRestore {
            relations: restored.relations.len() + restored.views.len(),
            rows: restored.relations.values().map(|&(rows, _)| u128::from(rows)).sum(),
            large_objects: restored.large_objects.count,
            changed,
            excluded: BTreeSet::new(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LargeObjects {
    pub count: u64,
    pub bytes: u64,
    pub contents: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "InventoryObject"))]
#[serde(tag = "kind", content = "name", rename_all = "kebab-case")]
pub enum Object {
    #[display("large objects")]
    LargeObjects,
    #[display("database setting {_0}")]
    Locale(String),
    #[display("position of sequence {_0}")]
    Sequence(String),
    #[display("rows of {_0}")]
    Table(String),
    #[display("contents of {_0}")]
    Contents(String),
    #[display("extension rows of {_0}")]
    ExtensionTable(String),
    #[display("extension {_0}")]
    Extension(String),
    #[display("materialized view {_0}")]
    MaterializedView(String),
    #[display("subscription {_0}")]
    Subscription(String),
}

impl Object {
    const fn is_data(&self) -> bool {
        match self {
            Self::LargeObjects | Self::Locale(_) | Self::Sequence(_) | Self::Table(_) | Self::Contents(_) => true,
            Self::ExtensionTable(_) | Self::Extension(_) | Self::MaterializedView(_) | Self::Subscription(_) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InventoryDifference {
    pub object: Object,
    pub expected: Value,
    pub actual: Value,
}

impl InventoryDifference {
    fn between<T: PartialEq + Serialize>(object: Object, expected: Option<&T>, actual: Option<&T>) -> Option<Self> {
        (expected != actual).then(|| Self { object, expected: json!(expected), actual: json!(actual) })
    }
}

impl fmt::Display for InventoryDifference {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { object, expected, actual } = self;
        let [expected, actual] = [expected, actual].map(|value| {
            fmt::from_fn(move |text| match value {
                Value::Null => text.write_str("nothing"),
                _ => write!(text, "{value}"),
            })
        });
        write!(out, "{object}: {actual} after the restore, {expected} in the source")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct VerifiedRestore {
    pub relations: usize,
    pub rows: u128,
    pub large_objects: u64,
    pub changed: Vec<InventoryDifference>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub excluded: BTreeSet<ExcludedExtension>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn differences<'entry, T: PartialEq + Serialize>(
    source: &'entry BTreeMap<String, T>,
    restored: &'entry BTreeMap<String, T>,
    object: impl Fn(String) -> Object,
) -> impl Iterator<Item = InventoryDifference> {
    paired(source, restored).filter_map(move |(name, [expected, actual])| InventoryDifference::between(object(name.clone()), expected, actual))
}

fn paired<'entry, T>(source: &'entry BTreeMap<String, T>, restored: &'entry BTreeMap<String, T>) -> impl Iterator<Item = (&'entry String, [Option<&'entry T>; 2])> {
    source.iter().merge_join_by(restored, |(name, _), (other, _)| name.cmp(other)).map(|entry| match entry {
        EitherOrBoth::Left((name, expected)) => (name, [Some(expected), None]),
        EitherOrBoth::Right((name, actual)) => (name, [None, Some(actual)]),
        EitherOrBoth::Both((name, expected), (_, actual)) => (name, [Some(expected), Some(actual)]),
    })
}
