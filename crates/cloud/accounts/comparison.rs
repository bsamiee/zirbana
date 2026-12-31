use core::iter;
use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::errors::Refusal;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SyncStatus {
    #[display("stands as declared")]
    Synced,
    #[display("is changing")]
    Progressing,
    #[display("changes")]
    OutOfSync,
    #[display("conflicts: {_0}")]
    Refused(Refusal),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Difference {
    pub field: Cow<'static, str>,
    pub desired: Value,
    pub observed: Value,
}

impl Difference {
    pub fn new(field: impl Into<Cow<'static, str>>, desired: impl Serialize, observed: impl Serialize) -> Self { Self { field: field.into(), desired: json!(desired), observed: json!(observed) } }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Comparison {
    pub refusal: Option<Refusal>,
    pub is_changing: bool,
    pub differences: Vec<Difference>,
}

impl Comparison {
    pub fn of(status: SyncStatus, difference: Difference) -> Self {
        let refusal = match status {
            SyncStatus::Refused(reason) => Some(reason),
            _ => None,
        };
        let changed = status != SyncStatus::Synced && difference.desired != difference.observed;
        Self { refusal, is_changing: status == SyncStatus::Progressing, differences: Vec::from_iter(changed.then_some(difference)) }
    }

    pub const fn status(&self) -> SyncStatus {
        match self {
            Self { refusal: Some(refusal), .. } => SyncStatus::Refused(*refusal),
            Self { is_changing: true, .. } => SyncStatus::Progressing,
            Self { differences, .. } if differences.is_empty() => SyncStatus::Synced,
            Self { .. } => SyncStatus::OutOfSync,
        }
    }

    pub(crate) fn fields(self) -> impl Iterator<Item = (Cow<'static, str>, SyncStatus)> {
        let status = self.status();
        let whole = (self.differences.is_empty() && status != SyncStatus::Synced).then_some(Cow::Borrowed("object"));
        iter::chain(self.differences.into_iter().map(|difference| difference.field), whole).map(move |field| (field, status))
    }
}
