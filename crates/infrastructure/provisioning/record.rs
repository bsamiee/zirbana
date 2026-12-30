use core::ops::ControlFlow;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::errors::{ChangeError, Fault};
use crate::graph::{Action, Change, Hold, Reason};
use crate::outputs::Outputs;
use crate::procedure::Withdrawal;
use crate::resources::Resources;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Orders(#[cfg(feature = "suppliers")] pub(crate) Vec<crate::supplier::OrderRecord>, #[cfg(not(feature = "suppliers"))] Vec<serde_json::Value>);

impl Orders {
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.0.is_empty() }

    pub(crate) fn is_sent(&self) -> bool {
        cfg_select! {
            feature = "suppliers" => self.0.iter().any(crate::supplier::OrderRecord::is_sent),
            _ => !self.0.is_empty(),
        }
    }

    #[must_use]
    pub fn is_answered(&self) -> bool {
        cfg_select! {
            feature = "suppliers" => self.0.iter().all(crate::supplier::OrderRecord::is_answered),
            _ => self.0.is_empty(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, bound = "")]
#[schemars(rename = "Outcome", bound = "R: JsonSchema, R::Outputs: JsonSchema")]
pub struct Outcome<R: Resources> {
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub result: Result<Outputs<R>, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Awaited {
    Time,
    NextRun,
    Action,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Waiting {
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub reason: String,
    pub awaited: Awaited,
}

impl Waiting {
    #[must_use]
    pub const fn requires_action(&self) -> bool { matches!(self.awaited, Awaited::Action) }
}

#[expect(unevaluated_default_field_value, reason = "the defaults are the same for all resources")]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, bound = "")]
#[schemars(rename = "Request", bound = "R: JsonSchema, R::Address: JsonSchema, R::Scope: JsonSchema, R::Work: JsonSchema, R::Receipt: JsonSchema, R::Outputs: JsonSchema, R::Supplied: JsonSchema")]
pub struct Request<R: Resources> {
    pub id: Uuid,
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub release: Option<Uuid> = None,
    pub action: Action,
    pub work: R::Work,
    pub inputs: BTreeMap<R::Address, R::Supplied> = BTreeMap::new(),
    pub dependencies: BTreeSet<R::Address> = BTreeSet::new(),
    pub references: BTreeSet<R::Address> = BTreeSet::new(),
    pub scope: Option<R::Scope> = None,
    pub protected: bool = false,
    pub basis: Option<Uuid>,
    pub receipt: Option<R::Receipt> = None,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub secrets: Option<R::Secrets> = None,
    #[serde(default, skip_serializing_if = "Orders::is_empty")]
    #[schemars(with = "Vec<serde_json::Value>")]
    pub orders: Orders = Orders(Vec::new()),
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<Waiting> = None,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub has_ordered: bool = false,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawal: Option<Withdrawal> = None,
    pub outcome: Option<Outcome<R>> = None,
}

impl<R: Resources> Request<R> {
    #[must_use]
    pub fn resumed(&self, address: R::Address) -> Change<R> {
        let Self { action, work, scope, protected, basis, .. } = self;
        Change { address, action: *action, reason: Reason::Unfinished, work: work.clone(), basis: *basis, scope: scope.clone(), protected: *protected, .. }
    }

    pub(crate) fn superseded(&self, change: &Change<R>) -> (Box<Change<R>>, Box<Self>) {
        let former = Change { within: change.within, ..self.resumed(change.address.clone()) };
        (Box::new(former), Box::new(Self { withdrawal: Some(Withdrawal::Superseded), ..self.clone() }))
    }

    #[must_use]
    pub fn is_sent(&self) -> bool { self.receipt.is_some() || self.orders.is_sent() }

    #[must_use]
    pub fn is_rejected(&self) -> bool { self.outcome.as_ref().is_some_and(|outcome| outcome.result.is_err()) }

    #[must_use]
    pub fn outputs(&self) -> Option<&Outputs<R>> { self.outcome.as_ref()?.result.as_ref().ok() }

    pub fn holds(&self) -> impl Iterator<Item = (&R::Address, Hold)> {
        let named = self.references.iter().map(|address| (address, Hold::Reference));
        self.dependencies.iter().map(|address| (address, Hold::Dependency)).chain(named)
    }

    #[must_use]
    pub fn redacted(self) -> Self { Self { secrets: None, outcome: self.outcome.map(|outcome| Outcome { result: outcome.result.map(Outputs::redacted), ..outcome }), ..self } }

    #[must_use]
    pub fn has_edges_of(&self, change: &Change<R>) -> bool { self.references == change.references && self.dependencies.iter().eq(change.needs()) }

    pub(crate) fn is_of(&self, change: &Change<R>) -> bool { self.has_work_of(change) && self.has_edges_of(change) && self.protected == change.protected }

    pub(crate) fn has_work_of(&self, change: &Change<R>) -> bool { (self.action, self.basis, &self.scope, &self.work) == (change.action, change.basis, &change.scope, &change.work) }

    pub(crate) fn planned(change: &Change<R>, inputs: BTreeMap<R::Address, R::Supplied>, release: Option<Uuid>) -> Self {
        Self {
            id: Uuid::new_v4(),
            at: Timestamp::now(),
            release,
            action: change.action,
            work: change.work.clone(),
            inputs,
            dependencies: change.needs().into_iter().cloned().collect(),
            references: change.references.clone(),
            scope: change.scope.clone(),
            protected: change.protected,
            basis: change.basis,
            ..
        }
    }

    fn continued(&self, change: &Change<R>, planned: Self) -> Option<Self> {
        let is_resumed = change.reason == Reason::Unfinished;
        let is_intended = is_resumed || self.release.is_some() && self.release == planned.release;
        let has_inputs = self.inputs == planned.inputs || change.supersedes && self.orders.is_answered();
        match (&self.dependencies, &planned.dependencies) {
            _ if !self.has_work_of(change) => None,
            (_, stated) if is_resumed && stated.is_empty() => Some(self.clone()),
            (recorded, stated) if has_inputs && (recorded == stated || change.supersedes || is_intended && recorded.is_empty()) => {
                let Self { inputs, dependencies, references, protected, release, .. } = planned;
                Some(Self { release: self.release.or(release), inputs, dependencies, references, protected, ..self.clone() })
            }
            _ => None,
        }
    }

    fn gives_way(&self, change: &Change<R>) -> bool { !self.is_sent() && (self.secrets.is_some() || change.supersedes && self.action != Action::Remove) }

    pub(crate) fn wait(&mut self, reason: &str, awaited: Awaited) {
        let known = self.waiting.take().filter(|waiting| waiting.reason == reason);
        self.waiting = Some(Waiting { since: known.map_or_else(Timestamp::now, |waiting| waiting.since), reason: reason.to_owned(), awaited });
    }

    pub(crate) fn end(&mut self, result: Result<Outputs<R>, String>) {
        (self.secrets, self.waiting, self.withdrawal) = (None, None, None);
        self.outcome = Some(Outcome { at: Timestamp::now(), result });
    }
}

// --- [RECORDS]

#[expect(unevaluated_default_field_value, reason = "the defaults are the same for all resources")]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, bound = "")]
#[schemars(rename = "Record", bound = "R: JsonSchema, R::Address: JsonSchema, R::Scope: JsonSchema, R::Work: JsonSchema, R::Receipt: JsonSchema, R::Outputs: JsonSchema, R::Supplied: JsonSchema")]
pub struct Record<R: Resources> {
    pub current: Option<Request<R>> = None,
    pub abandoned: Vec<Request<R>> = Vec::new(),
    pub latest: Option<Request<R>> = None,
}

impl<R: Resources> Default for Record<R> {
    fn default() -> Self { Self { .. } }
}

impl<R: Resources> Record<R> {
    // --- [STATES]

    #[must_use]
    pub fn open(&self) -> Option<&Request<R>> { self.latest.as_ref().filter(|request| request.outcome.is_none()) }

    pub(crate) fn is_open(&self, request: Uuid) -> bool { self.open().is_some_and(|open| open.id == request) }

    #[must_use]
    pub fn removed(&self) -> Option<&Request<R>> { self.latest.as_ref().filter(|request| request.outputs().is_some()) }

    #[must_use]
    pub fn last(&self) -> Option<&Request<R>> { self.open().or_else(|| self.concluded()) }

    fn concluded(&self) -> Option<&Request<R>> {
        let ended = self.latest.as_ref().filter(|request| request.outcome.is_some());
        ended.or_else(|| self.abandoned.last().filter(|request| request.basis == self.basis())).or(self.current.as_ref())
    }

    pub fn live(&self) -> impl Iterator<Item = &Request<R>> { self.current.iter().chain(&self.abandoned).chain(self.open()) }

    pub fn requests(&self) -> impl Iterator<Item = &Request<R>> { self.current.iter().chain(&self.abandoned).chain(&self.latest) }

    #[must_use]
    pub fn is_vacant(&self) -> bool { self.live().next().is_none() }

    #[must_use]
    pub fn is_protected(&self) -> bool { self.current.as_ref().is_some_and(|request| request.protected) }

    #[must_use]
    pub fn basis(&self) -> Option<Uuid> { self.current.as_ref().map(|request| request.id) }

    #[must_use]
    pub fn outputs(&self) -> Option<&Outputs<R>> { self.current.as_ref()?.outputs() }

    pub fn outputs_mut(&mut self) -> Option<&mut Outputs<R>> { self.current.as_mut()?.outcome.as_mut()?.result.as_mut().ok() }

    // --- [TRANSITIONS]

    #[must_use]
    pub fn map<S: Resources>(self, mut describe: impl FnMut(Request<R>) -> Request<S>) -> Record<S> {
        Record { current: self.current.map(&mut describe), abandoned: self.abandoned.into_iter().map(&mut describe).collect(), latest: self.latest.map(describe) }
    }

    pub fn protect(&mut self, protected: bool) { self.current.iter_mut().chain(&mut self.latest).for_each(|request| request.protected = protected); }

    pub fn intend(&mut self, address: &R::Address, action: Action, work: R::Work, receipt: Option<R::Receipt>, release: Option<Uuid>) -> Result<Uuid, ChangeError<R::Address>> {
        let continued = self.latest.take_if(|open| open.outcome.is_none() && (open.action, &open.work) == (action, &work));
        self.open().map_or(Ok(()), |open| Err(ChangeError { address: address.clone(), request: Some(open.id), fault: Fault::Open }))?;
        let (protected, basis) = (self.is_protected(), self.basis());
        let request = continued.unwrap_or_else(|| Request { id: Uuid::new_v4(), at: Timestamp::now(), action, work, protected, basis, .. });
        let id = request.id;
        self.latest = Some(Request { release: request.release.or(release), receipt: receipt.or(request.receipt), ..request });
        Ok(id)
    }

    pub fn complete(&mut self, outputs: Outputs<R>) { self.end(Ok(outputs)); }

    pub fn reject(&mut self, reason: String) { self.end(Err(reason)); }

    fn end(&mut self, result: Result<Outputs<R>, String>) {
        if let Some(mut open) = self.latest.take_if(|request| request.outcome.is_none()) {
            open.end(result);
            self.place(open);
        }
    }

    pub(crate) fn place(&mut self, request: Request<R>) {
        (self.current, self.latest) = match (request.outputs(), request.action) {
            (Some(_), Action::Remove) => (None, Some(request)),
            (Some(_), _) => (Some(request), None),
            (None, _) => (self.current.take(), Some(request)),
        };
    }

    pub(crate) fn admit(&self, change: &Change<R>, planned: Request<R>) -> Result<ControlFlow<Outputs<R>, Box<Request<R>>>, ChangeError<R::Address>> {
        let is_repeated = |last: &&Request<R>| change.action != Action::Check && last.is_of(change) && last.inputs == planned.inputs;
        let repeated = || self.concluded().filter(is_repeated).and_then(Request::outputs);
        match self.open() {
            Some(open) if let Some(continued) = open.continued(change, planned.clone()) => Ok(ControlFlow::Continue(Box::new(continued))),
            Some(open) if !open.gives_way(change) => Err(change.refused(Some(open.id), Fault::Open)),
            _ if let Some(outputs) = repeated() => Ok(ControlFlow::Break(outputs.clone())),
            _ if self.basis() != change.basis => Err(change.refused(self.basis(), Fault::Stale)),
            _ if change.action == Action::Keep => Ok(ControlFlow::Break(self.outputs().cloned().unwrap_or_default())),
            _ => Ok(ControlFlow::Continue(Box::new(planned))),
        }
    }
}
