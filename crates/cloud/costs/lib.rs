#![feature(default_field_values)]
#![cfg_attr(feature = "accounts", feature(error_reporter))]

use core::fmt;
use std::collections::BTreeSet;

use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "accounts")]
pub mod charges;
pub mod prices;
pub mod quotas;
#[cfg(feature = "accounts")]
pub mod quotes;
pub mod rates;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[schemars(rename = "Partial_of_{T}")]
pub struct Partial<T> {
    pub items: Vec<T>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    #[schemars(description = "What is missing beside the items.")]
    pub gaps: BTreeSet<Gap>,
}

impl<T> Partial<T> {
    pub fn whole(&self) -> Result<&[T], Incomplete> { self.gaps.is_empty().ok_or_else(|| Incomplete(self.gaps.clone())).map(|()| self.items.as_slice()) }
    pub fn is_read(&self) -> bool { !self.gaps.iter().any(Gap::is_unread) }

    pub fn omit(self, parts: impl IntoIterator<Item = String>) -> Self { Self { gaps: self.gaps.into_iter().chain(parts.into_iter().map(Gap::Omitted)).collect(), ..self } }
}

impl<T> Default for Partial<T> {
    fn default() -> Self { Self { items: Vec::new(), gaps: BTreeSet::new() } }
}

impl<T> From<Gap> for Partial<T> {
    fn from(gap: Gap) -> Self { Self { gaps: [gap].into(), ..Self::default() } }
}

impl<T, P: Into<Self>> From<Option<P>> for Partial<T> {
    fn from(part: Option<P>) -> Self { part.into_iter().collect() }
}

impl<T, P: Into<Self>, E> From<Result<P, E>> for Partial<T>
where Gap: From<E>
{
    fn from(read: Result<P, E>) -> Self { read.map_or_else(|error| Gap::from(error).into(), Into::into) }
}

impl<T, P: Into<Self>> Extend<P> for Partial<T> {
    fn extend<Parts: IntoIterator<Item = P>>(&mut self, parts: Parts) {
        parts.into_iter().map(Into::into).for_each(|Self { items, gaps }| {
            self.items.extend(items);
            self.gaps.extend(gaps);
        });
    }
}

impl<T, P: Into<Self>> FromIterator<P> for Partial<T> {
    fn from_iter<Parts: IntoIterator<Item = P>>(parts: Parts) -> Self {
        let mut result = Self::default();
        result.extend(parts);
        result
    }
}

impl<T: fmt::Display> fmt::Display for Partial<T> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{}", self.items.iter().map(Either::Left).chain(self.gaps.iter().map(Either::Right)).format(", ")) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Gap {
    #[display("left out: {_0}")]
    #[schemars(description = "What nobody states, so asking again changes nothing.")]
    Omitted(String),
    #[display("not read: {_0}")]
    #[schemars(description = "What could not be read this time.")]
    Unread(String),
}

impl Gap {
    pub const fn is_unread(&self) -> bool { matches!(self, Self::Unread(_)) }
}

#[cfg(feature = "accounts")]
impl From<&zirbana_accounts::ProviderError> for Gap {
    fn from(error: &zirbana_accounts::ProviderError) -> Self {
        let reason = std::error::Report::new(error).to_string();
        if error.kind() == std::io::ErrorKind::Unsupported { Self::Omitted(reason) } else { Self::Unread(reason) }
    }
}

#[cfg(feature = "accounts")]
impl From<zirbana_accounts::ProviderError> for Gap {
    fn from(error: zirbana_accounts::ProviderError) -> Self { Self::from(&error) }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", _0.iter().format(". "))]
pub struct Incomplete(pub BTreeSet<Gap>);
