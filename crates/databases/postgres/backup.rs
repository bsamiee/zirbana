use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::errors::PostgresError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub database: String,
    pub captured: Timestamp,
    pub system: u64,
    pub image: String,
    pub settings: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inventory {
    pub large_objects: LargeObjects,
    pub locale: BTreeMap<String, Option<String>>,
    pub sequences: BTreeMap<String, (i64, bool)>,
    pub relations: BTreeMap<String, u64>,
    #[serde(default)]
    pub partitions: BTreeMap<String, String>,
    #[serde(default)]
    pub supplied: BTreeSet<String>,
    pub extensions: BTreeMap<String, (String, Option<String>)>,
    pub views: BTreeMap<String, bool>,
    pub subscriptions: BTreeMap<String, Option<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LargeObjects {
    pub count: u64,
    pub bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InventoryDifference {
    pub object: String,
    pub expected: Value,
    pub actual: Value,
}

impl fmt::Display for InventoryDifference {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "restored {} holds {}, and its source {}", self.object, self.actual, self.expected) }
}

#[derive(Debug, Serialize)]
pub struct VerifiedRestore {
    pub relations: usize,
    pub rows: u128,
    pub large_objects: u64,
    pub changed: Vec<InventoryDifference>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Inventory {
    pub fn verify(&self, restored: &Self) -> Result<VerifiedRestore, PostgresError> {
        let reached = restored.sequences.iter().map(|(name, &held)| (name.clone(), self.sequences.get(name).copied().filter(|expected| *expected <= held).unwrap_or(held))).collect();
        let measured = |held: &LargeObjects| BTreeMap::from([("count".to_owned(), Some(held.count)), ("bytes".to_owned(), self.large_objects.bytes.and(held.bytes))]);
        let ([expected_supplied, expected], [supplied, rows]) = (restored.counted(self), restored.counted(restored));
        let lost = [
            differences("large object", &measured(&self.large_objects), &measured(&restored.large_objects)),
            differences("database setting", &self.locale, &restored.locale),
            differences("position of sequence", &self.sequences, &reached),
            differences("rows of", &expected, &rows),
        ];
        NEVec::try_from_vec(lost.concat()).map_or(Ok(()), |differences| Err(PostgresError::Restore(differences)))?;
        let changed = [
            differences("extension", &self.extensions, &restored.extensions),
            differences("extension rows of", &expected_supplied, &supplied),
            differences("materialized view", &self.views, &restored.views),
            differences("subscription", &self.subscriptions, &restored.subscriptions),
        ];
        Ok(VerifiedRestore {
            relations: restored.relations.len() + restored.views.len(),
            rows: restored.relations.values().copied().map(u128::from).sum(),
            large_objects: restored.large_objects.count,
            changed: changed.concat(),
        })
    }

    fn counted(&self, source: &Self) -> [BTreeMap<String, u64>; 2] {
        let rows = source.relations.iter().map(|(name, &rows)| (self.partitions.get(name).unwrap_or(name), rows)).into_grouping_map().sum();
        rows.into_iter().map(|(name, rows)| (name.clone(), rows)).partition::<BTreeMap<_, _>, _>(|(name, _)| self.supplied.contains(name)).into()
    }
}

fn differences<T: PartialEq + Serialize>(kind: &str, source: &BTreeMap<String, T>, restored: &BTreeMap<String, T>) -> Vec<InventoryDifference> {
    let compared = source.keys().merge(restored.keys()).dedup().map(|name| (name, source.get(name), restored.get(name)));
    let differing = compared.filter(|(_, expected, actual)| expected != actual);
    differing.map(|(name, expected, actual)| InventoryDifference { object: format!("{kind} {name}"), expected: json!(expected), actual: json!(actual) }).collect()
}
