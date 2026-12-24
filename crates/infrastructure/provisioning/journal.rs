use core::error::Error;
use core::fmt::{Debug, Display};
use core::num::NonZero;
use std::collections::BTreeSet;
use std::sync::OnceLock;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;
use uuid::Uuid;

use crate::change::{Action, Basis, Key, Prior, differences};
use crate::execution::{Event, Execution, Outputs, Status, Task};
use crate::graph::Graph;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, bound(serialize = "Address: Ord + Serialize", deserialize = "Address: Ord + Deserialize<'de>"))]
pub struct Intent<Address> {
    pub inputs: Value,
    pub account: Option<String>,
    pub dependencies: BTreeSet<Address>,
    pub protected: bool,
}

impl<Address> From<Value> for Intent<Address> {
    fn from(inputs: Value) -> Self { Self { inputs, account: None, dependencies: BTreeSet::new(), protected: false } }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, bound(serialize = "Address: Ord + Serialize", deserialize = "Address: Ord + Deserialize<'de>"))]
pub struct Request<Address> {
    pub id: Uuid,
    pub action: Action,
    pub intent: Intent<Address>,
    pub basis: Basis,
    pub receipt: Option<Value>,
    pub outputs: Outputs,
    pub outcome: Option<Outcome>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    Applied,
    Rejected { reason: String },
    Absent,
    Found,
}

pub trait Journal<Address> {
    type Error: Error;

    fn requests(&self, address: &Address) -> impl Future<Output = Result<Vec<Request<Address>>, Self::Error>>;

    fn intend(&self, key: &Key<Address>, intent: &Intent<Address>, basis: &Basis) -> impl Future<Output = Result<Uuid, Self::Error>>;

    fn record(&self, address: &Address, request: &Request<Address>) -> impl Future<Output = Result<(), Self::Error>>;

    fn require_current(&self) -> impl Future<Output = Result<(), Self::Error>>;
}

// --- [REFUSALS]

#[derive(Debug, thiserror::Error)]
pub enum Fault {
    #[error("{}", drift(expected.as_ref(), observed.as_ref()))]
    Drifted { expected: Option<Value>, observed: Option<Value> },
    #[error("is visible without a recorded request{}", owner.map_or_else(String::new, |owner| format!(", and belongs to {owner}")))]
    Unowned { owner: Option<Uuid> },
    #[error("was not found at its declared native identity")]
    Absent,
    #[error("does not support {capability}")]
    Unsupported { capability: String },
    #[error("has a different open request {request}. Finish or settle it first")]
    Open { request: Uuid },
    #[error("was changed by request {request} after this plan was made")]
    Superseded { request: Uuid },
    #[error("has no recorded request to observe")]
    Unrequested,
    #[error("is protected. Apply a change that clears its protection first")]
    Protected,
    #[error("rejected request {request}: {reason}")]
    Rejected { request: Uuid, reason: String },
    #[error("has request {request} with an unknown outcome, as {reason}. Settle it as absent or as a named object before ordering again")]
    Unresolved { request: Uuid, reason: String },
    #[error("has unfinished request {request}, as {reason}")]
    Unfinished { request: Uuid, reason: String },
    #[error("still has its predecessor {object} after request {request}")]
    Predecessor { request: Uuid, object: String },
    #[error("has no usable input `{name}`")]
    Input { name: String, source: Option<serde_path_to_error::Error<serde_json::Error>> },
    #[error("has outputs that differ from its declared ones: {0}")]
    Output(String),
    #[error("has an unreadable receipt")]
    Receipt(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("could not be written as JSON")]
    Encode(#[from] serde_json::Error),
}

#[derive(Debug, derive_more::Display)]
#[display("{address} {fault}")]
pub struct Refusal<Address> {
    pub address: Address,
    pub fault: Fault,
}

impl<Address: Debug + Display> Error for Refusal<Address> {
    fn source(&self) -> Option<&(dyn Error + 'static)> { self.fault.source() }
}

// --- [PROVISIONING]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    Submit,
    Observe,
}

#[derive(Debug, Clone, Copy)]
pub struct Provisioning<J> {
    pub journal: J,
    pub policy: Policy,
    pub deadline: Option<Instant>,
}

#[derive(Debug)]
pub struct Step<'run, J, Address> {
    pub run: &'run Provisioning<J>,
    pub task: &'run Task<'run, Address>,
    pub request: Request<Address>,
    pub(crate) receipt: OnceLock<Value>,
}

impl<J, Address: Clone + Display> Step<'_, J, Address> {
    pub fn require_basis(&self, found: Option<&impl Serialize>) -> Result<(), Refusal<Address>> {
        let observed = Prior::of(found).map_err(|error| self.task.refused(error.into()))?;
        match &self.request.basis.observed {
            Some(expected) if *expected != observed => Err(self.task.refused(Fault::Drifted { expected: expected.clone().into(), observed: observed.into() })),
            Some(_) | None => Ok(()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<J> Provisioning<J> {
    pub async fn execute<Address, E>(
        &self,
        graph: &Graph<Address>,
        limit: NonZero<usize>,
        events: &(dyn Fn(Event<Address>) + Send + Sync),
        apply: impl AsyncFn(&Step<'_, J, Address>) -> Result<Outputs, E>,
    ) -> Execution<Address, E>
    where
        Address: Clone + Debug + Display + Ord,
        J: Journal<Address>,
        E: Error + From<J::Error> + From<Refusal<Address>>,
    {
        graph.execute(limit, events, async |task| self.perform(graph, task, &apply).await).await
    }

    async fn perform<Address, E>(&self, graph: &Graph<Address>, task: &Task<'_, Address>, apply: &impl AsyncFn(&Step<'_, J, Address>) -> Result<Outputs, E>) -> Result<Outputs, E>
    where
        Address: Clone + Debug + Display + Ord,
        J: Journal<Address>,
        E: From<J::Error> + From<Refusal<Address>>,
    {
        let (change, key, intent) = (task.change, task.change.key(), task.intent());
        let requests = self.journal.requests(&change.address).await?;
        let decided = change.basis.request.and_then(|basis| requests.iter().position(|request| request.id == basis)).map_or(0, |basis| basis + 1);
        let mut since = requests.iter().skip(decided).filter(|request| !matches!(request.outcome, Some(Outcome::Rejected { .. } | Outcome::Absent)));
        let performed = since.clone().rev().find(|request| request.action == change.action && request.intent == intent);
        let request = match performed {
            Some(request) => {
                self.journal.require_current().await?;
                request.clone()
            }
            None => {
                let expected = |action: Action| matches!(action, Action::Backup | Action::Retain) || graph.changes().any(|other| other.address == change.address && other.action == action);
                since.find(|request| !expected(request.action)).map_or(Ok(()), |request| Err(task.refused(Fault::Superseded { request: request.id })))?;
                self.request::<Address, E>(&key, intent, change.basis.clone(), &requests).await?
            }
        };
        task.report(Status::Requested { request: request.id, resumed: requests.iter().any(|recorded| recorded.id == request.id) });
        if request.outcome.is_some() && request.outputs.differs(&change.outputs).is_none() {
            return Ok(request.outputs);
        }
        let step = Step { run: self, task, request, receipt: OnceLock::new() };
        let outputs = apply(&step).await?;
        outputs.differs(&change.outputs).map_or(Ok(()), |fault| Err(task.refused(fault)))?;
        if step.request.outcome.is_none() {
            let receipt = step.receipt.into_inner().or_else(|| step.request.receipt.clone());
            self.journal.record(&change.address, &Request { receipt, outputs: outputs.clone(), outcome: Some(Outcome::Applied), ..step.request }).await?;
        }
        Ok(outputs)
    }

    pub async fn intend<Address, E>(&self, key: &Key<Address>, intent: Intent<Address>) -> Result<Uuid, E>
    where
        Address: Clone + PartialEq,
        J: Journal<Address>,
        E: From<J::Error> + From<Refusal<Address>>,
    {
        let requests = self.journal.requests(&key.address).await?;
        self.request::<Address, E>(key, intent, Basis::default(), &requests).await.map(|request| request.id)
    }

    pub(crate) async fn request<Address, E>(&self, key: &Key<Address>, intent: Intent<Address>, basis: Basis, requests: &[Request<Address>]) -> Result<Request<Address>, E>
    where
        Address: Clone + PartialEq,
        J: Journal<Address>,
        E: From<J::Error> + From<Refusal<Address>>,
    {
        let refused = |fault| Err(Refusal { address: key.address.clone(), fault }.into());
        match (requests.iter().rev().find(|request| request.outcome.is_none()), self.policy) {
            (Some(open), _) if open.action == key.action && open.intent == intent => Ok(open.clone()),
            (Some(open), _) => refused(Fault::Open { request: open.id }),
            (None, Policy::Observe) => refused(Fault::Unrequested),
            (None, Policy::Submit) if matches!(key.action, Action::Replace | Action::Retire) && protects(requests) => refused(Fault::Protected),
            (None, Policy::Submit) => {
                let id = self.journal.intend(key, &intent, &basis).await?;
                Ok(Request { id, action: key.action, intent, basis, receipt: None, outputs: Outputs::default(), outcome: None })
            }
        }
    }

    pub async fn forget<Address, E>(&self, address: &Address) -> Result<Option<Uuid>, E>
    where
        Address: Clone + PartialEq,
        J: Journal<Address>,
        E: From<J::Error> + From<Refusal<Address>>,
    {
        let requests = self.journal.requests(address).await?;
        let held = since_removal(&requests);
        if held.iter().all(|request| matches!(request.outcome, Some(Outcome::Rejected { .. } | Outcome::Absent))) {
            return Ok(None);
        }
        let open = held.iter().find(|request| request.action == Action::Retire && request.outcome.is_none());
        let intent = open.map_or_else(|| Value::Null.into(), |request| request.intent.clone());
        let request = self.request::<Address, E>(&Key { address: address.clone(), action: Action::Retire }, intent, Basis::default(), &requests).await?;
        let id = request.id;
        self.journal.record(address, &Request { outcome: Some(Outcome::Applied), ..request }).await?;
        Ok(Some(id))
    }
}

pub(crate) fn since_removal<Address>(requests: &[Request<Address>]) -> &[Request<Address>] {
    let removed = requests.iter().rposition(|request| request.action == Action::Retire && request.outcome == Some(Outcome::Applied));
    removed.and_then(|removed| requests.get(removed + 1..)).unwrap_or(requests)
}

fn protects<Address>(requests: &[Request<Address>]) -> bool {
    let applied = since_removal(requests).iter().rev().find(|request| matches!(request.outcome, Some(Outcome::Applied | Outcome::Found)));
    applied.is_some_and(|request| request.intent.protected)
}

fn drift(expected: Option<&Value>, observed: Option<&Value>) -> String {
    match (expected, observed) {
        (Some(expected), Some(observed)) => format!("differs from its recorded or reviewed state in {}", differences(expected, observed).into_iter().join(", ")),
        (Some(_), None) => "no longer exists".to_owned(),
        (None, Some(_)) => "exists in a state its record does not describe".to_owned(),
        (None, None) => "does not exist".to_owned(),
    }
}
