use core::{any::Any, convert::identity, mem::DropGuard, num::NonZero, pin::pin};
use std::error::Report;
use std::sync::{Arc, Weak, nonpoison::Mutex};

use futures::future::{BoxFuture, FutureExt, Shared};
use futures::stream::{FuturesUnordered, StreamExt};
use jiff::Timestamp;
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
use crate::store::{DeliveryChange, LeaseRequest, LeaseStatus, Leased, ScheduleState, StepRequest, WorkerActivity};

// --- [MODULES] -------------------------------------------------------------------------

mod attempt;
pub(crate) mod delivery;
mod driver;
mod state_machine;
mod workflow;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EXCHANGE]

#[derive(Debug)]
enum Input {
    Tick,
    Changed,
    ShutdownRequested,
    Abandoned,
    Called { delivery: Uuid, call: Call },
    Recorded { delivery: Uuid, request: u32, record: Result<Answer, JobsError> },
    Leased(Result<Leased, JobsError>),
    Updated { changes: Vec<(Lease, DeliveryChange)>, result: Result<Vec<LeaseStatus>, JobsError> },
    Scheduled { schedule: usize, result: Result<ScheduleState, JobsError> },
}

#[derive(Debug)]
enum Call {
    Ask { request: u32, action: Action, reply: Reply },
    End { request: u32, failure: Option<Failure> },
    Complete(Outcome, Reply),
    Leave,
}

type Reply = oneshot::Sender<Result<Answer, JobsError>>;

#[derive(Debug)]
enum Command {
    Ready,
    Answer(Reply, Result<Answer, JobsError>),
    Record { request: u32, step: StepRequest },
    Lease(Arc<LeaseRequest>),
    Update(Vec<(Lease, DeliveryChange)>),
    EnqueueScheduled { schedule: usize, name: String, due: Option<Timestamp> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Revocation {
    pub(crate) is_final: bool,
    pub(crate) reason: CancellationReason,
}

impl Revocation {
    async fn reached(mut latest: watch::Receiver<Option<Self>>, is_awaited: impl Fn(Self) -> bool) -> CancellationReason {
        let told = latest.wait_for(|told| told.is_some_and(&is_awaited)).await.ok().and_then(|told| *told);
        told.map_or(CancellationReason::Lost, |revocation| revocation.reason)
    }
}

// --- [WORKERS]

#[derive(Debug)]
pub struct Worker {
    id: Uuid,
    link: Arc<Link>,
    activity: watch::Receiver<WorkerActivity>,
    slots: watch::Sender<Option<u16>>,
    state: Weak<Mutex<WorkerState>>,
    readiness: sync::Mutex<Receiver<()>>,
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
    fn tell(&self, delivery: Uuid, call: Call) { drop(self.inputs.send(Input::Called { delivery, call })); }
}

impl Worker {
    pub const fn id(&self) -> Uuid { self.id }

    pub fn activity(&self) -> watch::Receiver<WorkerActivity> { self.activity.clone() }

    pub async fn poll(&self, slots: u16) -> Result<Option<Delivery<'static>>, JobsError> {
        let mut readiness = self.readiness.lock().await;
        let _polling = DropGuard::new(&self.slots, |offered| _ = offered.send_replace(None));
        self.slots.send_replace(Some(slots));
        while readiness.recv().await.is_some() {
            let Some(state) = self.state.upgrade() else { break };
            let available = NonZero::new(slots).filter(|_| !self.link.stopping.is_cancelled());
            let event = state.lock().next_event(Instant::now(), available);
            let Some(event) = event else { continue };
            return event.map(|(envelope, revocation)| Some(Delivery::new(envelope, revocation, Arc::clone(&self.link))));
        }
        self.link.stopped.clone().await.map(|()| None)
    }

    pub fn shutdown(&self) { self.link.stopping.cancel(); }

    pub async fn close(self) -> Result<(), JobsError> {
        self.shutdown();
        let stopped = self.link.stopped.clone();
        drop(self);
        stopped.await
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
}

impl Drop for Worker {
    fn drop(&mut self) { drop(self.link.inputs.send(Input::Abandoned)); }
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
