use core::str::Utf8Error;
use std::collections::BTreeMap;

use itertools::Itertools;
use nutype::nutype;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

// --- [VALUES] --------------------------------------------------------------------------

const AUTOMATIC: [&str; 4] = ["BUILDPLATFORM", "SOURCE_DATE_EPOCH", "TARGETARCH", "TARGETPLATFORM"];

// --- [TYPES] ---------------------------------------------------------------------------

#[nutype(
    validate(with = VariableName::check, error = VariableError),
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Borrow, Display, FromStr),
    derive_unchecked(DeserializeFromStr, SerializeDisplay)
)]
pub struct VariableName(String);

impl VariableName {
    fn check(name: &str) -> Result<(), VariableError> {
        let is_name = !name.is_empty() && !name.starts_with(|first: char| first.is_ascii_digit()) && name.bytes().all(|byte| byte == b'_' || byte.is_ascii_alphanumeric());
        (is_name && !AUTOMATIC.contains(&name)).ok_or_else(|| VariableError::Name { name: name.to_owned() })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Variable {
    Argument(String),
    Secret,
}

impl Variable {
    pub(crate) fn argument(&self) -> Option<&str> { if let Self::Argument(value) = self { Some(value) } else { None } }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum VariableError {
    #[error("`{name}` cannot name a variable of a build. Use ASCII letters, digits and `_` with no digit first, and none of {}, which BuildKit sets", AUTOMATIC.iter().format(", "))]
    Name { name: String },
    #[error("the build needs the secret `{name}`, which is not set")]
    Unset { name: VariableName },
    #[error("a generated step reads the secret `{name}` as a variable, and its value is not text")]
    Encoding { name: VariableName, source: Utf8Error },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn arguments(variables: &BTreeMap<VariableName, Variable>) -> impl Iterator<Item = (&VariableName, &str)> {
    variables.iter().filter_map(|(name, variable)| Some((name, variable.argument()?)))
}

pub(crate) fn secrets(variables: &BTreeMap<VariableName, Variable>) -> impl Iterator<Item = &VariableName> {
    variables.iter().filter(|(_, variable)| **variable == Variable::Secret).map(|(name, _)| name)
}
