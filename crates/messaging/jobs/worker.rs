use core::{any::Any, convert::identity, mem::DropGuard, num::NonZero, pin::pin};
use std::error::Report;
use std::sync::{Arc, Weak, nonpoison::Mutex};

use futures::future::{BoxFuture, FutureExt, Shared};
use futures::stream::{FuturesUnordered, StreamExt};
use tokio::sync::mpsc::{Receiver, UnboundedSender};
use tokio::sync::{self, oneshot, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use self::delivery::Delivery;
use self::state_machine::WorkerState;
use crate::errors::JobsError;
use crate::job::{CancellationReason, IntoOutcome, Lease, Outcome};
use crate::operation::{Action, Answer, Failure};
use crate::store::{DeliveryChange, LeaseRequest, LeaseStatus, Leased, StepRequest, WorkerActivity};

// --- [MODULES] -------------------------------------------------------------------------

mod attempt;
pub(crate) mod delivery;
mod driver;
mod state_machine;
mod workflow;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EXCHANGE]

type Reply<T> = oneshot::Sender<Result<T, JobsError>>;

#[derive(Debug)]
enum Input {
    Tick,
    Changed,
    ShutdownRequested,
    Abandoned,
    Called { delivery: Uuid, call: Call },
    Recorded { delivery: Uuid, request: u32, record: Result<Answer, JobsError> },
    Leased { asked: Instant, result: Result<Leased, JobsError> },
    Updated { changes: Vec<(Lease, DeliveryChange)>, result: Result<Vec<LeaseStatus>, JobsError> },
    Failed(JobsError),
}

#[derive(Debug)]
enum Call {
    Ask { request: u32, action: Action, reply: Reply<Answer> },
    End { request: u32, failure: Option<Failure> },
    Complete(Outcome),
    Leave,
}

#[derive(Debug)]
enum Command {
    Ready,
    Record { request: u32, step: StepRequest },
    Lease(Arc<LeaseRequest>),
    Update(Vec<(Lease, DeliveryChange)>),
}

// --- [HANDLES]

#[derive(Debug)]
pub struct Worker {
    id: Uuid,
    link: Arc<Link>,
    activity: watch::Receiver<WorkerActivity>,
    state: Weak<Mutex<WorkerState>>,
    readiness: sync::Mutex<Receiver<()>>,
}

impl Worker {
    pub const fn id(&self) -> Uuid { self.id }
    pub fn activity(&self) -> watch::Receiver<WorkerActivity> { self.activity.clone() }

    pub async fn poll(&self, slots: u16) -> Result<Option<Delivery<'static>>, JobsError> {
        let mut readiness = self.readiness.lock().await;
        let _polling = DropGuard::new(self, |worker| worker.offer(None));
        self.offer(Some(slots));
        while readiness.recv().await.is_some() {
            let Some(state) = self.state.upgrade() else { break };
            let is_accepting = slots > 0 && !self.link.stopping.is_cancelled();
            let event = state.lock().next_event(Instant::now(), is_accepting, &self.link);
            let Some(event) = event else { continue };
            return event.map(Some);
        }
        self.link.stopped.clone().await.map(|()| None)
    }

    fn offer(&self, slots: Option<u16>) {
        if let Some(state) = self.state.upgrade() {
            state.lock().offered = slots;
        }
        self.link.tell(Input::Tick);
    }

    pub async fn run<R: IntoOutcome>(self, slots: NonZero<u16>, stop: impl Future<Output = ()>, process: impl AsyncFn(Delivery<'_>) -> R) -> Result<(), JobsError> {
        let mut stop = pin!(stop.fuse());
        let (mut handling, mut settling) = (FuturesUnordered::new(), FuturesUnordered::new());
        let mut ended = Ok(());
        loop {
            let free = slots.get().saturating_sub(u16::try_from(handling.len()).unwrap_or(u16::MAX));
            tokio::select! {
                biased;
                () = &mut stop => self.shutdown(),
                Some(settlement) = handling.next() => settling.push(settlement),
                Some(()) = settling.next() => {}
                polled = self.poll(free) => match polled {
                    Ok(Some(delivery)) => handling.push(handle(delivery, &process)),
                    Ok(None) => break,
                    Err(error) => {
                        ended = ended.and(Err(error));
                        if self.link.inputs.is_closed() {
                            break;
                        }
                        self.shutdown();
                    }
                },
            }
        }
        settling.collect::<()>().await;
        handling.for_each(identity).await;
        ended
    }

    pub fn shutdown(&self) { self.link.stop(Input::ShutdownRequested); }

    pub async fn close(self) -> Result<(), JobsError> {
        let stopped = self.link.stopped.clone();
        drop(self);
        stopped.await
    }
}

impl Drop for Worker {
    fn drop(&mut self) { self.link.stop(Input::Abandoned); }
}

#[derive(Debug)]
pub(crate) struct Link {
    inputs: UnboundedSender<Input>,
    stopping: CancellationToken,
    stopped: Shared<BoxFuture<'static, Result<(), JobsError>>>,
    #[cfg_attr(not(feature = "postgres"), expect(dead_code, reason = "Only a transaction asks for the store of its delivery"))]
    pub(crate) store: Arc<dyn Any + Send + Sync>,
}

impl Link {
    fn tell(&self, input: Input) { drop(self.inputs.send(input)); }

    fn stop(&self, request: Input) {
        self.stopping.cancel();
        self.tell(request);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn handle<R: IntoOutcome>(delivery: Delivery<'_>, process: &impl AsyncFn(Delivery<'_>) -> R) -> impl Future<Output = ()> {
    let lease = delivery.envelope().lease;
    let settling = delivery.run(process).await;
    settling.map(move |settled| match settled {
        Ok(()) | Err(JobsError::Revoked { reason: CancellationReason::Timeout | CancellationReason::Expired | CancellationReason::Shutdown | CancellationReason::Suspended, .. }) => {}
        Err(error) => tracing::error!(job = %lease.id, delivery = %lease.delivery, error = %Report::new(&error), "Job outcome was not recorded"),
    })
}
