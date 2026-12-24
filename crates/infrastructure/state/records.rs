use core::fmt::{Debug, Display};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use hmac_sha256::Hash;
use jiff::Timestamp;
use rpds::{RedBlackTreeMapSync, VectorSync};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::hex::Hex;
use serde_with::serde_as;
use uuid::Uuid;

use crate::claim::{Scope, within};
use crate::errors::StateFailure;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONTENTS]

pub trait Value: Debug + DeserializeOwned + Send + Serialize + Sync + 'static {}

impl<T: Debug + DeserializeOwned + Send + Serialize + Sync + 'static> Value for T {}

pub trait Address: Clone + Display + Ord + Value {}

impl<T: Clone + Display + Ord + Value> Address for T {}

#[serde_as]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display)]
#[serde(transparent)]
#[display("{}", hex::encode(_0))]
pub struct Fingerprint(#[serde_as(as = "Hex")] [u8; 32]);

impl Fingerprint {
    pub fn of(value: &impl Serialize) -> Result<Self, serde_json::Error> {
        let mut contents = serde_json::to_value(value)?;
        contents.sort_all_objects();
        serde_json::to_vec(&contents).map(|bytes| Self(Hash::hash(&bytes)))
    }
}

// --- [RELEASES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("{at}/{id}")]
pub struct Revision {
    pub at: Timestamp,
    pub id: Uuid,
}

impl Revision {
    #[must_use]
    pub fn new(at: Timestamp) -> Self { Self { at, id: Uuid::new_v4() } }
}

#[serde_as]
#[derive(Debug, Serialize, Deserialize)]
#[serde(bound = "A: Address, V: Value", deny_unknown_fields)]
pub struct Release<A, V> {
    pub revision: Revision,
    pub addresses: BTreeSet<A>,
    #[serde_as(as = "Vec<(_, _)>")]
    pub values: BTreeMap<A, Arc<V>>,
}

impl<A: Address, V> Release<A, V> {
    #[must_use]
    pub fn covers(&self, address: &A) -> bool { within(&self.addresses, address) }
}

// --- [SNAPSHOTS]

#[derive(Debug)]
pub struct Snapshot<A, V> {
    values: RedBlackTreeMapSync<A, Arc<V>>,
    releases: VectorSync<Arc<Release<A, V>>>,
}

impl<A: Address, V> Clone for Snapshot<A, V> {
    fn clone(&self) -> Self { Self { values: self.values.clone(), releases: self.releases.clone() } }
}

impl<A: Address, V> Default for Snapshot<A, V> {
    fn default() -> Self { Self { values: RedBlackTreeMapSync::new_sync(), releases: VectorSync::new_sync() } }
}

impl<A: Address, V: Value> Snapshot<A, V> {
    #[must_use]
    pub fn get(&self, address: &A) -> Option<&V> { self.values.get(address).map(AsRef::as_ref) }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&A, &V)> { self.values.iter().map(|(address, value)| (address, value.as_ref())) }

    #[must_use]
    pub fn is_empty(&self) -> bool { self.values.is_empty() && self.releases.is_empty() }

    pub fn releases(&self) -> impl DoubleEndedIterator<Item = &Release<A, V>> { self.releases.iter().rev().map(AsRef::as_ref) }

    #[must_use]
    pub fn applied(&self, address: &A) -> Option<&Release<A, V>> { self.releases().find(|release| release.covers(address)) }

    pub fn basis(&self) -> Result<BTreeMap<A, Fingerprint>, serde_json::Error> { self.iter().map(|(address, value)| Ok((address.clone(), Fingerprint::of(value)?))).collect() }

    #[must_use]
    pub fn within(&self, scope: &Scope) -> Self {
        let values = self.values.iter().filter(|(address, _)| scope.covers(address)).map(|(address, value)| (address.clone(), Arc::clone(value))).collect();
        let releases = self.releases.iter().filter(|release| release.addresses.iter().any(|address| scope.meets(address))).cloned().collect();
        Self { values, releases }
    }

    pub(crate) fn replay(changes: impl IntoIterator<Item = Change<A, V>>) -> Self {
        changes.into_iter().fold(Self::default(), |mut state, change| {
            state.apply(change);
            state
        })
    }

    pub(crate) fn changes(&self) -> Vec<Change<A, V>> {
        let values = self.values.iter().map(|(address, value)| Change::Set(address.clone(), Some(Arc::clone(value))));
        values.chain(self.releases.iter().cloned().map(Change::Released)).collect()
    }

    fn apply(&mut self, change: Change<A, V>) {
        match change {
            Change::Set(address, Some(value)) => self.values.insert_mut(address, value),
            Change::Set(address, None) => _ = self.values.remove_mut(&address),
            Change::Released(release) => self.releases.push_back_mut(release),
            Change::Forgotten(revision) => self.releases = self.releases.iter().filter(|release| release.revision != revision).cloned().collect(),
        }
    }
}

// --- [CHANGES]

#[derive(Debug, Serialize, Deserialize)]
#[serde(bound = "A: Address, V: Value", rename_all = "kebab-case")]
pub(crate) enum Change<A, V> {
    Set(A, Option<Arc<V>>),
    Released(Arc<Release<A, V>>),
    Forgotten(Revision),
}

impl<A: Clone, V> Clone for Change<A, V> {
    fn clone(&self) -> Self {
        match self {
            Self::Set(address, value) => Self::Set(address.clone(), value.clone()),
            Self::Released(release) => Self::Released(Arc::clone(release)),
            Self::Forgotten(revision) => Self::Forgotten(*revision),
        }
    }
}

#[derive(Debug, derive_more::Deref)]
pub struct Draft<'claim, A, V> {
    #[deref]
    pub(crate) state: Snapshot<A, V>,
    pub(crate) changes: Vec<Change<A, V>>,
    pub(crate) scope: &'claim Scope,
}

impl<A: Address, V: Value> Draft<'_, A, V> {
    pub fn set(&mut self, address: A, value: Option<V>) -> Result<(), StateFailure> {
        self.require([&address])?;
        let unchanged = match (self.get(&address), &value) {
            (Some(held), Some(next)) => serde_json::to_vec(held)? == serde_json::to_vec(next)?,
            (held, next) => held.is_none() && next.is_none(),
        };
        if !unchanged {
            self.record(Change::Set(address, value.map(Arc::new)));
        }
        Ok(())
    }

    pub fn release(&mut self, revision: Revision, addresses: BTreeSet<A>) -> Result<(), StateFailure> {
        self.require(&addresses)?;
        let covered = || {
            let values = self.values.iter().filter(|(address, _)| within(&addresses, address)).map(|(address, value)| (address.clone(), Arc::clone(value))).collect();
            Change::Released(Arc::new(Release { revision, addresses, values }))
        };
        let released = self.releases().all(|held| held.revision != revision).then(covered);
        released.into_iter().for_each(|change| self.record(change));
        Ok(())
    }

    pub fn forget(&mut self, revision: Revision) -> Result<(), StateFailure> {
        let held = self.state.releases.iter().find(|release| release.revision == revision).cloned();
        held.map_or(Ok(()), |release| {
            self.require(&release.addresses)?;
            self.record(Change::Forgotten(revision));
            Ok(())
        })
    }

    fn require<'address>(&self, addresses: impl IntoIterator<Item = &'address A>) -> Result<(), StateFailure>
    where A: 'address {
        let outside = addresses.into_iter().find(|address| !within(&self.scope.write, address));
        outside.map_or(Ok(()), |address| Err(StateFailure::Unclaimed { address: address.to_string() }))
    }

    fn record(&mut self, change: Change<A, V>) {
        self.state.apply(change.clone());
        self.changes.push(change);
    }
}
