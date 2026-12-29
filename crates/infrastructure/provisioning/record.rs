use core::ops::ControlFlow;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use uuid::Uuid;

use crate::errors::{ChangeError, Fault};
use crate::graph::{Action, Change, Hold, Reason};
use crate::outputs::Outputs;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Outcome {
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub result: Result<Outputs, String>,
}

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
    pub references: BTreeSet<Address> = BTreeSet::new(),
    pub scope: Option<String> = None,
    pub protected: bool = false,
    pub basis: Option<Uuid>,
    pub receipt: Option<Value> = None,
    pub outcome: Option<Outcome> = None,
}

impl<Address> Request<Address> {
    #[must_use]
    pub fn resumed(&self, address: Address) -> Change<Address, Value> {
        let Self { action, work, scope, protected, basis, .. } = self;
        Change { address, action: *action, reason: Reason::Unfinished, work: work.clone(), basis: *basis, scope: scope.clone(), protected: *protected, .. }
    }

    pub fn receipt<T: DeserializeOwned>(&self) -> Result<Option<T>, serde_path_to_error::Error<serde_json::Error>> { self.receipt.as_ref().map(serde_path_to_error::deserialize).transpose() }

    #[must_use]
    pub fn outputs(&self) -> Option<&Outputs> { self.outcome.as_ref()?.result.as_ref().ok() }

    pub fn holds(&self) -> impl Iterator<Item = (&Address, Hold)> {
        let named = self.references.iter().map(|address| (address, Hold::Reference));
        self.dependencies.iter().map(|address| (address, Hold::Dependency)).chain(named)
    }

    #[must_use]
    pub fn redacted(self) -> Self {
        let public = |outputs: Outputs| Outputs { secrets: BTreeMap::new(), ..outputs };
        Self { inputs: public(self.inputs), outcome: self.outcome.map(|outcome| Outcome { at: outcome.at, result: outcome.result.map(public) }), ..self }
    }

    pub(crate) fn submit(&mut self, receipt: &impl Serialize) -> Result<(), Fault> {
        serde_json::to_value(receipt).map(|receipt| self.receipt = Some(receipt)).map_err(|source| Fault::malformed("receipt", source))
    }

    pub(crate) fn end(&mut self, result: Result<Outputs, String>) { self.outcome = Some(Outcome { at: Timestamp::now(), result }); }

    fn has_work_of<Work>(&self, change: &Change<Address, Work>, work: &Value) -> bool { (self.action, self.basis, &self.scope, &self.work) == (change.action, change.basis, &change.scope, work) }
}

impl<Address: Ord> Request<Address> {
    #[must_use]
    pub fn has_edges_of<Work>(&self, change: &Change<Address, Work>) -> bool { self.references == change.references && self.dependencies.iter().eq(change.needs()) }

    pub(crate) fn is_of<Work>(&self, change: &Change<Address, Work>, work: &Value) -> bool { self.has_work_of(change, work) && self.has_edges_of(change) && self.protected == change.protected }
}

impl<Address: Clone + Ord> Request<Address> {
    pub(crate) fn planned<Work>(change: &Change<Address, Work>, work: Value, inputs: Outputs, release: Option<Uuid>) -> Self {
        Self {
            id: Uuid::new_v4(),
            at: Timestamp::now(),
            release,
            action: change.action,
            work,
            inputs,
            dependencies: change.needs().into_iter().cloned().collect(),
            references: change.references.clone(),
            scope: change.scope.clone(),
            protected: change.protected,
            basis: change.basis,
            ..
        }
    }

    fn continued<Work>(&self, change: &Change<Address, Work>, planned: Self) -> Option<Self> {
        let is_resumed = change.reason == Reason::Unfinished;
        let is_intended = is_resumed || self.release.is_some() && self.release == planned.release;
        match (&self.dependencies, &planned.dependencies) {
            _ if !self.has_work_of(change, &planned.work) => None,
            (_, stated) if is_resumed && stated.is_empty() => Some(self.clone()),
            (recorded, stated) if self.inputs == planned.inputs && (recorded == stated || is_intended && recorded.is_empty()) =>
                Some(Self { id: self.id, at: self.at, release: self.release.or(planned.release), receipt: self.receipt.clone(), ..planned }),
            _ => None,
        }
    }
}

// --- [RECORDS]

#[expect(unevaluated_default_field_value, reason = "the defaults are the same for every address")]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields, bound(deserialize = "Address: Ord + Deserialize<'de>"))]
pub struct Record<Address> {
    pub current: Option<Request<Address>> = None,
    pub abandoned: Vec<Request<Address>> = Vec::new(),
    pub latest: Option<Request<Address>> = None,
}

impl<Address> Default for Record<Address> {
    fn default() -> Self { Self { .. } }
}

impl<Address> Record<Address> {
    #[must_use]
    pub fn open(&self) -> Option<&Request<Address>> { self.latest.as_ref().filter(|request| request.outcome.is_none()) }

    #[must_use]
    pub fn removed(&self) -> Option<&Request<Address>> { self.latest.as_ref().filter(|request| request.outputs().is_some()) }

    #[must_use]
    pub fn last(&self) -> Option<&Request<Address>> { self.latest.as_ref().or_else(|| self.abandoned.last().filter(|request| request.basis == self.basis())).or(self.current.as_ref()) }

    pub fn live(&self) -> impl Iterator<Item = &Request<Address>> { self.current.iter().chain(&self.abandoned).chain(self.open()) }

    pub fn requests(&self) -> impl Iterator<Item = &Request<Address>> { self.current.iter().chain(&self.abandoned).chain(&self.latest) }

    #[must_use]
    pub fn is_vacant(&self) -> bool { self.live().next().is_none() }

    #[must_use]
    pub fn is_protected(&self) -> bool { self.current.as_ref().is_some_and(|request| request.protected) }

    #[must_use]
    pub fn basis(&self) -> Option<Uuid> { self.current.as_ref().map(|request| request.id) }

    #[must_use]
    pub fn outputs(&self) -> Option<&Outputs> { self.current.as_ref()?.outputs() }

    pub fn outputs_mut(&mut self) -> Option<&mut Outputs> { self.current.as_mut()?.outcome.as_mut()?.result.as_mut().ok() }

    #[must_use]
    pub fn map(self, describe: impl Fn(Request<Address>) -> Request<Address>) -> Self { self.try_map::<!>(|request| Ok(describe(request))).into_ok() }

    pub fn try_map<E>(self, describe: impl Fn(Request<Address>) -> Result<Request<Address>, E>) -> Result<Self, E> {
        Ok(Self { current: self.current.map(&describe).transpose()?, abandoned: self.abandoned.into_iter().map(&describe).collect::<Result<_, _>>()?, latest: self.latest.map(describe).transpose()? })
    }

    pub fn protect(&mut self, protected: bool) { self.current.iter_mut().chain(&mut self.latest).for_each(|request| request.protected = protected); }

    pub fn intend(&mut self, address: &Address, action: Action, work: Value, receipt: Value, release: Option<Uuid>) -> Result<Uuid, ChangeError<Address>>
    where Address: Clone {
        let continued = self.latest.take_if(|open| open.outcome.is_none() && (open.action, &open.work) == (action, &work));
        self.open().map_or(Ok(()), |open| Err(ChangeError { address: address.clone(), request: Some(open.id), fault: Fault::Open }))?;
        let (protected, basis) = (self.is_protected(), self.basis());
        let request = continued.unwrap_or_else(|| Request { id: Uuid::new_v4(), at: Timestamp::now(), action, work, inputs: Outputs::default(), protected, basis, .. });
        let id = request.id;
        self.latest = Some(Request { release: request.release.or(release), receipt: Some(receipt), ..request });
        Ok(id)
    }

    pub fn complete(&mut self, outputs: Outputs) { self.end(Ok(outputs)); }

    pub fn reject(&mut self, reason: String) { self.end(Err(reason)); }

    fn end(&mut self, result: Result<Outputs, String>) {
        if let Some(mut open) = self.latest.take_if(|request| request.outcome.is_none()) {
            open.end(result);
            self.place(open);
        }
    }

    pub(crate) fn place(&mut self, request: Request<Address>) {
        (self.current, self.latest) = match (request.outputs(), request.action) {
            (Some(_), Action::Remove) => (None, Some(request)),
            (Some(_), _) => (Some(request), None),
            (None, _) => (self.current.take(), Some(request)),
        };
    }
}

impl<Address: Clone + Ord> Record<Address> {
    pub(crate) fn admit<Work>(&self, change: &Change<Address, Work>, planned: Request<Address>) -> Result<ControlFlow<Outputs, Request<Address>>, ChangeError<Address>> {
        let is_repeated = |last: &&Request<Address>| change.action != Action::Check && last.is_of(change, &planned.work) && last.inputs == planned.inputs;
        let repeated = || self.last().filter(is_repeated).and_then(|last| Some((last.id, last.outputs()?)));
        match self.open() {
            Some(open) => open.continued(change, planned).map(ControlFlow::Continue).ok_or_else(|| change.refused(Some(open.id), Fault::Open)),
            None if let Some((id, outputs)) = repeated() => change.accept(outputs.clone(), Some(id)).map(ControlFlow::Break),
            None if self.basis() != change.basis => Err(change.refused(self.basis(), Fault::Stale)),
            None if change.action == Action::Keep => change.accept(self.outputs().cloned().unwrap_or_default(), self.basis()).map(ControlFlow::Break),
            None => Ok(ControlFlow::Continue(planned)),
        }
    }
}
