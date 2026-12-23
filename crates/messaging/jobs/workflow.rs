use core::sync::atomic::{AtomicBool, Ordering};

use md5::{Digest, Md5};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::{RawValue, to_raw_value};
#[cfg(feature = "postgres")]
use sqlx::Acquire;
use tokio::sync::{Mutex, watch};

use crate::duration::PositiveDuration;
use crate::errors::{JobsError, StepError};
#[cfg(feature = "postgres")]
use crate::job::Lease;
use crate::job::{CancellationReason, Envelope};
use crate::worker::Worker;
#[cfg(feature = "postgres")]
use crate::worker::state_machine::Input;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Delivery<'worker, T> {
    pub(crate) worker: &'worker Worker,
    pub(crate) envelope: Envelope<T>,
    pub(crate) cancelled: watch::Receiver<Option<CancellationReason>>,
    pub(crate) turn: Mutex<()>,
    pub(crate) released: AtomicBool,
    pub(crate) cooperative: AtomicBool,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{kind} {name}")]
pub struct Operation {
    pub kind: OperationKind,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum OperationKind {
    Step,
    Sleep,
    Wait,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum HandlerRequest {
    Step {
        id: String,
        delivery: String,
        name: String,
        #[serde(default, deserialize_with = "present")]
        result: Option<Box<RawValue>>,
    },
    Sleep {
        id: String,
        delivery: String,
        duration: PositiveDuration,
    },
    Wait {
        id: String,
        delivery: String,
        name: String,
        timeout: PositiveDuration,
    },
    Signal {
        queue: String,
        name: String,
        payload: Box<RawValue>,
    },
    Key {
        id: String,
        name: String,
    },
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum HandlerResponse {
    Step {
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<Box<RawValue>>,
    },
    Sleep(bool),
    Wait(Option<SignalResult>),
    Signal(usize),
    Key(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum SignalResult {
    Signal(Box<RawValue>),
    Timeout,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<T> Delivery<'_, T> {
    pub const fn envelope(&self) -> &Envelope<T> { &self.envelope }

    pub async fn cancelled(&self) -> CancellationReason {
        self.cooperative.store(true, Ordering::Relaxed);
        let mut shutdown = self.worker.shutdown.subscribe();
        tokio::select! {
            biased;
            reason = cancellation_reason(self.cancelled.clone()) => reason,
            _ = shutdown.wait_for(Option::is_some) => CancellationReason::Shutdown,
        }
    }

    #[must_use]
    pub fn idempotency_key(&self, name: &str) -> uuid::Uuid { idempotency_key(&self.envelope.lease.id, name) }

    pub async fn step<R: Serialize + DeserializeOwned, E>(&self, name: &str, effect: impl AsyncFnOnce() -> Result<R, E>) -> Result<R, StepError<E>> {
        let _turn = self.turn.lock().await;
        match self.record_step(name, None).await? {
            Some(recorded) => Ok(serde_path_to_error::deserialize(recorded.as_ref()).map_err(JobsError::from)?),
            None => {
                let result = effect().await.map_err(StepError::Handler)?;
                let recorded = to_raw_value(&result).map_err(JobsError::from)?;
                self.record_step(name, Some(recorded)).await?;
                Ok(result)
            }
        }
    }

    pub async fn sleep(&self, duration: PositiveDuration) -> Result<bool, JobsError> {
        let _turn = self.turn.lock().await;
        let lease = &self.envelope.lease;
        match self.worker.handle(HandlerRequest::Sleep { id: lease.id.clone(), delivery: lease.delivery.clone(), duration }).await? {
            HandlerResponse::Sleep(ready) => {
                (!ready).then(|| self.released.store(true, Ordering::Relaxed));
                Ok(ready)
            }
            _ => Err(JobsError::UnexpectedReply),
        }
    }

    pub async fn wait(&self, name: &str, timeout: PositiveDuration) -> Result<Option<SignalResult>, JobsError> {
        let _turn = self.turn.lock().await;
        let lease = &self.envelope.lease;
        match self.worker.handle(HandlerRequest::Wait { id: lease.id.clone(), delivery: lease.delivery.clone(), name: name.to_owned(), timeout }).await? {
            HandlerResponse::Wait(ready) => {
                ready.is_none().then(|| self.released.store(true, Ordering::Relaxed));
                Ok(ready)
            }
            _ => Err(JobsError::UnexpectedReply),
        }
    }

    #[cfg(feature = "postgres")]
    pub async fn step_in_transaction<R: Serialize + DeserializeOwned, E>(
        &self,
        transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        name: &str,
        effect: impl AsyncFnOnce(&mut sqlx::PgConnection) -> Result<R, E>,
    ) -> Result<R, StepError<E>> {
        let _turn = self.turn.lock().await;
        let schema = self.postgres()?.schema();
        let mut step = transaction.begin().await.map_err(JobsError::from)?;
        let request = |result| {
            let Lease { id, delivery, .. } = self.envelope.lease.clone();
            HandlerRequest::Step { id, delivery, name: name.to_owned(), result }
        };
        let recorded = self.reported(schema.handle(&mut *step, &request(None)).await).await?;
        let result = match recorded {
            HandlerResponse::Step { result: Some(recorded) } => serde_path_to_error::deserialize(recorded.as_ref()).map_err(JobsError::from)?,
            HandlerResponse::Step { result: None } => {
                let result = effect(&mut step).await.map_err(StepError::Handler)?;
                let written = to_raw_value(&result).map_err(JobsError::from)?;
                self.reported(schema.handle(&mut *step, &request(Some(written))).await).await?;
                result
            }
            _ => return Err(JobsError::UnexpectedReply.into()),
        };
        step.commit().await.map_err(JobsError::from)?;
        Ok(result)
    }

    #[cfg(feature = "postgres")]
    pub async fn complete_in_transaction<E>(&self, effect: impl AsyncFnOnce(&mut sqlx::PgConnection) -> Result<(), E>) -> Result<(), StepError<E>> {
        let _turn = self.turn.lock().await;
        let (postgres, lease) = (self.postgres()?, &self.envelope.lease);
        let mut transaction = postgres.pool().begin().await.map_err(JobsError::from)?;
        if self.reported(postgres.schema().complete(&mut *transaction, &lease.id, &lease.delivery).await).await? {
            effect(&mut transaction).await.map_err(StepError::Handler)?;
        }
        let inputs = &self.worker.inputs;
        let owner = core::mem::DropGuard::new(std::sync::Arc::new(()), |owner| {
            drop(owner);
            drop(inputs.try_send(Input::Tick));
        });
        self.worker.answered(|reply| Input::Committing { lease: lease.clone(), owner: std::sync::Arc::downgrade(&owner), reply }).await?;
        self.released.store(true, Ordering::Relaxed);
        Ok(crate::postgres::commit(transaction).await?)
    }

    #[cfg(feature = "postgres")]
    fn postgres(&self) -> Result<&crate::postgres::Postgres, JobsError> { self.worker.postgres.as_ref().ok_or(JobsError::UnsupportedOperation { operation: "join a transaction" }) }

    #[cfg(feature = "postgres")]
    async fn reported<R>(&self, answer: Result<R, JobsError>) -> Result<R, JobsError> {
        if let Err(error) = &answer {
            drop(self.worker.inputs.send(Input::TransactionFailed { lease: self.envelope.lease.clone(), error: error.clone() }).await);
        }
        answer
    }

    async fn record_step(&self, name: &str, result: Option<Box<RawValue>>) -> Result<Option<Box<RawValue>>, JobsError> {
        let lease = &self.envelope.lease;
        match self.worker.handle(HandlerRequest::Step { id: lease.id.clone(), delivery: lease.delivery.clone(), name: name.to_owned(), result }).await? {
            HandlerResponse::Step { result } => Ok(result),
            _ => Err(JobsError::UnexpectedReply),
        }
    }
}

pub(crate) fn idempotency_key(job: &str, name: &str) -> uuid::Uuid { uuid::Uuid::from_bytes(Md5::new().chain_update(job).chain_update(b"/key:").chain_update(name).finalize().into()) }

pub(crate) async fn cancellation_reason(mut receiver: watch::Receiver<Option<CancellationReason>>) -> CancellationReason {
    receiver.wait_for(Option::is_some).await.map_or(CancellationReason::Lost, |reason| reason.unwrap_or(CancellationReason::Lost))
}

fn present<'de, D>(deserializer: D) -> Result<Option<Box<RawValue>>, D::Error>
where D: Deserializer<'de> {
    Box::<RawValue>::deserialize(deserializer).map(Some)
}
