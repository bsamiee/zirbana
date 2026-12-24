use core::fmt::{self, Debug};
use core::future::ready;
use std::io;
use std::sync::{Arc, PoisonError, RwLock};

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;
use uuid::Uuid;
use zirbana::reference::{Id, Kind};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::errors::StateFailure;
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

use crate::change::{Action, Basis, Key};
use crate::execution::Outputs;
use crate::journal::{Intent, Journal, Outcome, Request};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    #[error(transparent)]
    State(#[from] StateFailure),
    #[error("could not read the recorded request")]
    Record(#[from] serde_path_to_error::Error<serde_json::Error>),
}

#[derive(Debug, Clone, Copy)]
pub struct Rules<Contents> {
    pub machine: fn(&OperationTarget, &Value) -> Option<Id<{ Kind::Machine }>>,
    pub removed: fn(&mut Snapshot<Contents>, &OperationTarget) -> Vec<OperationTarget>,
}

pub struct Shared<'claim, 'store, Contents> {
    claim: Mutex<&'claim mut Claim<'store, Contents>>,
    state: RwLock<Arc<Snapshot<Contents>>>,
    revision: Revision,
    rules: Rules<Contents>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Recorded {
    inputs: Value,
    basis: Basis,
    receipt: Option<Value>,
    outputs: Outputs,
    outcome: Option<Outcome>,
}

impl<Contents> Debug for Shared<'_, '_, Contents> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Shared").field("revision", &self.revision).finish_non_exhaustive() }
}

macro_rules! actions {
    ($($action:ident = $recorded:ident),+ $(,)?) => {
        impl From<Action> for OperationAction {
            fn from(action: Action) -> Self {
                match action {
                    $(Action::$action => Self::$recorded,)+
                    Action::Move => Self::Assign,
                }
            }
        }

        impl From<OperationAction> for Action {
            fn from(recorded: OperationAction) -> Self {
                match recorded {
                    $(OperationAction::$recorded => Self::$action,)+
                    OperationAction::Repair => Self::Update,
                }
            }
        }
    };
}

actions! {
    Build = Build, Create = Create, Adopt = Adopt, Capture = Capture, Update = Apply, Replace = Replace, Resize = Resize,
    Grow = Grow, Attach = Attach, Detach = Detach, Assign = Assign, Start = PowerOn, Stop = PowerOff, Run = Run,
    Publish = Publish, Drain = Drain, Backup = Backup, Restore = Rollback, Retain = Retain, Retire = Retire,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'claim, 'store, Contents: Clone + DeserializeOwned + Default + Serialize> Shared<'claim, 'store, Contents> {
    pub fn new(claim: &'claim mut Claim<'store, Contents>, revision: Revision, rules: Rules<Contents>) -> Self {
        let state = RwLock::new(Arc::new(claim.state().clone()));
        Self { claim: Mutex::new(claim), state, revision, rules }
    }

    #[must_use]
    pub fn state(&self) -> Arc<Snapshot<Contents>> { Arc::clone(&self.state.read().unwrap_or_else(PoisonError::into_inner)) }

    #[must_use]
    pub fn operation(&self, request: Uuid) -> Option<OperationId> { self.state().journal().iter().find(|(_, held)| held.request() == request).map(|(id, _)| id.clone()) }

    pub async fn update<T, E>(&self, change: impl FnOnce(&mut Snapshot<Contents>) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        let mut claim = self.claim.lock().await;
        let output = claim.update(change).await?;
        *self.state.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(claim.state().clone());
        Ok(output)
    }

    fn remove(&self, state: &mut Snapshot<Contents>, id: &OperationId, now: Timestamp) -> Result<(), StateFailure> {
        let contained = (self.rules.removed)(state, &id.target);
        let journal = state.journal_mut();
        contained.into_iter().try_for_each(|target| {
            let open = journal.unsettled_for(&target, OperationAction::Retire).map(|(child, _)| child.clone());
            let child = open.unwrap_or_else(|| OperationId { revision: Revision::new(now), target, action: OperationAction::Retire });
            journal.intend(&child, now, None).and_then(|_| journal.complete(&child, NativeReceipt::Removed, now))
        })?;
        journal.complete(id, NativeReceipt::Removed, now)
    }
}

impl<Contents: Clone + DeserializeOwned + Default + Serialize> Journal<OperationTarget> for Shared<'_, '_, Contents> {
    type Error = Failure;

    fn requests(&self, address: &OperationTarget) -> impl Future<Output = Result<Vec<Request<OperationTarget>>, Failure>> { ready(requests(&self.state(), address).map_err(Failure::from)) }

    async fn intend(&self, key: &Key<OperationTarget>, intent: &Intent<OperationTarget>, basis: &Basis) -> Result<Uuid, Failure> {
        let machine = (self.rules.machine)(&key.address, &intent.inputs);
        let recorded = Recorded { inputs: intent.inputs.clone(), basis: basis.clone(), receipt: None, outputs: Outputs::default(), outcome: None };
        self.update(|state| {
            let (journal, now) = (state.journal_mut(), Timestamp::now());
            let current = OperationId { revision: self.revision, target: key.address.clone(), action: key.action.into() };
            let id = if journal.get(&current).is_none() { current } else { OperationId { revision: Revision::new(now), ..current } };
            let request = journal.intend(&id, now, machine)?;
            journal.receive(&id, native(request, &recorded)?)?;
            Ok(request)
        })
        .await
    }

    async fn record(&self, _: &OperationTarget, Request { id, action, intent, basis, receipt, outputs, outcome }: &Request<OperationTarget>) -> Result<(), Failure> {
        let recorded = Recorded { inputs: intent.inputs.clone(), basis: basis.clone(), receipt: receipt.clone(), outputs: outputs.clone(), outcome: outcome.clone() };
        self.update(|state| {
            let now = Timestamp::now();
            let journal = state.journal();
            let operation =
                journal.iter().find(|(_, held)| held.request() == *id).map(|(operation, _)| operation.clone()).ok_or_else(|| StateFailure::from(io::Error::from(io::ErrorKind::NotFound)))?;
            let evidence = native(*id, &recorded)?;
            let rejected = match (outcome, action) {
                (Some(Outcome::Applied), Action::Retire) => return Ok(self.remove(state, &operation, now)?),
                (Some(Outcome::Applied | Outcome::Found), _) => return Ok(state.journal_mut().complete(&operation, evidence, now)?),
                (Some(Outcome::Rejected { reason }), _) => Some(reason.clone()),
                (Some(Outcome::Absent), _) => Some("an operator established that its object does not exist".to_owned()),
                (None, _) => None,
            };
            state.journal_mut().receive(&operation, evidence)?;
            Ok(rejected.map_or(Ok(()), |reason| state.journal_mut().finish(&operation, OperationOutcome::Rejected { reason }, now))?)
        })
        .await
    }

    async fn require_current(&self) -> Result<(), Failure> { Ok(self.claim.lock().await.require_current().await?) }
}

pub fn requests<Contents: Serialize>(state: &Snapshot<Contents>, target: &OperationTarget) -> Result<Vec<Request<OperationTarget>>, serde_path_to_error::Error<serde_json::Error>> {
    let release = |id: &OperationId| matches!((&id.target, id.action), (OperationTarget::Machine(_), OperationAction::Apply));
    let mut entries = state.journal().iter().filter(|(id, _)| id.target == *target && !release(id)).collect::<Vec<_>>();
    entries.sort_by_key(|(_, held)| held.sequence());
    entries.into_iter().map(|(id, held)| request(id, held)).collect()
}

pub fn request(id: &OperationId, held: &Operation) -> Result<Request<OperationTarget>, serde_path_to_error::Error<serde_json::Error>> {
    let recorded = match held.receipts().iter().rev().find(|receipt| !matches!(receipt, NativeReceipt::Removed)) {
        Some(NativeReceipt::ProviderAllocation { receipt, .. }) => serde_path_to_error::deserialize(receipt)?,
        _ => Recorded { inputs: Value::Null, basis: Basis::default(), receipt: None, outputs: Outputs::default(), outcome: None },
    };
    let outcome = held.outcome().map(|outcome| match outcome {
        OperationOutcome::Applied => Outcome::Applied,
        OperationOutcome::Rejected { reason } => Outcome::Rejected { reason: reason.clone() },
    });
    let Recorded { inputs, basis, receipt, outputs, outcome: decided } = recorded;
    Ok(Request { id: held.request(), action: id.action.into(), intent: inputs.into(), basis, receipt, outputs, outcome: decided.filter(|_| outcome.is_some()).or(outcome) })
}

fn native(request: Uuid, recorded: &Recorded) -> Result<NativeReceipt, StateFailure> {
    Ok(NativeReceipt::ProviderAllocation { identity: request.to_string(), receipt: serde_json::to_value(recorded).map_err(io::Error::from)? })
}
