use core::fmt;
use std::collections::BTreeMap;

use itertools::{EitherOrBoth, Itertools};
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
    pub large_objects: BTreeMap<String, u64>,
    pub locale: BTreeMap<String, Option<String>>,
    pub sequences: BTreeMap<String, (i64, bool)>,
    pub relations: BTreeMap<String, u64>,
    pub extensions: BTreeMap<String, (String, Option<String>)>,
    pub views: BTreeMap<String, bool>,
    pub subscriptions: BTreeMap<String, Option<String>>,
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
        let lost = [
            differences("large object", &self.large_objects, &restored.large_objects),
            differences("database setting", &self.locale, &restored.locale),
            differences("position of sequence", &self.sequences, &reached),
            differences("rows of", &self.relations, &restored.relations),
        ];
        NEVec::try_from_vec(lost.concat()).map_or(Ok(()), |differences| Err(PostgresError::Restore(differences)))?;
        let changed = [
            differences("extension", &self.extensions, &restored.extensions),
            differences("materialized view", &self.views, &restored.views),
            differences("subscription", &self.subscriptions, &restored.subscriptions),
        ];
        Ok(VerifiedRestore {
            relations: restored.relations.len() + restored.views.len(),
            rows: restored.relations.values().copied().map(u128::from).sum(),
            large_objects: restored.large_objects.values().copied().next().unwrap_or_default(),
            changed: changed.concat(),
        })
    }
}

fn differences<T: PartialEq + Serialize>(kind: &str, source: &BTreeMap<String, T>, restored: &BTreeMap<String, T>) -> Vec<InventoryDifference> {
    let joined = source.iter().merge_join_by(restored, |(left, _), (right, _)| left.cmp(right)).map(|entry| match entry {
        EitherOrBoth::Both((name, expected), (_, actual)) => (name, Some(expected), Some(actual)),
        EitherOrBoth::Left((name, expected)) => (name, Some(expected), None),
        EitherOrBoth::Right((name, actual)) => (name, None, Some(actual)),
    });
    let differing = joined.filter(|(_, expected, actual)| expected != actual);
    differing.map(|(name, expected, actual)| InventoryDifference { object: format!("{kind} {name}"), expected: json!(expected), actual: json!(actual) }).collect()
}
