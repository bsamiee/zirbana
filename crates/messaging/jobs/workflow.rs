use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;

use md5::{Digest, Md5};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use tokio::sync::{Mutex, watch};
use uuid::Uuid;

use crate::duration::PositiveDuration;
use crate::errors::{JobsError, StepError};
use crate::job::{CancellationReason, Envelope, Lease};
use crate::worker::Worker;
use crate::worker::state_machine::{Input, Recorded};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Delivery<'worker> {
    pub(crate) worker: &'worker Worker,
    pub(crate) envelope: Envelope,
    pub(crate) cancelled: watch::Receiver<Option<CancellationReason>>,
    pub(crate) turn: Mutex<Option<String>>,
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
#[cfg_attr(feature = "postgres", derive(sqlx::Type), sqlx(type_name = "text", rename_all = "lowercase"))]
#[display(rename_all = "lowercase")]
pub enum OperationKind {
    Step,
    Sleep,
    Wait,
}

#[derive(Debug)]
pub(crate) struct StepRequest {
    pub(crate) lease: Lease,
    pub(crate) position: Option<NonZero<u32>>,
    pub(crate) operation: Operation,
    pub(crate) result: Option<Box<RawValue>>,
    pub(crate) delay: Option<Duration>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignalResult {
    Signal(Box<RawValue>),
    Timeout,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Worker {
    pub async fn step(&self, lease: &Lease, name: &str, result: Option<Box<RawValue>>) -> Result<Option<Box<RawValue>>, JobsError> {
        self.record(lease, (OperationKind::Step, name), result, None).await
    }

    pub async fn sleep(&self, lease: &Lease, duration: Duration) -> Result<bool, JobsError> { Ok(self.record(lease, (OperationKind::Sleep, "sleep"), None, Some(duration)).await?.is_some()) }

    pub async fn wait(&self, lease: &Lease, name: &str, timeout: PositiveDuration) -> Result<Option<SignalResult>, JobsError> {
        let received = self.record(lease, (OperationKind::Wait, name), None, Some(timeout.get())).await?;
        Ok(received.map(|text| serde_path_to_error::deserialize(text.as_ref())).transpose()?)
    }

    async fn record(&self, lease: &Lease, (kind, name): (OperationKind, &str), result: Option<Box<RawValue>>, delay: Option<Duration>) -> Recorded {
        let request = StepRequest { lease: *lease, position: None, operation: Operation { kind, name: name.to_owned() }, result, delay };
        self.answered(|reply| Input::StepRequested(request, reply)).await
    }
}

impl Delivery<'_> {
    #[must_use]
    pub const fn envelope(&self) -> &Envelope { &self.envelope }

    pub(crate) async fn reason(&self) -> CancellationReason {
        self.cancelled.clone().wait_for(Option::is_some).await.ok().and_then(|reason| *reason).unwrap_or(CancellationReason::Lost)
    }

    pub async fn cancelled(&self) -> CancellationReason {
        self.cooperative.store(true, Ordering::Relaxed);
        tokio::select! {
            biased;
            reason = self.reason() => reason,
            () = self.worker.stopping.cancelled() => CancellationReason::Shutdown,
        }
    }

    #[must_use]
    pub fn idempotency_key(&self, name: &str) -> Uuid { Uuid::from_bytes(Md5::digest(format!("{}/key:{name}", self.envelope.lease.id)).into()) }

    pub async fn step<R: Serialize + DeserializeOwned, E>(&self, name: &str, effect: impl AsyncFnOnce() -> Result<R, E>) -> Result<R, StepError<E>> {
        self.once(name, async || {
            let result = effect().await.map_err(StepError::Handler)?;
            self.worker.step(&self.envelope.lease, name, Some(to_raw_value(&result).map_err(JobsError::from)?)).await?;
            Ok(result)
        })
        .await
    }

    pub(crate) async fn once<R: DeserializeOwned, E>(&self, name: &str, perform: impl AsyncFnOnce() -> Result<R, StepError<E>>) -> Result<R, StepError<E>> {
        let mut unfinished = self.turn.lock().await;
        let recorded = self.worker.step(&self.envelope.lease, name, None).await?;
        *unfinished = recorded.is_none().then(|| name.to_owned());
        match recorded {
            Some(recorded) => Ok(serde_path_to_error::deserialize(recorded.as_ref()).map_err(JobsError::from)?),
            None => perform().await.inspect(|_| *unfinished = None),
        }
    }

    pub async fn sleep(&self, duration: Duration) -> Result<bool, JobsError> {
        let _turn = self.turn.lock().await;
        self.worker.sleep(&self.envelope.lease, duration).await.inspect(|&woke| self.released.store(!woke, Ordering::Relaxed))
    }

    pub async fn wait(&self, name: &str, timeout: PositiveDuration) -> Result<Option<SignalResult>, JobsError> {
        let _turn = self.turn.lock().await;
        self.worker.wait(&self.envelope.lease, name, timeout).await.inspect(|received| self.released.store(received.is_none(), Ordering::Relaxed))
    }
}
