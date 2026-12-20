use core::{fmt, iter};
use std::borrow::Cow;

use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};

use crate::names::VariableName;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Generated {
    Password,
    AccessKeyId,
    SecretAccessKey,
    KeyEncryptionKey,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Secret {
    Named(VariableName),
    Credential { scope: Option<VariableName>, sets: &'static [&'static [&'static str]] },
}

impl Secret {
    #[must_use]
    pub fn credential(scope: Option<&VariableName>, sets: &'static [&'static [&'static str]]) -> Self { Self::Credential { scope: scope.cloned(), sets } }

    pub fn variables(&self) -> impl Iterator<Item = Cow<'_, str>> { self.groups().flatten() }

    pub fn satisfied_by(&self, held: impl Fn(&str) -> bool) -> bool { self.groups().any(|mut group| group.all(|name| held(&name))) }

    fn groups(&self) -> impl Iterator<Item = impl Iterator<Item = Cow<'_, str>>> {
        let (name, scope, sets) = match self {
            Self::Named(name) => (Some(name), None, &[][..]),
            Self::Credential { scope, sets } => (None, scope.as_ref(), *sets),
        };
        let groups = sets.iter().map(move |set| Either::Right(set.iter().map(move |key| credential_variable(scope, key))));
        name.into_iter().map(|name| Either::Left(iter::once(Cow::Borrowed(name.as_ref())))).chain(groups)
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Named(name) => write!(f, "secret `{name}`"),
            Self::Credential { .. } =>
                write!(f, "credential {}", self.groups().format_with(", or ", |set, write_set| write_set(&set.format_with(" with ", |name, write_name| write_name(&format_args!("`{name}`")))))),
        }
    }
}

#[must_use]
pub fn credential_variable<'variable>(scope: Option<&VariableName>, name: &'variable str) -> Cow<'variable, str> { scope.map_or(Cow::Borrowed(name), |scope| Cow::Owned(format!("{scope}_{name}"))) }
