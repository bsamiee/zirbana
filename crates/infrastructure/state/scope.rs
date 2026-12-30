use core::ops::Bound::{Included, Unbounded};
use core::{borrow::Borrow, fmt::Display, iter, str::FromStr};
use std::collections::BTreeSet;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[display("since {started} by {user} on {host}, running `{command}` in {program}")]
pub struct Holder {
    pub user: String,
    pub host: String,
    pub program: String,
    pub command: String,
    #[schemars(with = "String")]
    pub started: Timestamp,
}

// --- [ADDRESSES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display, SerializeDisplay, DeserializeFromStr)]
#[display("{}", self.name().unwrap_or_default())]
pub(crate) struct Subtree(String);

impl FromStr for Subtree {
    type Err = !;

    fn from_str(text: &str) -> Result<Self, Self::Err> { Ok(Self::new(text)) }
}

impl Borrow<str> for Subtree {
    fn borrow(&self) -> &str { &self.0 }
}

impl Subtree {
    fn new(text: &str) -> Self { Self(text.split_terminator('/').flat_map(|segment| [segment, "/"]).collect()) }

    pub(crate) fn of(address: &impl Display) -> Self { Self::new(&address.to_string()) }

    pub(crate) fn name(&self) -> Option<&str> { self.0.strip_suffix('/') }

    pub(crate) fn segments(&self) -> impl Iterator<Item = &str> { self.0.split_terminator('/') }

    pub(crate) fn contains(&self, other: &Self) -> bool { other.0.starts_with(&self.0) }

    fn enclosing(&self) -> impl Iterator<Item = &str> { iter::once(0).chain(self.0.match_indices('/').map(|(at, slash)| at + slash.len())).filter_map(|end| self.0.get(..end)) }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
struct Addresses(BTreeSet<Subtree>);

impl<T: Display> FromIterator<T> for Addresses {
    fn from_iter<I: IntoIterator<Item = T>>(addresses: I) -> Self { Self(addresses.into_iter().map(|address| Subtree::of(&address)).collect()) }
}

impl<T: Display> Extend<T> for Addresses {
    fn extend<I: IntoIterator<Item = T>>(&mut self, addresses: I) { self.0.extend(addresses.into_iter().map(|address| Subtree::of(&address))); }
}

impl Addresses {
    fn contains(&self, address: &Subtree) -> bool { address.enclosing().any(|parent| self.0.contains(parent)) }

    fn common<'scope>(&'scope self, address: &'scope Subtree) -> impl Iterator<Item = &'scope Subtree> {
        let inside = self.0.range::<str, _>((Included(address.0.as_str()), Unbounded)).take_while(move |descendant| address.contains(descendant));
        self.contains(address).then_some(address).into_iter().chain(inside)
    }
}

// --- [SCOPES]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    #[schemars(with = "BTreeSet<String>")]
    write: Addresses,
    #[schemars(with = "BTreeSet<String>")]
    read: Addresses,
    #[schemars(with = "BTreeSet<String>")]
    except: Addresses,
}

impl Scope {
    #[must_use]
    pub fn everything() -> Self { Self::write([""]) }

    pub fn write(addresses: impl IntoIterator<Item: Display>) -> Self { Self::default().writing(addresses) }

    #[must_use]
    pub fn writing(mut self, addresses: impl IntoIterator<Item: Display>) -> Self {
        self.write.extend(addresses);
        self
    }

    #[must_use]
    pub fn reading(mut self, addresses: impl IntoIterator<Item: Display>) -> Self {
        self.read.extend(addresses);
        self
    }

    #[must_use]
    pub fn except(mut self, addresses: impl IntoIterator<Item: Display>) -> Self {
        self.except.extend(addresses);
        self
    }

    #[must_use]
    pub fn map(self, mut rename: impl FnMut(&str) -> String) -> Self {
        let mut renamed = |addresses: Addresses| addresses.0.iter().map(|address| rename(address.name().unwrap_or_default())).collect();
        Self { write: renamed(self.write), read: renamed(self.read), except: renamed(self.except) }
    }

    #[must_use]
    pub fn is_everything(&self) -> bool { Self::everything().excess(self).is_none() }

    #[must_use]
    pub fn writes(&self, address: &impl Display) -> bool {
        let address = Subtree::of(address);
        self.write.contains(&address) && !self.except.contains(&address)
    }

    #[must_use]
    pub fn covers(&self, address: &impl Display) -> bool {
        let address = Subtree::of(address);
        self.sides().any(|side| side.contains(&address)) && !self.except.contains(&address)
    }

    #[must_use]
    pub fn excess(&self, granted: &Self) -> Option<String> {
        let written = self.write.0.iter().filter(|address| !granted.write.contains(address));
        let read = self.read.0.iter().filter(|address| !granted.sides().any(|side| side.contains(address)));
        let withheld = self.sides().flat_map(|side| side.0.iter().flat_map(move |address| granted.except.common(address)));
        written.chain(read).chain(withheld).find(|address| !self.except.contains(address)).map(ToString::to_string)
    }

    pub(crate) fn unwritten(self) -> Self { Self { write: Addresses::default(), read: Addresses(self.read.0.into_iter().chain(self.write.0).collect()), except: self.except } }

    pub(crate) fn overlaps(&self, address: &impl Display) -> bool {
        let address = Subtree::of(address);
        self.sides().any(|side| side.common(&address).any(|common| !self.except.contains(common)))
    }

    pub(crate) fn conflict<'scope>(&'scope self, other: &'scope Self) -> Option<&'scope Subtree> {
        let pairs = [(&self.write, &other.write), (&self.write, &other.read), (&self.read, &other.write)];
        let mut common = pairs.into_iter().flat_map(|(ours, theirs)| ours.0.iter().flat_map(move |address| theirs.common(address)));
        let contested = common.find(|address| ![&self.except, &other.except].into_iter().any(|except| except.contains(address)));
        contested.or_else(|| [self, other].into_iter().find(|scope| scope.is_everything())?.write.0.first())
    }

    fn sides(&self) -> impl Iterator<Item = &Addresses> { [&self.write, &self.read].into_iter() }
}
