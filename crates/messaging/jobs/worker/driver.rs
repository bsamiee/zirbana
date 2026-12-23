use core::future;
use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt};
use futures::stream::{FuturesUnordered, StreamExt};
use jiff::Timestamp;
use tokio::sync::{Mutex, mpsc, watch};
use tokio::time::{self, Instant};
use tokio_util::task::AbortOnDropHandle;

use super::state_machine::{Command, Input, Request, Response, WorkerState};
use super::{Worker, WorkerConfig};
use crate::errors::JobsError;
use crate::memory::MemoryQueue;
#[cfg(feature = "postgres")]
use crate::postgres::queue::QueueConsumer;
use crate::workflow::{HandlerRequest, HandlerResponse};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) enum Store {
    Memory {
        queue: MemoryQueue,
        version: Option<String>,
    },
    #[cfg(feature = "postgres")]
    Postgres(Arc<QueueConsumer>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STORES]

impl Store {
    fn execute(&self, request: Request, now: Instant, wall: Timestamp) -> BoxFuture<'static, Result<Response, JobsError>> {
        match self {
            Self::Memory { queue, version } => {
                let answer = queue.change(|memory| match request {
                    Request::Lease { count, duration, attempts } => {
                        let (envelopes, again) = memory.lease(count, now, wall, duration, attempts, version.as_deref());
                        Response::Leased { envelopes, deadline: now + duration, again }
                    }
                    Request::Renew { at, leases, duration } => Response::Renewed { at, statuses: memory.renew(leases, now, duration) },
                    Request::Settle { settlements } => Response::Settled(memory.settle(settlements, now, wall)),
                    Request::EnqueueScheduled { slot, first } => Response::Scheduled { last: memory.enqueue_scheduled(slot, first, now, wall) },
                });
                matches!(answer, Response::Settled(_) | Response::Scheduled { .. }).then(|| queue.changed.send_replace(()));
                Box::pin(future::ready(Ok(answer)))
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(consumer) => {
                let consumer = Arc::clone(consumer);
                Box::pin(async move { consumer.execute(request).await })
            }
        }
    }

    fn handle(&self, request: HandlerRequest, now: Instant) -> BoxFuture<'static, Result<HandlerResponse, JobsError>> {
        match self {
            Self::Memory { queue, version: _ } => {
                let answer = queue.change(|memory| memory.handle(request, now));
                queue.changed.send_replace(());
                Box::pin(future::ready(answer))
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(consumer) => {
                let consumer = Arc::clone(consumer);
                Box::pin(async move { consumer.handle(&request).await })
            }
        }
    }
}

// --- [LOOP]

impl Worker {
    pub(crate) fn spawn(store: Store, mut changed: watch::Receiver<()>, config: WorkerConfig) -> Self {
        let mut state = WorkerState::new(config, Instant::now(), Timestamp::now());
        let (inputs, mut received) = mpsc::channel(256);
        let (delivered, events) = mpsc::channel(1);
        let (slots, mut polls) = watch::channel(None);
        let (shutdown, mut shutdown_requests) = watch::channel(None);
        #[cfg(feature = "postgres")]
        let postgres = match &store {
            Store::Postgres(consumer) => Some(consumer.postgres().clone()),
            Store::Memory { .. } => None,
        };
        let task = tokio::spawn(async move {
            let mut effects = FuturesUnordered::<BoxFuture<'static, Input>>::new();
            let mut wake = None;
            let mut input = Input::Tick;
            loop {
                let (now, wall) = (Instant::now(), Timestamp::now());
                for command in state.step(input, now, wall) {
                    match command {
                        Command::Deliver(event) => drop(delivered.try_send(event)),
                        Command::Complete { reply, result } => drop(reply.send(result)),
                        Command::Respond { reply, result } => drop(reply.send(result)),
                        Command::Handle { delivery, request, reply } => {
                            let effect = tokio::spawn(store.handle(request, now));
                            effects.push(Box::pin(async move {
                                let result = effect.await.unwrap_or_else(|failure| std::panic::resume_unwind(failure.into_panic()));
                                Input::HandlerResponded { delivery, result, reply }
                            }));
                        }
                        Command::Request(request) => {
                            let kind = request.kind();
                            let effect = store.execute(request, now, wall);
                            effects.push(Box::pin(async move { Input::StoreResponded { request: kind, result: effect.await } }));
                        }
                        Command::Wait { until } => wake = until,
                        Command::Exit => return,
                    }
                }
                input = tokio::select! {
                    biased;
                    Ok(()) = shutdown_requests.changed() => shutdown_requests.borrow_and_update().map_or(Input::Tick, Input::ShutdownRequested),
                    Some(answered) = effects.next() => answered,
                    message = received.recv() => match message {
                        Some(sent) => sent,
                        None => return,
                    },
                    Ok(()) = polls.changed() => Input::Polled(*polls.borrow_and_update()),
                    Ok(()) = changed.changed() => Input::Changed,
                    () = time::sleep_until(wake.unwrap_or(now)), if wake.is_some() => Input::Tick,
                };
            }
        });
        Self {
            inputs,
            slots,
            events: Mutex::new(events),
            shutdown,
            stopped: AbortOnDropHandle::new(task).map(|joined| joined.map_err(Arc::new)).boxed().shared(),
            #[cfg(feature = "postgres")]
            postgres,
        }
    }
}
