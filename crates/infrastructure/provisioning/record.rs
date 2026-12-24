use std::collections::BTreeSet;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::execution::Outputs;
use crate::graph::{Action, Change};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, bound(deserialize = "Address: Ord + Deserialize<'de>"))]
pub struct Request<Address> {
    pub id: Uuid,
    pub at: Timestamp,
    pub action: Action,
    pub inputs: Value,
    pub dependencies: BTreeSet<Address>,
    pub scope: Option<String>,
    pub protected: bool,
    pub basis: Option<Uuid>,
    pub receipt: Option<Value>,
    pub outcome: Option<Result<Outputs, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, bound(deserialize = "Address: Ord + Deserialize<'de>"))]
pub struct Record<Address> {
    pub standing: Option<Request<Address>>,
    pub latest: Option<Request<Address>>,
}

impl<Address> Default for Record<Address> {
    fn default() -> Self { Self { standing: None, latest: None } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Address> Record<Address> {
    #[must_use]
    pub fn basis(&self) -> Option<Uuid> { self.standing.as_ref().map(|request| request.id) }

    #[must_use]
    pub fn is_vacant(&self) -> bool { self.standing.is_none() && self.latest.as_ref().is_none_or(|request| request.outcome.is_some()) }

    #[must_use]
    pub(crate) fn answering<Work>(&self, change: &Change<Address, Work>) -> Option<&Request<Address>> {
        let answers = |request: &&Request<Address>| (request.action, request.basis) == (change.action, change.basis) && !matches!(request.outcome, Some(Err(_)));
        self.latest.iter().chain(&self.standing).find(answers)
    }
}
