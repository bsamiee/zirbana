use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::execution::{Fault, Outputs};
use crate::graph::{Action, Change, Reason};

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
    pub ended: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, bound(deserialize = "Address: Ord + Deserialize<'de>"))]
pub struct Record<Address> {
    pub standing: Option<Request<Address>>,
    pub beside: Vec<Request<Address>>,
    pub latest: Option<Request<Address>>,
}

impl<Address> Default for Record<Address> {
    fn default() -> Self { Self { standing: None, beside: Vec::new(), latest: None } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Address> Record<Address> {
    #[must_use]
    pub fn basis(&self) -> Option<Uuid> { self.standing.as_ref().map(|request| request.id) }

    pub fn requests(&self) -> impl Iterator<Item = &Request<Address>> { self.held().chain(&self.latest) }

    pub fn live(&self) -> impl Iterator<Item = &Request<Address>> { self.held().chain(self.open()) }

    pub fn left(&self) -> impl Iterator<Item = &Request<Address>> { self.held().filter(|request| request.outputs().is_none()) }

    pub(crate) fn held(&self) -> impl Iterator<Item = &Request<Address>> { self.standing.iter().chain(&self.beside) }

    #[must_use]
    pub fn open(&self) -> Option<&Request<Address>> { self.latest.as_ref().filter(|request| request.outcome.is_none()) }

    #[must_use]
    pub fn removed(&self) -> Option<&Outputs> { self.latest.as_ref().filter(|request| self.standing.is_none() && request.action == Action::Remove)?.outputs() }

    #[must_use]
    pub fn is_vacant(&self) -> bool { self.live().next().is_none() }

    #[must_use]
    pub fn is_protected(&self) -> bool { self.held().any(|request| request.protected) }

    #[must_use]
    pub fn redacted(self) -> Self {
        Self { standing: self.standing.map(Request::redacted), beside: self.beside.into_iter().map(Request::redacted).collect(), latest: self.latest.map(Request::redacted) }
    }

    #[must_use]
    pub fn outputs(&self) -> Option<&Outputs> { self.held().find_map(Request::outputs) }

    pub fn intend(&mut self, action: Action, work: Value, receipt: Value) -> Uuid
    where Address: Ord {
        let open = self.latest.take_if(|open| open.outcome.is_none() && (open.action, &open.work) == (action, &work));
        let request = Request { receipt: Some(receipt), ..open.unwrap_or_else(|| Request::opened(action, work, self.basis())) };
        self.latest.insert(request).id
    }

    pub fn complete(&mut self, outputs: Outputs) {
        if let Some(mut open) = self.latest.take_if(|request| request.outcome.is_none()) {
            open.settle(Ok(outputs));
            self.standing = Some(open);
        }
    }

    pub fn protect(&mut self, protected: bool) { self.standing.iter_mut().chain(&mut self.beside).chain(&mut self.latest).for_each(|request| request.protected = protected); }

    pub fn reject(&mut self, reason: String) {
        if let Some(open) = self.latest.as_mut().filter(|request| request.outcome.is_none()) {
            open.settle(Err(reason));
        }
    }

    #[must_use]
    pub fn has_begun(&self, change: &Change<Address, impl Serialize>) -> bool {
        let answer = serde_json::to_value(&change.work).ok().and_then(|work| self.answer(change, &work, None).ok()?);
        answer.is_some_and(|request| change.reason != Reason::Unfinished || request.outcome.is_some())
    }

    pub(crate) fn answer<Work>(&self, change: &Change<Address, Work>, work: &Value, inputs: Option<&Outputs>) -> Result<Option<&Request<Address>>, (Option<Uuid>, Fault)> {
        let is_answer = |request: &&Request<Address>| {
            let is_same = (request.action, request.basis, &request.scope, &request.work) == (change.action, change.basis, &change.scope, work);
            is_same
                && inputs.is_none_or(|inputs| change.inputs.is_empty() || request.inputs == *inputs)
                && request.outcome.as_ref().is_none_or(|outcome| outcome.is_ok() && request.protected == change.protected)
        };
        let sent = self.latest.as_ref().filter(|request| request.outcome.is_none() && request.receipt.is_some()).map(|request| request.id);
        match self.latest.iter().chain(self.held()).find(is_answer) {
            None if sent.is_some() => Err((sent, Fault::Open)),
            None if self.basis() != change.basis => Err((None, Fault::Stale)),
            answer => Ok(answer),
        }
    }
}

impl<Address> Request<Address> {
    pub(crate) fn opened(action: Action, work: Value, basis: Option<Uuid>) -> Self {
        let (inputs, dependencies) = (Outputs::default(), BTreeSet::new());
        Self { id: Uuid::new_v4(), at: Timestamp::now(), action, work, inputs, dependencies, scope: None, protected: false, basis, receipt: None, outcome: None, ended: None }
    }

    fn redacted(self) -> Self {
        let public = |held: Outputs| Outputs { secrets: BTreeMap::new(), ..held };
        Self { inputs: public(self.inputs), outcome: self.outcome.map(|outcome| outcome.map(public)), ..self }
    }

    fn outputs(&self) -> Option<&Outputs> { self.outcome.as_ref()?.as_ref().ok() }

    pub(crate) fn settle(&mut self, outcome: Result<Outputs, String>) { (self.outcome, self.ended) = (Some(outcome), Some(Timestamp::now())); }
}

impl<Address: Clone + Ord> Request<Address> {
    #[must_use]
    pub fn resumed(&self, address: Address) -> Change<Address, Value> {
        let Self { action, work, scope, protected, basis, .. } = self.clone();
        Change { address, action, reason: Reason::Unfinished, work, basis, scope, protected, .. }
    }
}
