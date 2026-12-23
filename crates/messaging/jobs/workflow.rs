use core::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "postgres")]
use std::sync::Arc;

use md5::{Digest, Md5};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use tokio::sync::{Mutex, watch};

use crate::duration::PositiveDuration;
use crate::errors::{JobsError, StepError};
#[cfg(feature = "postgres")]
use crate::job::Lease;
use crate::job::{CancellationReason, Envelope};
use crate::worker::Worker;
#[cfg(feature = "postgres")]
use crate::worker::driver::CommitGuard;
use crate::worker::driver::cancellation_reason;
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
        let (lease, schema, _) = self.postgres_lease()?;
        let result = schema.step(transaction, lease, name, effect).await;
        match &result {
            Err(StepError::Worker(error)) => drop(self.worker.inputs.send(Input::TransactionFailed { lease: lease.clone(), error: error.clone() }).await),
            Ok(_) | Err(StepError::Handler(_)) => {}
        }
        result
    }

    #[cfg(feature = "postgres")]
    pub async fn complete_in_transaction<E>(&self, effect: impl AsyncFnOnce(&mut sqlx::PgConnection) -> Result<(), E>) -> Result<(), StepError<E>> {
        let _turn = self.turn.lock().await;
        let (lease, schema, pool) = self.postgres_lease()?;
        let mut transaction = pool.begin().await.map_err(JobsError::from)?;
        let required = match schema.complete(&mut *transaction, &lease.id, &lease.delivery).await {
            Ok(required) => required,
            Err(error) => {
                drop(transaction);
                drop(self.worker.inputs.send(Input::TransactionFailed { lease: lease.clone(), error: error.clone() }).await);
                return Err(error.into());
            }
        };
        if required {
            effect(&mut transaction).await.map_err(StepError::Handler)?;
        }
        let owner = Arc::new(());
        let evidence = Arc::downgrade(&owner);
        let active = CommitGuard { owner: Some(owner), ready: &self.worker.undelivered.ready };
        let (answer, receipt) = tokio::sync::oneshot::channel();
        self.worker.inputs.send(Input::Committing { lease: lease.clone(), owner: evidence, answer }).await.map_err(|_| JobsError::WorkerStopped { source: None })?;
        receipt.await.map_err(|_| JobsError::WorkerStopped { source: None })??;
        self.released.store(true, Ordering::Relaxed);
        let committed = crate::postgres::commit(transaction).await;
        drop(active);
        Ok(committed?)
    }

    #[cfg(feature = "postgres")]
    fn postgres_lease(&self) -> Result<(&Lease, &crate::postgres::schema::Schema, &sqlx::PgPool), JobsError> {
        self.worker
            .postgres
            .as_ref()
            .filter(|_| self.envelope.position.is_none())
            .map(|postgres| (&self.envelope.lease, postgres.schema(), postgres.pool()))
            .ok_or(JobsError::UnsupportedOperation { operation: "record transactional queue work" })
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

fn present<'de, D>(deserializer: D) -> Result<Option<Box<RawValue>>, D::Error>
where D: Deserializer<'de> {
    Box::<RawValue>::deserialize(deserializer).map(Some)
}
