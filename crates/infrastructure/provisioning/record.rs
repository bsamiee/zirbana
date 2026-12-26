use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use uuid::Uuid;

use crate::execution::{ChangeError, Fault, Outputs};
use crate::graph::{Action, Change, Reason};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[expect(unevaluated_default_field_value, reason = "the defaults are the same for every address")]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields, bound(deserialize = "Address: Ord + Deserialize<'de>"))]
pub struct Request<Address> {
    pub id: Uuid,
    #[schemars(with = "String")]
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
    #[schemars(with = "Option<String>")]
    pub ended: Option<Timestamp> = None,
}

impl<Address> Request<Address> {
    #[must_use]
    pub fn resumed(&self, address: Address) -> Change<Address, Value> {
        let Self { action, work, scope, protected, basis, .. } = self;
        Change { address, action: *action, reason: Reason::Unfinished, work: work.clone(), basis: *basis, scope: scope.clone(), protected: *protected, .. }
    }

    pub fn receipt<T: DeserializeOwned>(&self) -> Result<Option<T>, Fault> { Fault::decoded("receipt", self.receipt.as_ref()) }

    #[must_use]
    pub fn redacted(self) -> Self {
        let without_secrets = |outputs: Outputs| Outputs { secrets: BTreeMap::new(), ..outputs };
        Self { inputs: without_secrets(self.inputs), outcome: self.outcome.map(|outcome| outcome.map(without_secrets)), ..self }
    }

    pub(crate) fn submit(&mut self, receipt: &impl Serialize) -> Result<(), Fault> {
        serde_json::to_value(receipt).map(|value| self.receipt = Some(value)).map_err(|source| Fault::unusable("receipt", source))
    }

    pub(crate) fn settle(&mut self, outcome: Result<Outputs, String>) { (self.outcome, self.ended) = (Some(outcome), Some(Timestamp::now())); }

    pub(crate) fn matches<Work>(&self, change: &Change<Address, Work>, work: &Value) -> bool {
        (self.action, self.basis, &self.scope, &self.work) == (change.action, change.basis, &change.scope, work)
    }
}

// --- [RECORDS]

#[expect(unevaluated_default_field_value, reason = "the default is the same for every address")]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields, bound(deserialize = "Address: Ord + Deserialize<'de>"))]
pub struct Record<Address> {
    pub standing: Option<Request<Address>>,
    pub left: Vec<Request<Address>> = Vec::new(),
    pub latest: Option<Request<Address>>,
}

impl<Address> Default for Record<Address> {
    fn default() -> Self { Self { standing: None, latest: None, .. } }
}

impl<Address> Record<Address> {
    #[must_use]
    pub fn basis(&self) -> Option<Uuid> { self.standing.as_ref().map(|request| request.id) }

    pub fn requests(&self) -> impl Iterator<Item = &Request<Address>> { self.standing.iter().chain(&self.left).chain(&self.latest) }

    pub(crate) fn current(&self) -> Option<&Request<Address>> { self.latest.as_ref().or_else(|| self.left.last().filter(|request| request.basis == self.basis())).or(self.standing.as_ref()) }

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
    pub fn map(self, describe: impl Fn(Request<Address>) -> Request<Address>) -> Self { self.try_map::<!>(|request| Ok(describe(request))).into_ok() }

    pub fn try_map<E>(self, describe: impl Fn(Request<Address>) -> Result<Request<Address>, E>) -> Result<Self, E> {
        Ok(Self { standing: self.standing.map(&describe).transpose()?, left: self.left.into_iter().map(&describe).collect::<Result<_, _>>()?, latest: self.latest.map(describe).transpose()? })
    }

    #[must_use]
    pub fn outputs(&self) -> Option<&Outputs> { self.standing.as_ref()?.outcome.as_ref()?.as_ref().ok() }

    pub fn outputs_mut(&mut self) -> Option<&mut Outputs> { self.standing.as_mut()?.outcome.as_mut()?.as_mut().ok() }

    pub fn intend(&mut self, address: &Address, action: Action, work: Value, receipt: Value, release: Option<Uuid>) -> Result<Uuid, ChangeError<Address>>
    where Address: Clone {
        let (protected, basis) = (self.is_protected(), self.basis());
        let request = match &mut self.latest {
            Some(open) if open.outcome.is_none() => {
                ((open.action, &open.work) == (action, &work)).ok_or_else(|| ChangeError { address: address.clone(), request: Some(open.id), fault: Fault::Open })?;
                open
            }
            latest => latest.insert(Request { id: Uuid::new_v4(), at: Timestamp::now(), action, work, inputs: Outputs::default(), protected, basis, .. }),
        };
        request.release = request.release.or(release);
        request.receipt = Some(receipt);
        Ok(request.id)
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
}
