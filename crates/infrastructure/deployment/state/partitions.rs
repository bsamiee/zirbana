use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, RecordedName, Rewrite};
use zirbana_state::exchange::{Lease, Ledger};

use super::grants::Backends;
use super::record::{Instance, Record};
use super::releases::Releases;
use super::volumes::{VolumeKey, Volumes};
use super::work::Infrastructure;
use super::{differing, environment_address};
use crate::definition::disclosure::{Disclosable, Disclose, Disclosure};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ENTRIES]

pub(super) trait Located<V> {
    fn address(&self, value: &V) -> Address;
}

impl<V> Located<V> for Address {
    fn address(&self, _: &V) -> Address { self.clone() }
}

impl<const KIND: Kind, V> Located<V> for Id<KIND>
where for<'id> Address: From<&'id Self>
{
    fn address(&self, _: &V) -> Address { self.into() }
}

impl<V> Located<V> for VolumeKey {
    fn address(&self, _: &V) -> Address { self.into() }
}

impl Located<Lease<Backends>> for (Address, Uuid, EnvironmentAddress) {
    fn address(&self, _: &Lease<Backends>) -> Address { self.0.clone() }
}

impl Located<Instance> for RecordedName {
    fn address(&self, server: &Instance) -> Address { server.address(self) }
}

// --- [FIELDS]

pub(super) trait Partitioned: Default {
    fn parts(self) -> impl Iterator<Item = (Address, Self)>;
    fn changed<'held>(&'held self, base: &'held Self) -> impl Iterator<Item = Address>;
    fn join(&mut self, part: Self);
}

impl<K: Located<V> + Ord, V: PartialEq> Partitioned for BTreeMap<K, V> {
    fn parts(self) -> impl Iterator<Item = (Address, Self)> { self.into_iter().map(|(key, value)| (key.address(&value), Self::from([(key, value)]))) }

    fn changed<'held>(&'held self, base: &'held Self) -> impl Iterator<Item = Address> {
        differing(base, self).flat_map(move |key| [base, self].into_iter().filter_map(|entries| Some(key.address(entries.get(key)?))))
    }

    fn join(&mut self, part: Self) { self.extend(part); }
}

impl<T: PartialEq> Partitioned for Option<T> {
    fn parts(self) -> impl Iterator<Item = (Address, Self)> { self.into_iter().map(|value| (environment_address(), Some(value))) }
    fn changed<'held>(&'held self, base: &'held Self) -> impl Iterator<Item = Address> { (self != base).then(environment_address).into_iter() }
    fn join(&mut self, part: Self) { *self = part.or_else(|| self.take()); }
}

impl<T: Ord> Partitioned for BTreeSet<T> {
    fn parts(self) -> impl Iterator<Item = (Address, Self)> { (!self.is_empty()).then(|| (environment_address(), self)).into_iter() }
    fn changed<'held>(&'held self, base: &'held Self) -> impl Iterator<Item = Address> { (self != base).then(environment_address).into_iter() }
    fn join(&mut self, part: Self) { self.extend(part); }
}

macro_rules! entries_of {
    ($($holder:ty { $($entries:tt),+ })+) => {$(
        impl Partitioned for $holder {
            fn parts(self) -> impl Iterator<Item = (Address, Self)> {
                gen move { $(for (address, entries) in self.$entries.parts() { yield (address, filled(|part: &mut Self| part.$entries = entries)); })+ }
            }

            fn changed<'held>(&'held self, base: &'held Self) -> impl Iterator<Item = Address> {
                gen { $(for address in Partitioned::changed(&self.$entries, &base.$entries) { yield address; })+ }
            }

            fn join(&mut self, part: Self) { $(self.$entries.join(part.$entries);)+ }
        }
    )+};
}

entries_of! {
    Ledger<Backends> { leases }
    Record { instances }
    Releases { 0 }
    Volumes { stored, moves }
}

// --- [ROLES]

#[derive(Debug, Clone, Copy)]
pub(super) enum Role {
    Reviewed,
    Recorded,
    Operating,
}

impl Role {
    pub(super) fn address(self, subject: Address) -> Address {
        match self {
            Self::Reviewed | Self::Recorded => subject,
            Self::Operating => subject.operation(),
        }
    }

    pub(super) fn reviewed<T: Clone + Default>(self, field: &T) -> T {
        match self {
            Self::Reviewed => field.clone(),
            Self::Recorded | Self::Operating => T::default(),
        }
    }
}

macro_rules! partitioned {
    attr() {
        $(#[$($rule:tt)+])*
        $vis:vis struct $name:ident {
            $(#[part($role:ident $(, $hidden:ident)? $(=> $report:ident)?)] $(#[$($field_rule:tt)+])* $seen:vis $field:ident: $type:ty,)+
            $(#[serde(skip)] $context_seen:vis $context:ident: $context_type:ty,)*
        }
    } => {
        $(#[$($rule)+])*
        $vis struct $name {
            $($(${ignore($hidden)} #[schemars(skip)])? $(#[$($field_rule)+])* $seen $field: $type,)+
            $(#[serde(skip)] $context_seen $context: $context_type,)*
        }

        impl $crate::state::partitions::Partitioned for $name {
            fn parts(self) -> impl Iterator<Item = (Address, Self)> {
                gen move { $(for (subject, $field) in self.$field.parts() { yield ($crate::state::partitions::Role::$role.address(subject), Self { $field, ..Self::default() }); })+ }
            }

            fn changed<'held>(&'held self, base: &'held Self) -> impl Iterator<Item = Address> {
                gen { $(for subject in $crate::state::partitions::Partitioned::changed(&self.$field, &base.$field) { yield $crate::state::partitions::Role::$role.address(subject); })+ }
            }

            fn join(&mut self, part: Self) { $($crate::state::partitions::Partitioned::join(&mut self.$field, part.$field);)+ }
        }

        impl $name {
            fn reviewed(&self) -> Self { Self { $($field: $crate::state::partitions::Role::$role.reviewed(&self.$field),)+ ..Self::default() } }
        }

        impl ::zirbana::reference::Rewrite<$crate::state::work::Infrastructure> for $name {
            fn rewritten(self, rewriter: &mut impl ::zirbana::reference::Rewriter) -> Self {
                Self { $($field: ::zirbana::reference::Rewrite::<$crate::state::work::Infrastructure>::rewritten(self.$field, rewriter),)+ $($context: self.$context,)* }
            }
        }

        impl $crate::definition::disclosure::Disclose for $name {
            fn disclosed(self) -> Self { Self { $($($field: $crate::state::partitions::$report(self.$field),)?)+ ..Self::default() } }
        }

        impl From<$name> for $crate::definition::disclosure::Withheld<$name> {
            fn from(state: $name) -> Self { $crate::definition::disclosure::Disclose::withheld(state) }
        }
    };
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn shown<T: Rewrite<Infrastructure> + Disclosable>(field: T) -> T { field.rewritten(&mut Disclosure) }
pub(super) fn disclosed<T: Disclose>(field: T) -> T { field.disclosed() }

fn filled<T: Default>(fill: impl FnOnce(&mut T)) -> T {
    let mut value = T::default();
    fill(&mut value);
    value
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(super) use partitioned;
