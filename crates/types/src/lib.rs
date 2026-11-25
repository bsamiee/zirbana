//! Names, identities, keep, lifetimes, measures, refusals, and the forms a document's values decode by.
#![feature(adt_const_params, default_field_values, deref_patterns)]

use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEBTreeSet;

mod identity;
mod keep;
mod measure;
mod refusal;
mod tagged;

pub use identity::{Domain, Folder, Generated, Host, Id, Key, Kind, Name, Origin, Owner, Part, ProcessReference, Thing, ZoneId};
pub use keep::{Attempts, Command, ExecProbe, Http, HttpPath, HttpProbe, Keep, Lifetime, Ready, Renew, Restart, Signal, Start, Stop, TcpProbe};
pub use measure::{Days, Duration, Size};
pub use refusal::{By, Field, Form, Os, Refusal, Row, Rule, Secret, Subject, Supervisor};
pub use tagged::{ExternallyTagged, Object, Tagged, Word, read};

/// Each key with every value paired with it, the keys in order, since order that reaches a plan or a refusal comes from an ordered map.
#[must_use]
pub fn grouped<K, V, C>(pairs: impl IntoIterator<Item = (K, V)>) -> BTreeMap<K, C>
where
    K: Ord,
    V: IntoIterator,
    C: Default + Extend<V::Item>,
{
    pairs.into_iter().fold(BTreeMap::new(), |mut groups, (key, values)| {
        groups.entry(key).or_default().extend(values);
        groups
    })
}

/// Each key paired with two or more distinct holders, with those holders, the keys in order: the subject and the `by` of each duplicate.
#[must_use]
pub fn repeated<K, B>(pairs: impl IntoIterator<Item = (K, B)>) -> BTreeMap<K, NEBTreeSet<B>>
where
    K: Ord,
    B: Ord,
{
    grouped::<_, _, BTreeSet<_>>(pairs.into_iter().map(|(key, by)| (key, [by])))
        .into_iter()
        .filter_map(|(key, by)| NEBTreeSet::try_from_set(by).filter(|by| by.len().get() > 1).map(|by| (key, by)))
        .collect()
}
