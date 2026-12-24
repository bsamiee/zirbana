use std::collections::BTreeSet;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::execution::{Fault, Outputs};
use crate::graph::{Action, Change};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, bound(deserialize = "Address: Ord + Deserialize<'de>"))]
pub struct Request<Address> {
    pub id: Uuid,
    pub at: Timestamp,
    pub action: Action,
    pub work: Value,
    pub inputs: Outputs,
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

    pub(crate) fn answer<Work>(&self, change: &Change<Address, Work>, work: &Value, inputs: Option<&Outputs>) -> Result<Option<&Request<Address>>, (Option<Uuid>, Fault)> {
        let is_answer = |request: &&Request<Address>| {
            let is_same = (request.action, request.basis, &request.scope, &request.work) == (change.action, change.basis, &change.scope, work);
            is_same && inputs.is_none_or(|inputs| request.inputs == *inputs) && request.outcome.as_ref().is_none_or(|outcome| outcome.is_ok() && request.protected == change.protected)
        };
        let sent = self.latest.as_ref().filter(|request| request.outcome.is_none() && request.receipt.is_some()).map(|request| request.id);
        match self.latest.iter().chain(&self.standing).find(is_answer) {
            None if sent.is_some() => Err((sent, Fault::Open)),
            None if self.basis() != change.basis => Err((None, Fault::Stale)),
            answer => Ok(answer),
        }
    }
}
