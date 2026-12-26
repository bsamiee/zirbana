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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inventory {
    pub large_objects: LargeObjects,
    pub locale: BTreeMap<String, Option<String>>,
    pub sequences: BTreeMap<String, (i64, bool)>,
    #[serde(default)]
    pub relations: BTreeMap<String, u64>,
    #[serde(default)]
    pub contents: BTreeMap<String, String>,
    #[serde(default)]
    pub supplied: BTreeSet<String>,
    pub extensions: BTreeMap<String, BTreeMap<String, Option<String>>>,
    pub views: BTreeMap<String, BTreeMap<String, bool>>,
    pub subscriptions: BTreeMap<String, BTreeMap<String, Option<String>>>,
}

impl Inventory {
    pub fn changes<'inventory>(&'inventory self, restored: &'inventory Self) -> impl Iterator<Item = InventoryDifference> + 'inventory {
        chain!(
            differences("large object", &self.large_objects.entries(), &restored.large_objects.entries()).collect::<Vec<_>>().into_iter(),
            differences("database setting", &self.locale, &restored.locale),
            differences("position of sequence", &self.sequences, &restored.sequences),
            differences("rows of", &self.relations, &restored.relations),
            differences("contents of", &self.contents, &restored.contents),
            differences("extension", &self.extensions, &restored.extensions),
            differences("materialized view", &self.views, &restored.views),
            differences("subscription", &self.subscriptions, &restored.subscriptions),
        )
    }

    pub fn verify(&self, restored: &Self) -> Result<VerifiedRestore, PostgresError> {
        let sequences = restored.sequences.iter().map(|(name, &position)| (name.clone(), self.sequences.get(name).map_or(position, |&expected| expected.min(position)))).collect();
        let [expected_objects, objects] = [self, restored].map(|inventory| inventory.large_objects.entries());
        let [(expected_supplied, expected), (supplied, rows)] =
            [self, restored].map(|inventory| inventory.relations.iter().partition::<BTreeMap<_, _>, _>(|(name, _)| inventory.supplied.contains(*name)));
        let [(expected_extension_contents, expected_contents), (extension_contents, contents)] =
            [self, restored].map(|inventory| inventory.contents.iter().partition::<BTreeMap<_, _>, _>(|(name, _)| inventory.supplied.contains(*name)));
        let lost = chain!(
            differences("large object", &expected_objects, &objects),
            differences("database setting", &self.locale, &restored.locale),
            differences("position of sequence", &self.sequences, &sequences),
            differences("rows of", &expected, &rows),
            differences("contents of", &expected_contents, &contents),
        );
        NEVec::try_from_vec(lost.collect()).map_or(Ok(()), |differences| Err(PostgresError::Restore(differences)))?;
        Ok(VerifiedRestore {
            relations: restored.relations.len() + restored.views.len(),
            rows: restored.relations.values().copied().map(u128::from).sum(),
            large_objects: restored.large_objects.count,
            changed: chain!(
                differences("extension", &self.extensions, &restored.extensions),
                differences("extension rows of", &expected_supplied, &supplied),
                differences("extension contents of", &expected_extension_contents, &extension_contents),
                differences("materialized view", &self.views, &restored.views),
                differences("subscription", &self.subscriptions, &restored.subscriptions),
            )
            .collect(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LargeObjects {
    pub count: u64,
    pub bytes: u64,
}

impl LargeObjects {
    fn entries(self) -> BTreeMap<&'static str, u64> { BTreeMap::from([("bytes", self.bytes), ("count", self.count)]) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct VerifiedRestore {
    pub relations: usize,
    pub rows: u128,
    pub large_objects: u64,
    pub changed: Vec<InventoryDifference>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn differences<'inventory, K: Ord + fmt::Display, T: PartialEq + Serialize>(
    kind: &'inventory str,
    source: &'inventory BTreeMap<K, T>,
    restored: &'inventory BTreeMap<K, T>,
) -> impl Iterator<Item = InventoryDifference> {
    let entries = source.iter().merge_join_by(restored, |(left, _), (right, _)| left.cmp(right)).map(|entry| match entry {
        EitherOrBoth::Left((name, expected)) => (name, Some(expected), None),
        EitherOrBoth::Right((name, actual)) => (name, None, Some(actual)),
        EitherOrBoth::Both((name, expected), (_, actual)) => (name, Some(expected), Some(actual)),
    });
    entries.filter(|(_, expected, actual)| expected != actual).map(move |(name, expected, actual)| InventoryDifference {
        object: format!("{kind} {name}"),
        expected: json!(expected),
        actual: json!(actual),
    })
}
