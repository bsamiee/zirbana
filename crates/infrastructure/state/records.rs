use core::fmt::{Debug, Display};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use itertools::Itertools;
use jiff::Timestamp;
use rpds::RedBlackTreeMapSync;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer, ser};
use serde_json::value::RawValue;
use serde_with::{hex::Hex, serde_as};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::errors::StateFailure;
use crate::scope::Scope;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ADDRESSES_AND_VALUES]

pub trait Value: Debug + DeserializeOwned + Send + Serialize + Sync + 'static {}

impl<T: Debug + DeserializeOwned + Send + Serialize + Sync + 'static> Value for T {}

pub trait Address: Clone + Display + Ord + Value {}

impl<T: Clone + Display + Ord + Value> Address for T {}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub(crate) struct RawAddress(String);

impl Serialize for RawAddress {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { RawValue::from_string(self.0.clone()).map_err(ser::Error::custom)?.serialize(serializer) }
}

impl<'de> Deserialize<'de> for RawAddress {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut address = serde_json::Value::deserialize(deserializer)?;
        address.sort_all_objects();
        Ok(Self(address.to_string()))
    }
}

#[serde_as]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(transparent)]
#[display("{}", hex::encode(_0))]
pub struct Fingerprint(
    #[schemars(with = "String")]
    #[serde_as(as = "Hex")]
    [u8; 32],
);

impl Fingerprint {
    pub fn of(value: &impl Serialize) -> Result<Self, serde_json::Error> {
        let mut contents = serde_json::to_value(value)?;
        contents.sort_all_objects();
        serde_json::to_vec(&contents).map(|bytes| Self(Sha256::digest(&bytes).0))
    }
}

// --- [REVISIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[display("{at}/{id}")]
pub struct Revision {
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub id: Uuid,
}

impl Revision {
    pub fn new(at: Timestamp) -> Self { Self { at, id: Uuid::new_v4() } }
}

// --- [SNAPSHOTS]

#[derive(Debug)]
pub struct Snapshot<A, V> {
    values: RedBlackTreeMapSync<A, Arc<V>>,
    version: u64,
}

impl<A: Address, V> Clone for Snapshot<A, V> {
    fn clone(&self) -> Self { Self { values: self.values.clone(), version: self.version } }
}

impl<A: Address, V> Default for Snapshot<A, V> {
    fn default() -> Self { Self { values: RedBlackTreeMapSync::new_sync(), version: 0 } }
}

impl<A: Address, V: Value> Snapshot<A, V> {
    pub fn get(&self, address: &A) -> Option<&V> { self.values.get(address).map(AsRef::as_ref) }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&A, &V)> { self.values.iter().map(|(address, value)| (address, value.as_ref())) }

    pub fn addresses(&self) -> impl Iterator<Item = &A> { self.values.keys() }

    pub fn is_empty(&self) -> bool { self.values.is_empty() }

    pub const fn version(&self) -> u64 { self.version }

    pub fn basis(&self) -> Result<BTreeMap<A, Fingerprint>, serde_json::Error> { self.iter().map(|(address, value)| Ok((address.clone(), Fingerprint::of(value)?))).collect() }

    pub fn within(&self, scope: &Scope) -> Self {
        let mut within = self.clone();
        within.retain(|address, _| scope.covers(address));
        within
    }

    pub fn renamed(&self, moved: impl Fn(&A) -> A, mut rewritten: impl FnMut(&V) -> V) -> Result<Self, StateFailure> {
        let mut destinations = BTreeSet::new();
        self.addresses().try_for_each(|address| {
            let next = moved(address);
            (moved(&next) == next && destinations.insert(next.clone())).ok_or_else(|| StateFailure::conflict(&next, "does not have a unique, stable address after the rename"))
        })?;
        let values = self.iter().map(|(address, value)| (moved(address), Arc::new(rewritten(value)))).collect();
        Ok(Self { values, version: self.version })
    }

    // --- [CHANGES]

    pub fn set(&mut self, address: A, value: Option<V>) { self.apply(Change(address, value.map(Arc::new))); }

    pub fn retain(&mut self, is_kept: impl Fn(&A, &V) -> bool) {
        let left = self.iter().filter(|(address, value)| !is_kept(address, value)).map(|(address, _)| address.clone()).collect::<Vec<_>>();
        left.into_iter().for_each(|address| self.apply(Change(address, None)));
    }

    pub(crate) fn apply(&mut self, Change(address, value): Change<A, V>) {
        self.version += 1;
        match value {
            Some(value) => self.values.insert_mut(address, value),
            None => _ = self.values.remove_mut(&address),
        }
    }

    pub(crate) fn following(self, former: &Self) -> Self { Self { version: former.version + 1, ..self } }

    pub(crate) fn changes_since(&self, former: &Self) -> Result<Vec<Change<A, V>>, serde_json::Error> {
        let is_equal = |(current, next): (&Arc<V>, &Arc<V>)| Ok::<_, serde_json::Error>(Arc::ptr_eq(current, next) || Fingerprint::of(current)? == Fingerprint::of(next)?);
        let changes = former.values.keys().merge(self.values.keys()).dedup().map(|address| {
            let (current, next) = (former.values.get(address), self.values.get(address));
            Ok((!current.zip(next).map_or(Ok(false), is_equal)?).then(|| Change(address.clone(), next.cloned())))
        });
        changes.filter_map(Result::transpose).collect()
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(bound = "A: Address, V: Value")]
pub(crate) struct Change<A, V>(pub A, pub Option<Arc<V>>);
