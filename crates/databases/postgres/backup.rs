use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::{As, Same, Seq};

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
    pub settings: BTreeMap<String, String> = BTreeMap::new(),
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub excluded: BTreeSet<ExcludedExtension> = BTreeSet::new(),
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inventory(#[serde(with = "As::<Seq<(Same, Same)>>")] pub BTreeMap<Object, Holding>);

impl Inventory {
    pub fn changes<'inventory>(&'inventory self, restored: &'inventory Self) -> impl Iterator<Item = InventoryDifference> + 'inventory {
        self.0.keys().merge(restored.0.keys()).dedup().filter_map(move |object| {
            let [expected, actual] = [self, restored].map(|inventory| inventory.0.get(object).unwrap_or(&Holding::Absent));
            (expected != actual).then(|| InventoryDifference { object: object.clone(), expected: expected.clone(), actual: actual.clone() })
        })
    }

    pub fn verify(&self, restored: &Self) -> Result<VerifiedRestore, PostgresError> {
        let (lost, changed) = self.changes(restored).filter(|difference| !difference.is_advance()).partition::<Vec<_>, _>(InventoryDifference::is_loss);
        NEVec::try_from_vec(lost).map_or(Ok(()), |lost| Err(PostgresError::Restore(lost)))?;
        let relations = restored.0.iter().filter(|(object, _)| matches!(object, Object::Table(_) | Object::MaterializedView(_)));
        Ok(VerifiedRestore {
            relations: relations.clone().count(),
            rows: relations.map(|(_, holding)| holding.rows()).sum(),
            large_objects: restored.0.get(&Object::LargeObjects).map_or_default(Holding::rows),
            changed,
            ..
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(untagged)]
pub enum Holding {
    #[display("nothing")]
    Absent,
    #[display("{rows} rows with checksum {contents}")]
    Rows {
        rows: u64,
        contents: String,
        #[serde(default, skip_serializing_if = "core::ops::Not::not")]
        is_supplied: bool,
    },
    #[display("{} {_0}", if *_1 { "after" } else { "at" })]
    Position(i64, bool),
    #[display("{_0}")]
    State(Value),
}

impl Holding {
    const fn rows(&self) -> u64 {
        match self {
            Self::Rows { rows, .. } => *rows,
            Self::Absent | Self::Position(..) | Self::State(_) => 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "InventoryObject"))]
#[serde(tag = "kind", content = "name", rename_all = "kebab-case")]
pub enum Object {
    #[display("large objects")]
    LargeObjects,
    #[display("database setting {_0}")]
    Locale(String),
    #[display("position of sequence {_0}")]
    Sequence(String),
    #[display("table {_0}")]
    Table(String),
    #[display("extension {_0}")]
    Extension(String),
    #[display("materialized view {_0}")]
    MaterializedView(String),
    #[display("subscription {_0}")]
    Subscription(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[display("{object}: {expected} in the source, {actual} in the database")]
pub struct InventoryDifference {
    pub object: Object,
    #[cfg_attr(feature = "schema", schemars(with = "Value"))]
    pub expected: Holding,
    #[cfg_attr(feature = "schema", schemars(with = "Value"))]
    pub actual: Holding,
}

impl InventoryDifference {
    fn is_advance(&self) -> bool {
        matches!((&self.expected, &self.actual), (Holding::Position(captured, was_called), Holding::Position(last, is_called)) if (captured, was_called) < (last, is_called))
    }

    fn is_loss(&self) -> bool {
        match self.object {
            Object::LargeObjects | Object::Locale(_) | Object::Sequence(_) => true,
            Object::Table(_) => ![&self.expected, &self.actual].into_iter().any(|holding| matches!(holding, Holding::Rows { is_supplied: true, .. })),
            Object::Extension(_) | Object::MaterializedView(_) | Object::Subscription(_) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct VerifiedRestore {
    pub relations: usize,
    pub rows: u64,
    pub large_objects: u64,
    pub changed: Vec<InventoryDifference>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub excluded: BTreeSet<ExcludedExtension> = BTreeSet::new(),
}
