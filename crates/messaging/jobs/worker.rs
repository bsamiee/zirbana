use core::{convert::identity, mem::DropGuard, num::NonZero, pin::pin};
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
use crate::errors::{Failure, JobsError, Pause};
use crate::job::{CancellationReason, IntoOutcome, Lease, Outcome};
use crate::operation::{Action, Answer};
use crate::store::{DeliveryChange, LeaseRequest, LeaseStatus, Leased, ScheduleState, StepRecord, StepRequest, WorkerActivity};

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
    Recorded { delivery: Uuid, request: u32, record: Result<StepRecord, JobsError> },
    Leased(Result<Leased, JobsError>),
    Updated { changes: Vec<(Lease, DeliveryChange)>, result: Result<Vec<LeaseStatus>, JobsError> },
    Scheduled { schedule: usize, result: Result<ScheduleState, JobsError> },
}

#[derive(Debug)]
enum Call {
    Ask { request: u32, action: Action, reply: Reply<Answer> },
    End { request: u32, failure: Option<Failure> },
    Complete { outcome: Outcome, reply: Reply<()> },
    Abandon,
}

type Reply<T> = oneshot::Sender<Result<T, Pause>>;

#[derive(Debug)]
enum Command {
    Ready,
    Answer(Reply<Answer>, Result<Answer, Pause>),
    Completed(Reply<()>, Result<(), Pause>),
    Record { request: u32, step: StepRequest },
    Lease(Arc<LeaseRequest>),
    Update(Vec<(Lease, DeliveryChange)>),
    EnqueueScheduled { schedule: usize, name: String, due: Option<Timestamp> },
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Revocation {
    pub(crate) reason: CancellationReason,
    pub(crate) until: Instant,
}

impl Revocation {
    async fn first(mut latest: watch::Receiver<Option<Self>>) -> Self {
        let first = latest.wait_for(Option::is_some).await.ok().and_then(|latest| *latest);
        first.unwrap_or_else(|| Self { reason: CancellationReason::Lost, until: Instant::now() })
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
    #[cfg(feature = "postgres")]
    pub(crate) postgres: Option<crate::Postgres>,
}

impl Link {
    fn tell(&self, delivery: Uuid, call: Call) { drop(self.inputs.send(Input::Called { delivery, call })); }
}

impl Worker {
    #[must_use]
    pub const fn id(&self) -> Uuid { self.id }

    #[must_use]
    pub fn activity(&self) -> watch::Receiver<WorkerActivity> { self.activity.clone() }

    pub async fn poll(&self, slots: u16) -> Result<Option<Delivery<'static>>, JobsError> {
        let mut readiness = self.readiness.lock().await;
        let _polling = DropGuard::new(&self.slots, |offered| _ = offered.send_replace(None));
        self.state.upgrade().into_iter().for_each(|state| state.lock().offer(slots));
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
    let settlement = delivery.run(process).await;
    settlement.map(move |settled| settled.map_or_else(|error| tracing::error!(job = %lease.id, delivery = %lease.delivery, error = %Report::new(&error), "Job outcome was not recorded"), drop))
}
