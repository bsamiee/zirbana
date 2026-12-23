use core::future;
use std::collections::VecDeque;
use std::sync::{Arc, PoisonError};

use futures::future::{BoxFuture, FutureExt};
use futures::stream::{FuturesUnordered, StreamExt};
use jiff::Timestamp;
use tokio::sync::oneshot::error::TryRecvError;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::task::{JoinError, JoinSet};
use tokio::time::{self, Instant};
use tokio_util::task::AbortOnDropHandle;

use super::state_machine::{Command, Input, Request, Response, WorkerState};
use super::{Worker, WorkerConfig, WorkerEvent};
use crate::errors::JobsError;
use crate::job::CancellationReason;
use crate::memory::{MemoryQueue, stream};
#[cfg(feature = "postgres")]
use crate::postgres::queue::QueueConsumer;
use crate::queue::QueueKind;
use crate::workflow::{HandlerRequest, HandlerResponse};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) enum Store {
    Memory {
        queue: MemoryQueue,
        changed: watch::Receiver<()>,
        version: Option<String>,
    },
    Stream {
        consumer: stream::GroupConsumer,
        changed: watch::Receiver<()>,
    },
    #[cfg(feature = "postgres")]
    Postgres {
        consumer: QueueConsumer,
        changed: watch::Receiver<()>,
    },
}

pub(super) struct PendingPoll<'worker> {
    pub(super) worker: &'worker Worker,
    pub(super) answer: oneshot::Receiver<Result<WorkerEvent, JobsError>>,
}

#[derive(Debug, Default)]
pub(crate) struct UndeliveredEvents {
    events: std::sync::Mutex<VecDeque<Result<WorkerEvent, JobsError>>>,
    pub(crate) ready: Notify,
}

#[cfg(feature = "postgres")]
pub(crate) struct CommitGuard<'worker> {
    pub(crate) owner: Option<Arc<()>>,
    pub(crate) ready: &'worker Notify,
}

#[cfg(feature = "postgres")]
impl Drop for CommitGuard<'_> {
    fn drop(&mut self) {
        drop(self.owner.take());
        self.ready.notify_one();
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STORES]

impl Store {
    fn execute(&self, request: Request, now: Instant, wall: Timestamp) -> BoxFuture<'static, Result<Response, JobsError>> {
        match self {
            Self::Memory { queue, version, .. } => {
                let answer = queue.change(|memory| match request {
                    Request::Lease { count, duration, attempts } => {
                        let (envelopes, again) = memory.lease(count, now, wall, duration, attempts, version.as_deref());
                        Response::Leased { envelopes, again, deadline: None }
                    }
                    Request::Renew { at, leases, duration } => Response::Renewed { at, statuses: memory.renew(leases, now, duration) },
                    Request::Settle { settlements } => Response::Settled(memory.settle(settlements, now, wall)),
                    Request::EnqueueScheduled { slot } => {
                        memory.enqueue_scheduled(slot, now, wall);
                        Response::Scheduled { slot }
                    }
                    Request::Release => Response::Released,
                });
                matches!(answer, Response::Settled(_) | Response::Scheduled { .. }).then(|| queue.changed.send_replace(()));
                Box::pin(future::ready(Ok(answer)))
            }
            Self::Stream { consumer, .. } => Box::pin(future::ready(consumer.execute(request, wall))),
            #[cfg(feature = "postgres")]
            Self::Postgres { consumer, .. } => {
                let consumer = consumer.clone();
                Box::pin(async move { consumer.execute(request).await })
            }
        }
    }

    fn handle(&self, request: HandlerRequest, now: Instant) -> BoxFuture<'static, Result<HandlerResponse, JobsError>> {
        match self {
            Self::Memory { queue, .. } => {
                let answer = queue.change(|memory| memory.handle(request, now));
                queue.changed.send_replace(());
                Box::pin(future::ready(answer))
            }
            Self::Stream { .. } => Box::pin(future::ready(Err(JobsError::UnsupportedOperation { operation: "record workflow operations" }))),
            #[cfg(feature = "postgres")]
            Self::Postgres { consumer, .. } => {
                let consumer = consumer.clone();
                Box::pin(async move { consumer.handle(&request).await })
            }
        }
    }

    async fn changed(&mut self) {
        match self {
            Self::Memory { changed, .. } | Self::Stream { changed, .. } => drop(changed.changed().await),
            #[cfg(feature = "postgres")]
            Self::Postgres { changed, .. } => drop(changed.changed().await),
        }
    }
}

// --- [LOOP]

impl Worker {
    pub(crate) fn spawn(store: Store, kind: QueueKind, config: WorkerConfig) -> Self {
        #[cfg(feature = "postgres")]
        let postgres = match &store {
            Store::Postgres { consumer, .. } => Some(consumer.postgres().clone()),
            Store::Memory { .. } | Store::Stream { .. } => None,
        };
        let state = WorkerState::new(kind, config, Instant::now(), Timestamp::now());
        let ((inputs, received), (shutdown, shutdown_requests)) = (mpsc::channel(256), watch::channel(None));
        let undelivered = Arc::<UndeliveredEvents>::default();
        let returned = Arc::clone(&undelivered);
        let task = tokio::spawn(async move {
            let (mut store, mut state, mut received, mut shutdown_requests) = (store, state, received, shutdown_requests);
            let mut handling = JoinSet::new();
            let mut pending = VecDeque::from([Input::Tick]);
            let mut in_flight = FuturesUnordered::new();
            let mut wake = None;
            let mut sleeping = core::pin::pin!(time::sleep_until(Instant::now()));
            'drive: loop {
                let shutdown_request = shutdown_requests.has_changed().unwrap_or(false).then(|| shutdown_requests.borrow_and_update().map(Input::ShutdownRequested)).flatten();
                let input = match shutdown_request.or_else(|| pending.pop_front()).or_else(|| returned.pop()) {
                    Some(input) => Some(input),
                    None => {
                        let resume = |failure: JoinError| std::panic::resume_unwind(failure.into_panic());
                        tokio::select! {
                            Ok(()) = shutdown_requests.changed() => shutdown_requests.borrow_and_update().map(Input::ShutdownRequested),
                            Some((request, result)) = in_flight.next() => Some(Input::StoreResponded { request, result }),
                            () = returned.ready.notified() => Some(returned.pop().unwrap_or(Input::Tick)),
                            message = received.recv() => match message { Some(input) => Some(input), None => break },
                            Some(joined) = handling.join_next() => Some(joined.unwrap_or_else(resume)),
                            () = store.changed() => Some(Input::Changed),
                            () = &mut sleeping, if wake.is_some() => {
                                wake = None;
                                Some(Input::Tick)
                            },
                        }
                    }
                };
                let (now, wall) = (Instant::now(), Timestamp::now());
                for command in input.into_iter().flat_map(|input| state.step(input, now, wall)) {
                    match command {
                        Command::Deliver { reply, event } => pending.extend(reply.send(event).err().map(Input::UndeliveredEvent)),
                        Command::Complete { reply, result } => drop(reply.send(result)),
                        Command::Respond { reply, result } => drop(reply.send(result)),
                        Command::Handle { delivery, request, reply } => {
                            let effect = store.handle(request, now);
                            drop(handling.spawn(async move { Input::HandlerResponded { delivery, result: effect.await, reply } }));
                        }
                        Command::Request(request) => {
                            let request_kind = request.kind();
                            let effect = store.execute(request, now, wall);
                            in_flight.push(async move { (request_kind, effect.await) });
                        }
                        Command::Wait { until } => {
                            until.filter(|&next| wake != Some(next)).into_iter().for_each(|next| sleeping.as_mut().reset(next));
                            wake = until;
                        }
                        Command::Exit => break 'drive,
                    }
                }
            }
        });
        Self {
            inputs,
            undelivered,
            shutdown,
            stopped: AbortOnDropHandle::new(task).map(|joined| joined.map_err(Arc::new)).boxed().shared(),
            #[cfg(feature = "postgres")]
            postgres,
        }
    }
}

// --- [EVENTS]

impl UndeliveredEvents {
    fn pop(&self) -> Option<Input> { self.events.lock().unwrap_or_else(PoisonError::into_inner).pop_front().map(Input::UndeliveredEvent) }
}

impl Drop for PendingPoll<'_> {
    fn drop(&mut self) {
        self.answer.close();
        match self.answer.try_recv() {
            Ok(answer) => {
                let undelivered = &self.worker.undelivered;
                undelivered.events.lock().unwrap_or_else(PoisonError::into_inner).push_back(answer);
                undelivered.ready.notify_one();
            }
            Err(TryRecvError::Empty | TryRecvError::Closed) => {}
        }
    }
}

pub(crate) async fn cancellation_reason(mut receiver: watch::Receiver<Option<CancellationReason>>) -> CancellationReason {
    receiver.wait_for(Option::is_some).await.map_or(CancellationReason::Lost, |reason| reason.unwrap_or(CancellationReason::Lost))
}
