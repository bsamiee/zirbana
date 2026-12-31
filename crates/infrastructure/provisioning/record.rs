use core::{mem, ops::ControlFlow};
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
#[cfg(feature = "suppliers")]
use zirbana_accounts::Order;

use crate::errors::{ChangeError, Fault};
use crate::graph::{Action, Change, Conflict, Hold, Reason};
use crate::outputs::Outputs;
use crate::procedure::{Awaited, Withdrawal};
use crate::resources::{Resource, Resources};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ORDERS]

#[cfg(not(feature = "suppliers"))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Order {}

#[cfg(not(feature = "suppliers"))]
impl Order {
    const fn is_open(&self) -> bool { match *self {} }
}

// --- [STATES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Waiting {
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub reason: String,
    pub awaited: Awaited,
}

impl Waiting {
    pub const fn requires_action(&self) -> bool { matches!(self.awaited, Awaited::Action) }
}

#[expect(unevaluated_default_field_value, reason = "the defaults are the same for all resources")]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, bound = "")]
#[schemars(rename = "OpenRequest", bound = "R: JsonSchema")]
pub struct Open<R: Resources> {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub secrets: Option<R::Secrets> = None,
    pub waiting: Option<Waiting> = None,
    pub has_ordered: bool = false,
    pub withdrawal: Option<Withdrawal> = None,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, strum::EnumTryAs, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields, bound = "")]
#[schemars(rename = "RequestState", bound = "R: JsonSchema, R::Outputs: JsonSchema")]
pub enum State<R: Resources> {
    Open(Open<R>),
    Completed {
        #[schemars(with = "String")]
        at: Timestamp,
        outputs: Outputs<R>,
    },
    Rejected {
        #[schemars(with = "String")]
        at: Timestamp,
        reason: String,
    },
}

impl<R: Resources> State<R> {
    pub fn map<S: Resources>(self, secrets: impl FnOnce(R::Secrets) -> Option<S::Secrets>, outputs: impl FnOnce(Outputs<R>) -> Outputs<S>) -> State<S> {
        match self {
            Self::Open(open) => State::Open(Open { secrets: open.secrets.and_then(secrets), ..open }),
            Self::Completed { at, outputs: values } => State::Completed { at, outputs: outputs(values) },
            Self::Rejected { at, reason } => State::Rejected { at, reason },
        }
    }
}

// --- [REQUESTS]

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<serde_json::Value>")]
    pub orders: Vec<Order> = Vec::new(),
    pub state: State<R> = State::Open(Open { .. }),
}

impl<R: Resources> Request<R> {
    pub fn new(action: Action, work: impl Into<R::Work>) -> Self { Self { id: Uuid::new_v4(), at: Timestamp::now(), action, work: work.into(), basis: None, .. } }

    // --- [KINDS]

    pub fn open<K: Resource<R>>(work: K, receipt: K::Receipt) -> Self { Self { receipt: K::into_receipt(receipt), ..Self::new(Action::Run, work) } }

    pub fn completed<K: Resource<R>>(work: K, outputs: K::Outputs) -> Self {
        let request = Self::new(Action::Create, work);
        Self { state: State::Completed { at: request.at, outputs: Outputs::of::<K>(outputs) }, ..request }
    }

    pub fn work_of<K: Resource<R>>(&self) -> Option<&K> { K::work(&self.work) }

    pub fn receipt_of<K: Resource<R>>(&self) -> Option<&K::Receipt> { K::receipt(self.receipt.as_ref()?) }

    pub fn outputs_of<K: Resource<R>>(&self) -> Option<&K::Outputs> { self.outputs()?.values_of::<K>() }

    pub fn secrets_of<K: Resource<R>>(&self) -> Option<&K::Secrets> { K::secrets(self.secrets()?) }

    // --- [STATES]

    pub fn resumed(&self, address: R::Address) -> Change<R> {
        let Self { action, work, scope, protected, basis, .. } = self;
        Change { address, action: *action, reason: Reason::Unfinished, work: work.clone(), basis: *basis, scope: scope.clone(), protected: *protected, .. }
    }

    pub(crate) fn superseded(&self, change: &Change<R>) -> (Box<Change<R>>, Box<Self>) {
        let mut withdrawn = Box::new(self.clone());
        withdrawn.state.try_as_open_mut().into_iter().for_each(|open| open.withdrawal = Some(Withdrawal::Superseded));
        (Box::new(Change { within: change.within, ..self.resumed(change.address.clone()) }), withdrawn)
    }

    pub const fn is_open(&self) -> bool { matches!(self.state, State::Open(_)) }

    pub const fn is_sent(&self) -> bool { self.receipt.is_some() || !matches!(self.state, State::Open(Open { has_ordered: false, .. })) }

    pub fn has_open_order(&self) -> bool { self.orders.iter().any(Order::is_open) }

    pub fn waiting(&self) -> Option<Waiting> {
        let ordered = cfg_select! {
            feature = "suppliers" => self.orders.iter().find_map(Order::awaiting).map(Waiting::from),
            _ => None,
        };
        ordered.or_else(|| self.state.try_as_open_ref()?.waiting.clone())
    }

    pub fn secrets(&self) -> Option<&R::Secrets> { self.state.try_as_open_ref()?.secrets.as_ref() }

    pub const fn withdrawal(&self) -> Option<&Withdrawal> { if let State::Open(open) = &self.state { open.withdrawal.as_ref() } else { None } }

    pub const fn outputs(&self) -> Option<&Outputs<R>> { if let State::Completed { outputs, .. } = &self.state { Some(outputs) } else { None } }

    pub const fn rejection(&self) -> Option<&str> { if let State::Rejected { reason, .. } = &self.state { Some(reason.as_str()) } else { None } }

    pub const fn ended(&self) -> Option<Timestamp> { if let State::Completed { at, .. } | State::Rejected { at, .. } = &self.state { Some(*at) } else { None } }

    pub fn holds(&self) -> impl Iterator<Item = (&R::Address, Hold)> {
        let named = self.references.iter().map(|address| (address, Hold::Reference));
        self.dependencies.iter().map(|address| (address, Hold::Dependency)).chain(named)
    }

    pub fn redacted(self) -> Self { Self { state: self.state.map(|_| None, Outputs::redacted), ..self } }

    // --- [COMPARISON]

    pub(crate) fn has_work_of(&self, other: &Self) -> bool { (self.action, self.basis, &self.scope, &self.work) == (other.action, other.basis, &other.scope, &other.work) }

    pub(crate) fn has_edges_of(&self, other: &Self) -> bool { (&self.dependencies, &self.references, self.protected) == (&other.dependencies, &other.references, other.protected) }

    // --- [ADMISSION]

    pub fn planned(change: &Change<R>, inputs: BTreeMap<R::Address, R::Supplied>, release: Option<Uuid>) -> Self {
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

    fn continued(&self, change: &Change<R>, planned: &Self) -> Option<Self> {
        let (is_resumed, supersedes) = (change.reason == Reason::Unfinished, change.conflict == Conflict::Supersede);
        let is_amended = change.conflict == Conflict::Amend && self.work != planned.work;
        let open = if is_amended { self.amended(planned.work.clone()) } else { self.clone() };
        let is_intended = is_resumed || self.release.is_some() && self.release == planned.release;
        let has_inputs = self.inputs == planned.inputs || supersedes && !self.has_open_order();
        match (&self.dependencies, &planned.dependencies) {
            _ if !open.has_work_of(planned) => None,
            (_, stated) if is_resumed && stated.is_empty() => Some(open),
            (recorded, stated) if has_inputs && (recorded == stated || supersedes || is_intended && recorded.is_empty()) => {
                let (inputs, dependencies, references) = (planned.inputs.clone(), planned.dependencies.clone(), planned.references.clone());
                Some(Self { release: self.release.or(planned.release), inputs, dependencies, references, protected: planned.protected, ..open })
            }
            _ => None,
        }
    }

    fn amended(&self, work: R::Work) -> Self {
        let stays = |order: &&Order| {
            cfg_select! {
                feature = "suppliers" => order.is_open() || order.object().is_some(),
                _ => order.is_open(),
            }
        };
        Self { work, orders: self.orders.iter().filter(stays).cloned().collect(), ..self.clone() }
    }

    fn gives_way(&self, change: &Change<R>) -> bool {
        !self.is_sent() && (matches!(self.state, State::Open(Open { secrets: Some(_), .. })) || change.conflict == Conflict::Supersede && self.action != Action::Remove)
    }

    #[cfg(not(feature = "suppliers"))]
    const fn left(&self, order: Order) -> Option<Self> { match order {} }

    pub(crate) fn leave(&mut self) -> Vec<Self> { mem::take(&mut self.orders).into_iter().filter_map(|order| self.left(order)).collect() }

    pub(crate) fn wait(&mut self, awaited: Option<(&str, Awaited)>) {
        let Some(open) = self.state.try_as_open_mut() else { return };
        let known = open.waiting.take();
        open.waiting = awaited.map(|(reason, awaited)| {
            let since = known.filter(|waiting| waiting.reason == reason).map_or_else(Timestamp::now, |waiting| waiting.since);
            Waiting { since, reason: reason.to_owned(), awaited }
        });
    }

    pub(crate) fn end(&mut self, result: Result<Outputs<R>, String>) {
        let at = Timestamp::now();
        self.state = result.map_or_else(|reason| State::Rejected { at, reason }, |outputs| State::Completed { at, outputs });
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

    pub fn open(&self) -> Option<&Request<R>> { self.latest.as_ref().filter(|request| request.is_open()) }

    pub fn open_mut(&mut self) -> Option<&mut Request<R>> { self.latest.as_mut().filter(|request| request.is_open()) }

    pub(crate) fn is_open(&self, request: Uuid) -> bool { self.open().is_some_and(|open| open.id == request) }

    pub fn removed(&self) -> Option<&Request<R>> { self.latest.as_ref().filter(|request| request.outputs().is_some()) }

    pub fn last(&self) -> Option<&Request<R>> { self.history().next() }

    fn history(&self) -> impl Iterator<Item = &Request<R>> {
        let left = self.abandoned.last().filter(|request| request.basis == self.basis());
        self.latest.iter().chain(left).chain(&self.current)
    }

    pub fn live(&self) -> impl Iterator<Item = &Request<R>> { self.current.iter().chain(&self.abandoned).chain(self.open()) }

    pub fn requests(&self) -> impl Iterator<Item = &Request<R>> { self.current.iter().chain(&self.abandoned).chain(&self.latest) }

    pub fn is_vacant(&self) -> bool { self.live().next().is_none() }

    pub fn is_protected(&self) -> bool { self.current.as_ref().is_some_and(|request| request.protected) }

    pub fn basis(&self) -> Option<Uuid> { self.current.as_ref().map(|request| request.id) }

    pub fn outputs(&self) -> Option<&Outputs<R>> { self.current.as_ref()?.outputs() }

    pub fn outputs_mut(&mut self) -> Option<&mut Outputs<R>> { if let State::Completed { outputs, .. } = &mut self.current.as_mut()?.state { Some(outputs) } else { None } }

    // --- [KINDS]

    pub fn work_of<K: Resource<R>>(&self) -> Option<&K> { self.current.as_ref()?.work_of::<K>() }

    pub fn outputs_of<K: Resource<R>>(&self) -> Option<&K::Outputs> { self.outputs()?.values_of::<K>() }

    pub fn secrets_of<K: Resource<R>>(&self) -> Option<&K::Secrets> { self.outputs()?.secrets_of::<K>() }

    // --- [TRANSITIONS]

    pub fn revise_outputs<K: Resource<R, Outputs: Clone>>(&mut self, revision: impl FnOnce(K::Outputs) -> K::Outputs) {
        let revised = self.outputs_of::<K>().cloned().map(revision).map(K::into_outputs);
        self.outputs_mut().zip(revised).into_iter().for_each(|(outputs, revised)| outputs.values = revised);
    }

    pub fn map<S: Resources>(self, mut describe: impl FnMut(Request<R>) -> Request<S>) -> Record<S> {
        Record { current: self.current.map(&mut describe), abandoned: self.abandoned.into_iter().map(&mut describe).collect(), latest: self.latest.map(describe) }
    }

    pub fn protect(&mut self, protected: bool) { self.current.iter_mut().chain(&mut self.latest).for_each(|request| request.protected = protected); }

    pub fn intend(&mut self, address: &R::Address, request: Request<R>) -> Result<Uuid, ChangeError<R::Address>> {
        let request = match self.open() {
            Some(open) if (open.action, &open.work) == (request.action, &request.work) =>
                Request { release: open.release.or(request.release), receipt: request.receipt.or_else(|| open.receipt.clone()), ..open.clone() },
            Some(open) => return Err(ChangeError { address: address.clone(), request: Some(open.id), fault: Fault::Open }),
            None => Request { protected: self.is_protected(), basis: self.basis(), ..request },
        };
        let id = request.id;
        self.latest = Some(request);
        Ok(id)
    }

    pub fn complete(&mut self, outputs: Outputs<R>) { self.end(Ok(outputs)); }

    pub fn reject(&mut self, reason: String) { self.end(Err(reason)); }

    fn end(&mut self, result: Result<Outputs<R>, String>) {
        if let Some(mut open) = self.latest.take_if(|request| request.is_open()) {
            open.end(result);
            self.place(open);
        }
    }

    pub fn place(&mut self, mut request: Request<R>) {
        (self.current, self.latest) = match request.state {
            State::Open(_) => (self.current.take(), Some(request)),
            State::Completed { .. } if request.action == Action::Remove => (None, Some(request)),
            State::Completed { .. } => (Some(request), None),
            State::Rejected { .. } => {
                self.abandoned.extend(request.leave());
                let is_left = self.abandoned.iter().any(|left| left.id == request.id);
                (self.current.take(), (!is_left).then_some(request))
            }
        };
    }

    pub(crate) fn admit(&self, change: &Change<R>, planned: Box<Request<R>>) -> Result<ControlFlow<Outputs<R>, Box<Request<R>>>, ChangeError<R::Address>> {
        let is_repeated = |last: &&Request<R>| planned.action != Action::Check && last.has_work_of(&planned) && last.has_edges_of(&planned) && last.inputs == planned.inputs;
        let repeated = self.history().find(|last| !last.is_open()).filter(is_repeated).and_then(Request::outputs);
        match self.open() {
            Some(open) if let Some(continued) = open.continued(change, &planned) => Ok(ControlFlow::Continue(Box::new(continued))),
            Some(open) if !open.gives_way(change) => Err(change.refused(Some(open.id), Fault::Open)),
            _ if let Some(outputs) = repeated => Ok(ControlFlow::Break(outputs.clone())),
            _ if self.basis() != planned.basis => Err(change.refused(self.basis(), Fault::Stale)),
            _ if planned.action == Action::Keep => Ok(ControlFlow::Break(self.outputs().cloned().unwrap_or_default())),
            _ => Ok(ControlFlow::Continue(planned)),
        }
    }
}
