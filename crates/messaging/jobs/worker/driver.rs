use core::num::NonZero;
use core::ops::ControlFlow;
use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt};
use futures::stream::{FuturesUnordered, StreamExt};
use jiff::Timestamp;
use tokio::sync::{Mutex, mpsc, watch};
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

use super::state_machine::{Command, DeliveryChange, Input, LeaseStatus, Leased, Recorded, WorkerState};
use super::{Worker, WorkerConfig};
use crate::errors::JobsError;
use crate::job::Lease;
use crate::workflow::StepRequest;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Store: Send + Sync + 'static {
    fn lease(&self, count: NonZero<u16>, config: &WorkerConfig) -> impl Future<Output = Result<Leased, JobsError>> + Send;

    fn update(&self, changes: &[(Lease, DeliveryChange)], config: &WorkerConfig) -> impl Future<Output = Result<Vec<LeaseStatus>, JobsError>> + Send;

    fn enqueue_scheduled(&self, name: String, slot: Timestamp, first: bool) -> impl Future<Output = Result<Option<Timestamp>, JobsError>> + Send;

    fn record_step(&self, request: StepRequest) -> impl Future<Output = Recorded> + Send;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Worker {
    pub(crate) fn spawn(store: impl Store, mut notified: watch::Receiver<()>, config: WorkerConfig) -> Self {
        let (store, settings) = (Arc::new(store), Arc::new(config));
        let mut state = WorkerState::new(WorkerConfig::clone(&settings), Instant::now(), Timestamp::now());
        let (inputs, mut received) = mpsc::channel(256);
        let (delivered, events) = mpsc::channel(1);
        let (slots, mut polls) = watch::channel(None);
        let (stopping, grace_period) = (CancellationToken::new(), settings.grace_period);
        let stopped = stopping.clone();
        let task = tokio::spawn(async move {
            let mut requests = FuturesUnordered::<BoxFuture<'static, Input>>::new();
            let mut stop_requested = core::pin::pin!(stopped.cancelled().fuse());
            let mut input = Input::Tick;
            loop {
                let can_deliver = delivered.capacity() > 0;
                let (commands, next) = state.step(input, Instant::now(), Timestamp::now(), can_deliver);
                for command in commands {
                    let (store, settings) = (Arc::clone(&store), Arc::clone(&settings));
                    match command {
                        Command::Deliver(event) => drop(delivered.try_send(event)),
                        Command::Answer(reply, answer) => drop(reply.send(answer)),
                        Command::Lease(count) => requests.push(Box::pin(async move { Input::Leased(store.lease(count, &settings).await) })),
                        Command::Update(changes) => requests.push(Box::pin(async move {
                            let deadline = Instant::now() + settings.lease.get();
                            let result = store.update(&changes, &settings).await;
                            Input::Updated { deadline, result: result.map(|statuses| changes.into_iter().zip(statuses).map(|((lease, change), status)| (lease, change, status)).collect()) }
                        })),
                        Command::EnqueueScheduled { name, slot, first } => requests.push(Box::pin(async move { Input::Scheduled(store.enqueue_scheduled(name, slot, first).await) })),
                        Command::RecordStep(request, mut reply) => requests.push(Box::pin(async move {
                            let (delivery, kind) = (request.lease.delivery.clone(), request.operation.kind);
                            let recorded = tokio::select! {
                                recorded = store.record_step(request) => recorded,
                                () = reply.closed() => Ok(None),
                            };
                            Input::StepRecorded { delivery, kind, recorded, reply }
                        })),
                    }
                }
                let wake = match next {
                    ControlFlow::Continue(wake) => wake,
                    ControlFlow::Break(ended) => return ended,
                };
                input = tokio::select! {
                    biased;
                    () = &mut stop_requested => Input::ShutdownRequested,
                    Some(answered) = requests.next() => answered,
                    sent = received.recv() => match sent {
                        Some(sent) => sent,
                        None => return Ok(()),
                    },
                    Ok(()) = polls.changed() => Input::Polled(*polls.borrow_and_update()),
                    Ok(_permit) = delivered.reserve(), if !can_deliver => Input::Tick,
                    Ok(()) = notified.changed() => Input::Changed,
                    () = time::sleep_until(wake.unwrap_or_else(Instant::now)), if wake.is_some() => Input::Tick,
                };
            }
        });
        Self {
            inputs,
            slots,
            events: Mutex::new(events),
            stopping,
            grace_period,
            stopped: AbortOnDropHandle::new(task).map(|joined| joined.map_err(|source| JobsError::WorkerStopped { source: Some(Arc::new(source)) }).flatten()).boxed().shared(),
            #[cfg(feature = "postgres")]
            postgres: None,
        }
    }
}
