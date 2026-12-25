use core::future::ready;
use core::iter::repeat_with;
use core::num::NonZero;
use core::ops::ControlFlow;
use core::pin::pin;
use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt, OptionFuture};
use futures::stream::{self, FuturesUnordered, StreamExt};
use jiff::Timestamp;
use tokio::sync::{Mutex, mpsc, watch};
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::state_machine::{Command, DeliveryChange, Input, LeaseRequest, LeaseStatus, Leased, Occurrence, Recorded, WorkerState};
use super::{Worker, WorkerConfig};
use crate::errors::JobsError;
use crate::job::Lease;
use crate::workflow::StepRequest;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Store: Send + Sync + 'static {
    fn lease(&self, request: &LeaseRequest, config: &WorkerConfig) -> impl Future<Output = Result<Leased, JobsError>> + Send;

    fn update(&self, changes: &[(Lease, DeliveryChange)], config: &WorkerConfig) -> impl Future<Output = Result<Vec<LeaseStatus>, JobsError>> + Send;

    fn enqueue_scheduled(&self, name: &str, due: Option<Timestamp>) -> impl Future<Output = Result<Occurrence, JobsError>> + Send;

    fn record_step(&self, request: StepRequest) -> impl Future<Output = Recorded> + Send;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Worker {
    pub(crate) fn spawn(store: impl Store, mut notified: watch::Receiver<()>, config: WorkerConfig) -> Self {
        let (config, stopping) = (Arc::new(config), CancellationToken::new());
        let (inputs, mut received) = mpsc::unbounded_channel();
        let (delivered, events) = mpsc::channel(1);
        let (slots, mut polls) = watch::channel(None);
        let (settings, stopped) = (Arc::clone(&config), stopping.clone());
        let task = tokio::spawn(async move {
            let (store, stated) = (&store, &*settings);
            let lease = move |request: LeaseRequest| {
                async move {
                    let result = store.lease(&request, stated).await;
                    Input::Leased { request, result }
                }
                .boxed()
            };
            let mut state = WorkerState::new(Arc::clone(&settings), Instant::now());
            let mut requests = FuturesUnordered::<BoxFuture<'_, Input>>::new();
            let mut sent = stream::poll_fn(|context| received.poll_recv(context)).chain(stream::once(ready(Input::Abandoned)));
            let mut stop_requested = pin!(stopped.cancelled().fuse());
            let mut input = Input::Tick;
            loop {
                let can_deliver = delivered.capacity() > 0;
                let (commands, next) = state.step(input, Instant::now(), Timestamp::now(), can_deliver);
                for command in commands {
                    match command {
                        Command::Deliver(event) => drop(delivered.try_send(event)),
                        Command::Answer(reply, answer) => drop(reply.send(answer)),
                        Command::Lease(count) => {
                            let deliveries = repeat_with(Uuid::now_v7).take(NonZero::<usize>::from(count).get()).collect();
                            requests.push(lease(LeaseRequest { deliveries, is_repeated: false }));
                        }
                        Command::RepeatLease(request) => requests.push(lease(request)),
                        Command::Update(changes) => requests.push(Box::pin(async move {
                            let deadline = Instant::now() + stated.lease.get();
                            let result = store.update(&changes, stated).await;
                            Input::Updated { deadline, changes, result }
                        })),
                        Command::EnqueueScheduled { schedule, name, due } => requests.push(Box::pin(async move { Input::Scheduled { schedule, result: store.enqueue_scheduled(&name, due).await } })),
                        Command::RecordStep(request, reply) => requests.push(Box::pin(async move {
                            let (delivery, kind) = (request.lease.delivery, request.operation.kind);
                            Input::StepRecorded { delivery, kind, recorded: store.record_step(request).await, reply }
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
                    Some(asked) = sent.next() => asked,
                    Ok(()) = polls.changed() => Input::Polled(*polls.borrow_and_update()),
                    Ok(_permit) = delivered.reserve(), if !can_deliver => Input::Tick,
                    Ok(()) = notified.changed() => Input::Changed,
                    Some(()) = OptionFuture::from(wake.map(time::sleep_until)) => Input::Tick,
                };
            }
        });
        Self {
            inputs,
            slots,
            events: Mutex::new(events),
            stopping,
            config,
            stopped: task.map(|joined| joined.unwrap_or_else(|source| Err(JobsError::WorkerStopped { source: Some(Arc::new(source)) }))).boxed().shared(),
            #[cfg(feature = "postgres")]
            postgres: None,
        }
    }
}
