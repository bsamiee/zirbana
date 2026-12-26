use core::fmt::{Debug, Display};
use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use itertools::{Either, Itertools};
use jiff::Timestamp;
use rpds::{RedBlackTreeMapSync, VectorSync};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_with::{hex::Hex, serde_as};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{claim::Scope, errors::StateFailure};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ADDRESSES_AND_VALUES]

pub trait Value: Debug + DeserializeOwned + Send + Serialize + Sync + 'static {}

impl<T: Debug + DeserializeOwned + Send + Serialize + Sync + 'static> Value for T {}

pub trait Address: Clone + Display + Ord + Value {}

impl<T: Clone + Display + Ord + Value> Address for T {}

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

// --- [RELEASES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[display("{at}/{id}")]
pub struct Revision {
    #[schemars(with = "String")]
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
    pub fn covers(&self, address: &A) -> bool {
        let address = address.to_string();
        self.addresses.iter().map(ToString::to_string).any(|prefix| prefix.is_empty() || address.strip_prefix(prefix.as_str()).is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('/')))
    }

    fn matches_revision(&self, revision: Revision, addresses: &BTreeSet<A>) -> bool { self.revision == revision && self.addresses == *addresses }

    fn forgotten(&self) -> Change<A, V> { Change::Forgotten(self.revision, self.addresses.clone()) }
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
        if scope.covers(&"") {
            return self.clone();
        }
        let mut values = self.values.clone();
        self.values.keys().filter(|address| !scope.covers(address)).for_each(|address| _ = values.remove_mut(address));
        let releases = self.releases.iter().filter(|release| release.addresses.iter().any(|address| scope.overlaps(address))).cloned().collect();
        Self { values, releases, version: self.version }
    }

    pub fn addresses(&self) -> impl Iterator<Item = &A> { self.values.keys().chain(self.releases().flat_map(|release| release.addresses.iter().chain(release.values.keys()))) }

    pub fn renamed(&self, moved: impl Fn(&A) -> A, rewritten: impl Fn(&V) -> Result<V, StateFailure>) -> Result<Self, StateFailure> {
        let mut destinations = BTreeSet::new();
        self.addresses().collect::<BTreeSet<_>>().into_iter().try_for_each(|address| {
            let next = moved(address);
            (moved(&next) == next && destinations.insert(next.clone())).ok_or_else(|| StateFailure::conflict(&next, "does not have a unique, stable address after the rename"))
        })?;
        let place = |(address, value): (&A, &Arc<V>)| Ok::<_, StateFailure>((moved(address), Arc::new(rewritten(value)?)));
        let values = self.values.iter().map(place).collect::<Result<_, _>>()?;
        let releases = self.releases.iter().map(|release| {
            let released = release.values.iter().map(place).collect::<Result<_, _>>()?;
            Ok(Arc::new(Release { revision: release.revision, addresses: release.addresses.iter().map(&moved).collect(), values: released }))
        });
        Ok(Self { values, releases: releases.collect::<Result<_, StateFailure>>()?, version: self.version })
    }

    pub(crate) fn replay<'log>(changes: impl IntoIterator<Item = &'log Change<A, V>>) -> Self {
        let mut state = Self::default();
        changes.into_iter().for_each(|change| state.apply(change));
        state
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
            Change::Forgotten(revision, addresses) if self.releases.last().is_some_and(|last| last.matches_revision(*revision, addresses)) => _ = self.releases.drop_last_mut(),
            Change::Forgotten(revision, addresses) => self.releases = self.releases.iter().filter(|release| !release.matches_revision(*revision, addresses)).cloned().collect(),
        }
    }

    fn holds(&self, address: &A, value: Option<&Arc<V>>) -> Result<bool, serde_json::Error> {
        match (self.values.get(address), value) {
            (Some(held), Some(next)) => equivalent_values(held, next),
            (held, next) => Ok(held.is_none() && next.is_none()),
        }
    }
}

// --- [CHANGES]

#[derive(Debug, Serialize, Deserialize)]
#[serde(bound = "A: Address, V: Value", rename_all = "kebab-case")]
pub(crate) enum Change<A, V> {
    Set(A, Option<Arc<V>>),
    Released(Arc<Release<A, V>>),
    Forgotten(Revision, BTreeSet<A>),
}

impl<A, V> Change<A, V> {
    fn addresses(&self) -> impl Iterator<Item = &A> {
        match self {
            Self::Set(address, _) => Either::Left(iter::once(address)),
            Self::Released(release) => Either::Right(release.addresses.iter()),
            Self::Forgotten(_, addresses) => Either::Right(addresses.iter()),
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
        let value = value.map(Arc::new);
        let change = (!self.holds(&address, value.as_ref())?).then(|| Change::Set(address, value));
        self.record(change)
    }

    pub fn release(&mut self, revision: Revision, addresses: BTreeSet<A>) -> Result<(), StateFailure> {
        (!addresses.is_empty()).ok_or_else(|| StateFailure::conflict(&revision, "needs at least one release address"))?;
        let is_new = self.releases.iter().all(|held| !held.matches_revision(revision, &addresses));
        let release = is_new.then(|| {
            let covered = Scope::write(&addresses);
            let values = self.values.iter().filter(|(address, _)| covered.writes(address)).map(|(address, value)| (address.clone(), Arc::clone(value))).collect();
            Change::Released(Arc::new(Release { revision, addresses, values }))
        });
        self.record(release)
    }

    pub fn forget(&mut self, revision: Revision) -> Result<(), StateFailure> {
        let held = self.releases.clone();
        self.record(held.iter().filter(|release| release.revision == revision).map(|release| release.forgotten()))
    }

    pub fn replace(&mut self, next: &Snapshot<A, V>) -> Result<(), StateFailure> {
        let values = self.values.keys().merge(next.values.keys()).dedup().map(|address| {
            let stated = next.values.get(address);
            Ok((!self.holds(address, stated)?).then(|| Change::Set(address.clone(), stated.cloned())))
        });
        let kept = self.releases.iter().zip(&next.releases).map(|(held, stated)| equivalent_values(held, stated)).take_while(|same| !matches!(same, Ok(false))).process_results(|same| same.count())?;
        let forgotten = self.releases.iter().skip(kept).rev().map(|release| release.forgotten());
        let released = next.releases.iter().skip(kept).cloned().map(Change::Released);
        let changes = values.filter_map(Result::transpose).chain(forgotten.chain(released).map(Ok)).collect::<Result<Vec<_>, serde_json::Error>>()?;
        self.record(changes)
    }

    fn record(&mut self, changes: impl IntoIterator<Item = Change<A, V>>) -> Result<(), StateFailure> {
        let changes = changes.into_iter().collect::<Vec<_>>();
        let outside = changes.iter().flat_map(Change::addresses).find(|address| !self.scope.writes(*address));
        outside.map_or(Ok(()), |address| Err(StateFailure::conflict(address, "is outside the claimed addresses")))?;
        changes.iter().for_each(|change| self.state.apply(change));
        self.changes.extend(changes);
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn equivalent_values<T: Serialize>(held: &Arc<T>, next: &Arc<T>) -> Result<bool, serde_json::Error> { Ok(Arc::ptr_eq(held, next) || Fingerprint::of(held)? == Fingerprint::of(next)?) }
