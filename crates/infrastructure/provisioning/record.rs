use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::execution::{Fault, Outputs};
use crate::graph::{Action, Change, Reason};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[expect(unevaluated_default_field_value, reason = "the default is the same for every address")]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, bound(deserialize = "Address: Ord + Deserialize<'de>"))]
pub struct Record<Address> {
    pub standing: Option<Request<Address>>,
    pub left: Vec<Request<Address>> = Vec::new(),
    pub latest: Option<Request<Address>>,
}

impl<Address> Default for Record<Address> {
    fn default() -> Self { Self { standing: None, latest: None, .. } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Address> Record<Address> {
    #[must_use]
    pub fn basis(&self) -> Option<Uuid> { self.standing.as_ref().map(|request| request.id) }

    pub fn requests(&self) -> impl Iterator<Item = &Request<Address>> { self.standing.iter().chain(&self.left).chain(&self.latest) }

    pub fn live(&self) -> impl Iterator<Item = &Request<Address>> { self.standing.iter().chain(&self.left).chain(self.open()) }

    #[must_use]
    pub fn open(&self) -> Option<&Request<Address>> { self.latest.as_ref().filter(|request| request.outcome.is_none()) }

    #[must_use]
    pub fn removed(&self) -> Option<&Outputs> {
        let ended = self.latest.as_ref().filter(|request| self.standing.is_none() && request.action == Action::Remove)?;
        ended.outcome.as_ref()?.as_ref().ok()
    }

    #[must_use]
    pub fn is_vacant(&self) -> bool { self.live().next().is_none() }

    #[must_use]
    pub fn is_protected(&self) -> bool { self.standing.as_ref().is_some_and(|request| request.protected) }

    #[must_use]
    pub fn redacted(self) -> Self { Self { standing: self.standing.map(Request::redacted), left: self.left.into_iter().map(Request::redacted).collect(), latest: self.latest.map(Request::redacted) } }

    #[must_use]
    pub fn outputs(&self) -> Option<&Outputs> { self.standing.as_ref()?.outcome.as_ref()?.as_ref().ok() }

    pub fn outputs_mut(&mut self) -> Option<&mut Outputs> { self.standing.as_mut()?.outcome.as_mut()?.as_mut().ok() }

    pub fn intend(&mut self, action: Action, work: Value, receipt: Value) -> Uuid
    where Address: Ord {
        let open = self.latest.take_if(|open| open.outcome.is_none() && (open.action, &open.work) == (action, &work));
        let request = Request { receipt: Some(receipt), ..open.unwrap_or_else(|| Request { protected: self.is_protected(), ..Request::opened(action, work, self.basis()) }) };
        self.latest.insert(request).id
    }

    pub fn complete(&mut self, outputs: Outputs) {
        if let Some(mut open) = self.latest.take_if(|request| request.outcome.is_none()) {
            open.settle(Ok(outputs));
            self.standing = Some(open);
        }
    }

    pub fn protect(&mut self, protected: bool) { self.standing.iter_mut().chain(&mut self.latest).for_each(|request| request.protected = protected); }

    pub fn reject(&mut self, reason: String) {
        if let Some(open) = self.latest.as_mut().filter(|request| request.outcome.is_none()) {
            open.settle(Err(reason));
        }
    }

    pub(crate) fn answer<Work>(&self, change: &Change<Address, Work>, work: &Value, inputs: Option<&Outputs>) -> Result<Option<&Request<Address>>, (Option<Uuid>, Fault)> {
        let is_answer = |request: &&Request<Address>| {
            let is_same = (request.action, request.basis, &request.scope, &request.work) == (change.action, change.basis, &change.scope, work);
            is_same
                && inputs.is_none_or(|inputs| change.inputs.is_empty() || request.inputs == *inputs)
                && request.outcome.as_ref().is_none_or(|outcome| outcome.is_ok() && request.protected == change.protected)
        };
        match self.open() {
            Some(sent) if is_answer(&sent) => Ok(Some(sent)),
            Some(sent) => Err((Some(sent.id), Fault::Open)),
            None => match self.requests().find(is_answer) {
                None if self.basis() != change.basis => Err((None, Fault::Stale)),
                answer => Ok(answer),
            },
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

    pub(crate) fn settle(&mut self, outcome: Result<Outputs, String>) { (self.outcome, self.ended) = (Some(outcome), Some(Timestamp::now())); }
}

impl<Address: Clone + Ord> Request<Address> {
    #[must_use]
    pub fn resumed(&self, address: Address) -> Change<Address, Value> {
        let Self { action, work, scope, protected, basis, .. } = self.clone();
        Change { address, action, reason: Reason::Unfinished, work, basis, scope, protected, .. }
    }
}
