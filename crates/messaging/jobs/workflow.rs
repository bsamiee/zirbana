use core::mem;
use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::nonpoison::Mutex;

use md5::{Digest, Md5};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use tokio::sync::watch;
use uuid::Uuid;

use crate::errors::{JobsError, StepError};
use crate::job::{CancellationReason, Envelope, Lease};
use crate::schedule::PositiveDuration;
use crate::worker::Worker;
use crate::worker::state_machine::{Input, Recorded};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Delivery<'worker> {
    pub(crate) worker: &'worker Worker,
    pub(crate) envelope: Envelope,
    pub(crate) cancelled: watch::Receiver<Option<CancellationReason>>,
    pub(crate) steps: Mutex<Steps>,
    pub(crate) released: AtomicBool,
    pub(crate) cooperative: AtomicBool,
}

#[derive(Debug, Default)]
pub(crate) struct Steps {
    last: BTreeMap<String, NonZero<u32>>,
    unfinished: BTreeMap<(String, NonZero<u32>), bool>,
}

impl Steps {
    fn begin(&mut self, name: &str) -> Result<NonZero<u32>, String> {
        let failed = self.unfinished.iter().find_map(|((failed, _), is_running)| (!is_running).then(|| failed.clone()));
        failed.map_or_else(
            || {
                let number = *self.last.entry(name.to_owned()).and_modify(|last| *last = last.saturating_add(1)).or_insert(NonZero::<u32>::MIN);
                self.unfinished.insert((name.to_owned(), number), true);
                Ok(number)
            },
            Err,
        )
    }

    pub(crate) fn unfinished(&self) -> impl Iterator<Item = &str> { self.unfinished.keys().map(|(name, _)| name.as_str()) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display("{kind} {name}")]
pub struct Operation {
    pub kind: OperationKind,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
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
    pub(crate) operation: Operation,
    pub(crate) number: NonZero<u32>,
    pub(crate) is_concurrent: bool,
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
    pub async fn step(&self, lease: &Lease, name: &str, number: NonZero<u32>, result: Option<Box<RawValue>>) -> Result<Option<Box<RawValue>>, JobsError> {
        self.record(lease, (OperationKind::Step, name, number), result, None).await
    }

    pub async fn sleep(&self, lease: &Lease, duration: Duration) -> Result<bool, JobsError> {
        Ok(self.record(lease, (OperationKind::Sleep, "sleep", NonZero::<u32>::MIN), None, Some(duration)).await?.is_some())
    }

    pub async fn wait(&self, lease: &Lease, name: &str, timeout: PositiveDuration) -> Result<Option<SignalResult>, JobsError> {
        let received = self.record(lease, (OperationKind::Wait, name, NonZero::<u32>::MIN), None, Some(timeout.get())).await?;
        Ok(received.map(|text| serde_path_to_error::deserialize(text.as_ref())).transpose()?)
    }

    async fn record(&self, lease: &Lease, (kind, name, number): (OperationKind, &str, NonZero<u32>), result: Option<Box<RawValue>>, delay: Option<Duration>) -> Recorded {
        let request = StepRequest { lease: *lease, operation: Operation { kind, name: name.to_owned() }, number, is_concurrent: false, result, delay };
        self.answered(|reply| Input::StepRequested(request, reply)).await
    }
}

impl Delivery<'_> {
    #[must_use]
    pub const fn envelope(&self) -> &Envelope { &self.envelope }

    pub(crate) async fn reason(&self) -> CancellationReason { self.cancelled.clone().wait_for(Option::is_some).await.ok().and_then(|reason| *reason).unwrap_or(CancellationReason::Lost) }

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
        self.once(name, async |number| {
            let result = effect().await.map_err(StepError::Handler)?;
            self.worker.step(&self.envelope.lease, name, number, Some(to_raw_value(&result).map_err(JobsError::from)?)).await?;
            Ok(result)
        })
        .await
    }

    pub(crate) fn begin_step(&self, name: &str) -> Result<NonZero<u32>, JobsError> { self.steps.lock().begin(name).map_err(|step| JobsError::UnfinishedStep { id: self.envelope.lease.id, step }) }

    pub(crate) async fn once<R: DeserializeOwned, E>(&self, name: &str, perform: impl AsyncFnOnce(NonZero<u32>) -> Result<R, StepError<E>>) -> Result<R, StepError<E>> {
        let number = self.begin_step(name)?;
        let step = (name.to_owned(), number);
        let running = mem::DropGuard::new(&step, |step| self.steps.lock().unfinished.get_mut(step).into_iter().for_each(|is_running| *is_running = false));
        let result = match self.worker.step(&self.envelope.lease, name, number, None).await? {
            Some(recorded) => serde_path_to_error::deserialize(recorded.as_ref()).map_err(JobsError::from)?,
            None => perform(number).await?,
        };
        self.steps.lock().unfinished.remove(mem::DropGuard::dismiss(running));
        Ok(result)
    }

    pub async fn sleep(&self, duration: Duration) -> Result<bool, JobsError> { self.worker.sleep(&self.envelope.lease, duration).await.inspect(|&woke| self.released.store(!woke, Ordering::Relaxed)) }

    pub async fn wait(&self, name: &str, timeout: PositiveDuration) -> Result<Option<SignalResult>, JobsError> {
        self.worker.wait(&self.envelope.lease, name, timeout).await.inspect(|received| self.released.store(received.is_none(), Ordering::Relaxed))
    }
}
