use core::fmt::{Debug, Display};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use jiff::Timestamp;
use rpds::{RedBlackTreeMapSync, VectorSync};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::hex::Hex;
use serde_with::serde_as;
use sha2::{Digest, Sha256};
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
        serde_json::to_vec(&contents).map(|bytes| Self(Sha256::digest(&bytes).0))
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
    version: u64,
}

impl<A: Address, V> Clone for Snapshot<A, V> {
    fn clone(&self) -> Self { Self { values: self.values.clone(), releases: self.releases.clone(), version: self.version } }
}

impl<A: Address, V> Default for Snapshot<A, V> {
    fn default() -> Self { Self { values: RedBlackTreeMapSync::new_sync(), releases: VectorSync::new_sync(), version: 0 } }
}

impl<A: Address, V: Value> Snapshot<A, V> {
    #[must_use]
    pub fn get(&self, address: &A) -> Option<&V> { self.values.get(address).map(AsRef::as_ref) }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&A, &V)> { self.values.iter().map(|(address, value)| (address, value.as_ref())) }

    #[must_use]
    pub fn is_empty(&self) -> bool { self.values.is_empty() && self.releases.is_empty() }

    #[must_use]
    pub const fn version(&self) -> u64 { self.version }

    pub fn releases(&self) -> impl DoubleEndedIterator<Item = &Release<A, V>> { self.releases.iter().rev().map(AsRef::as_ref) }

    #[must_use]
    pub fn applied(&self, address: &A) -> Option<&Release<A, V>> { self.releases().find(|release| release.covers(address)) }

    pub fn basis(&self) -> Result<BTreeMap<A, Fingerprint>, serde_json::Error> { self.iter().map(|(address, value)| Ok((address.clone(), Fingerprint::of(value)?))).collect() }

    #[must_use]
    pub fn within(&self, scope: &Scope) -> Self {
        let values = self.values.iter().filter(|(address, _)| scope.covers(address)).map(|(address, value)| (address.clone(), Arc::clone(value))).collect();
        let releases = self.releases.iter().filter(|release| scope.contested(&Scope::write(&release.addresses)).is_some()).cloned().collect();
        Self { values, releases, version: self.version }
    }

    pub fn renamed(&self, moved: impl Fn(&A) -> A, rewritten: impl Fn(&V) -> Result<V, serde_json::Error>) -> Result<Self, StateFailure> {
        let rewrite = |(address, value): (&A, &Arc<V>)| Ok::<_, serde_json::Error>((moved(address), Arc::new(rewritten(value)?)));
        let values = self.values.iter().try_fold(RedBlackTreeMapSync::new_sync(), |held, row| {
            let (address, value) = rewrite(row)?;
            let is_free = !held.contains_key(&address);
            is_free.then(|| held.insert(address.clone(), value)).ok_or_else(|| StateFailure::conflict(&address, "already holds state, so what was recorded at its former address cannot move there"))
        })?;
        let releases = self.releases.iter().map(|release| {
            let released = release.values.iter().map(rewrite).collect::<Result<_, _>>()?;
            Ok(Arc::new(Release { revision: release.revision, addresses: release.addresses.iter().map(&moved).collect(), values: released }))
        });
        Ok(Self { values, releases: releases.collect::<Result<_, serde_json::Error>>()?, version: self.version })
    }

    pub(crate) fn replay<'log>(changes: impl IntoIterator<Item = &'log Change<A, V>>) -> Self {
        changes.into_iter().fold(Self::default(), |mut state, change| {
            state.apply(change);
            state
        })
    }

    pub(crate) fn changes(&self) -> Vec<Change<A, V>> {
        let values = self.values.iter().map(|(address, value)| Change::Set(address.clone(), Some(Arc::clone(value))));
        values.chain(self.releases.iter().cloned().map(Change::Released)).collect()
    }

    fn apply(&mut self, change: &Change<A, V>) {
        self.version += 1;
        match change {
            Change::Set(address, Some(value)) => self.values.insert_mut(address.clone(), Arc::clone(value)),
            Change::Set(address, None) => _ = self.values.remove_mut(address),
            Change::Released(release) => self.releases.push_back_mut(Arc::clone(release)),
            Change::Forgotten(revision) => self.releases = self.releases.iter().filter(|release| release.revision != *revision).cloned().collect(),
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

#[derive(Debug, derive_more::Deref)]
pub struct Draft<'claim, A, V> {
    #[deref]
    pub(crate) state: Snapshot<A, V>,
    pub(crate) changes: Vec<Change<A, V>>,
    pub(crate) scope: &'claim Scope,
}

impl<A: Address, V: Value> Draft<'_, A, V> {
    pub fn set(&mut self, address: A, value: Option<V>) -> Result<(), StateFailure> {
        let unchanged = match (self.get(&address), &value) {
            (Some(held), Some(next)) => serde_json::to_vec(held)? == serde_json::to_vec(next)?,
            (held, next) => held.is_none() && next.is_none(),
        };
        if !unchanged {
            self.require([&address])?;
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

    pub fn replace(&mut self, next: &Snapshot<A, V>) -> Result<(), StateFailure> {
        self.require(self.values.keys().chain(next.values.keys()))?;
        let emptied = self.values.keys().map(|address| Change::Set(address.clone(), None)).chain(self.releases.iter().map(|release| Change::Forgotten(release.revision)));
        let changes = emptied.chain(next.changes()).collect::<Vec<_>>();
        changes.into_iter().for_each(|change| self.record(change));
        Ok(())
    }

    fn require<'address>(&self, addresses: impl IntoIterator<Item = &'address A>) -> Result<(), StateFailure>
    where A: 'address {
        let outside = addresses.into_iter().find(|address| !within(&self.scope.write, address));
        outside.map_or(Ok(()), |address| Err(StateFailure::conflict(address, "is outside the claimed addresses")))
    }

    fn record(&mut self, change: Change<A, V>) {
        self.state.apply(&change);
        self.changes.push(change);
    }
}
