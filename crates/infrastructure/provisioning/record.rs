use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::execution::{ChangeError, Fault, Outputs};
use crate::graph::{Action, Change, Reason};

// --- [TYPES] ---------------------------------------------------------------------------

#[expect(unevaluated_default_field_value, reason = "the defaults are the same for every address")]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, bound(deserialize = "Address: Ord + Deserialize<'de>"))]
pub struct Request<Address> {
    pub id: Uuid,
    pub at: Timestamp,
    pub release: Option<Uuid> = None,
    pub action: Action,
    pub work: Value,
    pub inputs: Outputs,
    pub dependencies: BTreeSet<Address> = BTreeSet::new(),
    pub scope: Option<String> = None,
    pub protected: bool = false,
    pub basis: Option<Uuid>,
    pub receipt: Option<Value> = None,
    pub outcome: Option<Result<Outputs, String>> = None,
    pub ended: Option<Timestamp> = None,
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
    pub fn map(self, describe: impl Fn(Request<Address>) -> Request<Address>) -> Self {
        Self { standing: self.standing.map(&describe), left: self.left.into_iter().map(&describe).collect(), latest: self.latest.map(&describe) }
    }

    #[must_use]
    pub fn outputs(&self) -> Option<&Outputs> { self.standing.as_ref()?.outcome.as_ref()?.as_ref().ok() }

    pub fn outputs_mut(&mut self) -> Option<&mut Outputs> { self.standing.as_mut()?.outcome.as_mut()?.as_mut().ok() }

    pub fn intend(&mut self, action: Action, work: Value, receipt: Value, release: Option<Uuid>) -> Uuid {
        let open = self.latest.take_if(|open| open.outcome.is_none() && (open.action, &open.work) == (action, &work));
        let (inputs, protected, basis) = (Outputs::default(), self.is_protected(), self.basis());
        let request = open.unwrap_or_else(|| Request { id: Uuid::new_v4(), at: Timestamp::now(), action, work, inputs, protected, basis, .. });
        self.latest.insert(Request { release: request.release.or(release), receipt: Some(receipt), ..request }).id
    }

    pub fn complete(&mut self, outputs: Outputs) { self.settle(Ok(outputs)); }

    pub fn reject(&mut self, reason: String) { self.settle(Err(reason)); }

    fn settle(&mut self, outcome: Result<Outputs, String>) {
        if let Some(mut open) = self.latest.take_if(|request| request.outcome.is_none()) {
            open.settle(outcome);
            self.close(open);
        }
    }

    pub(crate) fn close(&mut self, settled: Request<Address>) {
        (self.standing, self.latest) = match (&settled.outcome, settled.action) {
            (Some(Ok(_)), Action::Remove) => (None, Some(settled)),
            (Some(Ok(_)), _) => (Some(settled), None),
            (Some(Err(_)) | None, _) => (self.standing.take(), Some(settled)),
        };
    }

    pub fn protect(&mut self, protected: bool) { self.standing.iter_mut().chain(&mut self.latest).for_each(|request| request.protected = protected); }

    pub(crate) fn answer<Work>(&self, change: &Change<Address, Work>, work: &Value, inputs: Option<&Outputs>) -> Result<Option<&Request<Address>>, ChangeError<Address>>
    where Address: Clone {
        let is_answer = |request: &&Request<Address>| {
            (request.action, request.basis, &request.scope, &request.work) == (change.action, change.basis, &change.scope, work)
                && inputs.is_none_or(|inputs| request.inputs == *inputs)
                && request.outcome.as_ref().is_none_or(|outcome| outcome.is_ok() && request.protected == change.protected)
        };
        match self.open() {
            Some(sent) if is_answer(&sent) => Ok(Some(sent)),
            Some(sent) => Err(change.refused(Some(sent.id), Fault::Open)),
            None => match self.requests().find(is_answer) {
                None if self.basis() != change.basis => Err(change.refused(None, Fault::Stale)),
                answer => Ok(answer),
            },
        }
    }
}

impl<Address> Request<Address> {
    pub fn receipt<T: DeserializeOwned>(&self) -> Result<Option<T>, Fault> { Fault::decoded("receipt", self.receipt.as_ref()) }

    pub(crate) fn submit(&mut self, receipt: &impl Serialize) -> Result<(), Fault> {
        self.receipt = Some(serde_json::to_value(receipt).map_err(|source| Fault::unusable("receipt", source))?);
        Ok(())
    }

    #[must_use]
    pub fn redacted(self) -> Self {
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
