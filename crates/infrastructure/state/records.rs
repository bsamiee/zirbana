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

    pub fn is_empty(&self) -> bool { self.values.is_empty() }

    pub const fn version(&self) -> u64 { self.version }

    pub fn basis(&self) -> Result<BTreeMap<A, Fingerprint>, serde_json::Error> { self.iter().map(|(address, value)| Ok((address.clone(), Fingerprint::of(value)?))).collect() }

    pub fn within(&self, scope: &Scope) -> Self {
        let mut values = self.values.clone();
        self.values.keys().filter(|address| !scope.covers(address)).for_each(|address| _ = values.remove_mut(address));
        Self { values, version: self.version }
    }

    pub(crate) fn narrowed(&self, scope: &Scope) -> Self { Self { version: self.version + 1, ..self.within(scope) } }

    pub fn addresses(&self) -> impl Iterator<Item = &A> { self.values.keys() }

    pub fn renamed(&self, moved: impl Fn(&A) -> A, mut rewritten: impl FnMut(&V) -> V) -> Result<Self, StateFailure> {
        let mut destinations = BTreeSet::new();
        self.addresses().try_for_each(|address| {
            let next = moved(address);
            (moved(&next) == next && destinations.insert(next.clone())).ok_or_else(|| StateFailure::conflict(&next, "does not have a unique, stable address after the rename"))
        })?;
        let values = self.iter().map(|(address, value)| (moved(address), Arc::new(rewritten(value)))).collect();
        Ok(Self { values, version: self.version })
    }

    pub(crate) fn replayed<'log>(mut self, changes: impl IntoIterator<Item = &'log Change<A, V>>) -> Self {
        changes.into_iter().for_each(|change| self.apply(change));
        self
    }

    pub(crate) fn changes(&self) -> Vec<Change<A, V>> { self.values.iter().map(|(address, value)| Change(address.clone(), Some(Arc::clone(value)))).collect() }

    fn apply(&mut self, Change(address, value): &Change<A, V>) {
        self.version += 1;
        match value {
            Some(value) => self.values.insert_mut(address.clone(), Arc::clone(value)),
            None => _ = self.values.remove_mut(address),
        }
    }

    fn holds(&self, address: &A, value: Option<&Arc<V>>) -> Result<bool, serde_json::Error> {
        match (self.values.get(address), value) {
            (Some(current), Some(next)) => equivalent_values(current, next),
            (current, next) => Ok(current.is_none() && next.is_none()),
        }
    }
}

// --- [CHANGES]

#[derive(Debug, Serialize, Deserialize)]
#[serde(bound = "A: Address, V: Value")]
pub(crate) struct Change<A, V>(A, Option<Arc<V>>);

#[derive(Debug, derive_more::Deref)]
pub struct Draft<'claim, A, V> {
    #[deref]
    pub(crate) state: Snapshot<A, V>,
    pub(crate) changes: Vec<Change<A, V>>,
    pub(crate) scope: &'claim Scope,
}

impl<A: Address, V: Value> Draft<'_, A, V> {
    pub fn set(&mut self, address: A, value: Option<V>) -> Result<(), StateFailure> { self.record([(address, value.map(Arc::new))]) }

    pub fn replace(&mut self, next: &Snapshot<A, V>) -> Result<(), StateFailure> {
        let addresses = self.values.keys().merge(next.values.keys()).dedup();
        let values = addresses.map(|address| (address.clone(), next.values.get(address).cloned())).collect::<Vec<_>>();
        self.record(values)
    }

    fn record(&mut self, values: impl IntoIterator<Item = (A, Option<Arc<V>>)>) -> Result<(), StateFailure> {
        let differing = values.into_iter().map(|(address, value)| Ok((!self.holds(&address, value.as_ref())?).then_some(Change(address, value))));
        let changes = differing.filter_map(Result::transpose).collect::<Result<Vec<_>, serde_json::Error>>()?;
        changes.iter().find(|Change(address, _)| !self.scope.writes(address)).map_or(Ok(()), |Change(address, _)| Err(StateFailure::unclaimed(address)))?;
        changes.iter().for_each(|change| self.state.apply(change));
        self.changes.extend(changes);
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn equivalent_values<T: Serialize>(current: &Arc<T>, next: &Arc<T>) -> Result<bool, serde_json::Error> { Ok(Arc::ptr_eq(current, next) || Fingerprint::of(current)? == Fingerprint::of(next)?) }
