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
    #[serde(default)]
    pub relations: BTreeMap<String, u64>,
    #[serde(default)]
    pub supplied: BTreeSet<String>,
    pub extensions: BTreeMap<String, (String, Option<String>)>,
    pub views: BTreeMap<String, bool>,
    pub subscriptions: BTreeMap<String, Option<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LargeObjects {
    pub count: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InventoryDifference {
    pub object: String,
    pub expected: Value,
    pub actual: Value,
}

impl fmt::Display for InventoryDifference {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { object, expected, actual } = self;
        let [expected, actual] = [expected, actual].map(|held| {
            fmt::from_fn(move |text| match held {
                Value::Null => text.write_str("nothing"),
                _ => write!(text, "{held}"),
            })
        });
        write!(out, "restored {object} holds {actual}, and its source {expected}")
    }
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
        let reached = restored.sequences.iter().map(|(name, &held)| (name.clone(), self.sequences.get(name).map_or(held, |&expected| expected.min(held)))).collect();
        let [expected_objects, objects] = [self, restored].map(|held| BTreeMap::from([("bytes", held.large_objects.bytes), ("count", held.large_objects.count)]));
        let is_supplied = |&(name, _): &(&String, &u64)| restored.supplied.contains(name);
        let [(expected_supplied, expected), (supplied, rows)] = [self, restored].map(|held| held.relations.iter().partition::<BTreeMap<_, _>, _>(is_supplied));
        let lost = [
            differences("large object", &expected_objects, &objects, |count| json!(count)),
            differences("database setting", &self.locale, &restored.locale, |setting| json!(setting)),
            differences("position of sequence", &self.sequences, &reached, |position| json!(position)),
            differences("rows of", &expected, &rows, |count| json!(count)),
        ];
        NEVec::try_from_vec(lost.concat()).map_or(Ok(()), |differences| Err(PostgresError::Restore(differences)))?;
        let changed = [
            differences("extension", &self.extensions, &restored.extensions, |(version, definition)| json!({ "version": version, "definition": definition })),
            differences("extension rows of", &expected_supplied, &supplied, |count| json!(count)),
            differences("materialized view", &self.views, &restored.views, |populated| json!({ "populated": populated })),
            differences("subscription", &self.subscriptions, &restored.subscriptions, |slot| json!({ "slot": slot })),
        ];
        Ok(VerifiedRestore {
            relations: restored.relations.len() + restored.views.len(),
            rows: restored.relations.values().copied().map(u128::from).sum(),
            large_objects: restored.large_objects.count,
            changed: changed.concat(),
        })
    }
}

fn differences<K: Ord + fmt::Display, T: PartialEq>(kind: &str, source: &BTreeMap<K, T>, restored: &BTreeMap<K, T>, stated: impl Fn(&T) -> Value) -> Vec<InventoryDifference> {
    let compared = source.keys().merge(restored.keys()).dedup().map(|name| (name, source.get(name), restored.get(name)));
    let differing = compared.filter(|(_, expected, actual)| expected != actual);
    differing.map(|(name, expected, actual)| InventoryDifference { object: format!("{kind} {name}"), expected: expected.map_or_default(&stated), actual: actual.map_or_default(&stated) }).collect()
}
