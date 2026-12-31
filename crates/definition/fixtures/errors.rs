use core::fmt::Display;

use serde::Deserialize;
use zirbana_resources::Unset;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{reason}")]
pub struct FixtureError {
    pub class: FailureClass,
    pub reason: String,
}

impl FixtureError {
    pub(crate) fn new(class: FailureClass, reason: impl Display) -> Self { Self { class, reason: reason.to_string() } }
}

impl From<Unset> for FixtureError {
    fn from(unset: Unset) -> Self { Self::new(FailureClass::Refused, unset) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum FailureClass {
    Unavailable,
    Retry,
    Refused,
    Forbidden,
    Defect,
}
