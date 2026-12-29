use core::{future::ready, ops::ControlFlow, pin::pin, sync::atomic::AtomicU32};
use std::sync::{Arc, nonpoison::Mutex};

use futures::future::{BoxFuture, FutureExt, OptionFuture};
use futures::stream::{self, FuturesUnordered, StreamExt};
use jiff::Timestamp;
use tokio::sync::{self, mpsc, watch};
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::state_machine::{Command, DeliveryChange, Input, LeaseRequest, LeaseStatus, Leased, Recorded, ScheduleState, WorkerState};
use super::{Draining, Worker, WorkerConfig};
use crate::{errors::JobsError, job::Lease, workflow::StepRequest};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Store: Send + Sync + 'static {
    fn lease(&self, request: &LeaseRequest, config: &WorkerConfig) -> impl Future<Output = Result<Leased, JobsError>> + Send;

    fn update(&self, changes: &[(Lease, DeliveryChange)], config: &WorkerConfig) -> impl Future<Output = Result<Vec<LeaseStatus>, JobsError>> + Send;

    fn enqueue_scheduled(&self, name: &str, due: Option<Timestamp>) -> impl Future<Output = Result<ScheduleState, JobsError>> + Send;

    fn record_step(&self, step: &StepRequest) -> impl Future<Output = Recorded> + Send;

    fn observe_draining(&self, _worker: Uuid, _states: watch::Receiver<Option<Draining>>, _config: &WorkerConfig) -> impl Future<Output = ()> + Send { ready(()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Worker {
    pub(crate) fn spawn(store: impl Store, mut notified: watch::Receiver<impl Send + Sync + 'static>, config: WorkerConfig) -> Self {
        let (config, stopping) = (Arc::new(config), CancellationToken::new());
        let (inputs, mut received) = mpsc::unbounded_channel();
        let (wake_poll, readiness) = mpsc::channel(1);
        let (slots, mut polls) = watch::channel(None);
        let shared = Arc::new(Mutex::new(WorkerState::new(Arc::clone(&config), Instant::now())));
        let state = Arc::downgrade(&shared);
        let (id, (reports, draining)) = (Uuid::now_v7(), watch::channel(None));
        let statuses = draining.clone();
        let (settings, stopped) = (Arc::clone(&config), stopping.clone());
        let task = tokio::spawn(async move {
            let (store, settings) = (&store, &settings);
            let driving = async move {
                let worker_config = settings.as_ref();
                let mut requests = FuturesUnordered::<BoxFuture<'_, Input>>::new();
                let mut sent = stream::poll_fn(move |context| received.poll_recv(context)).chain(stream::once(ready(Input::Abandoned)));
                let mut stop_requested = pin!(stopped.cancelled().fuse());
                let mut input = stop_requested.as_mut().now_or_never().map_or(Input::Tick, |()| Input::ShutdownRequested);
                loop {
                    let (commands, next, report) = {
                        let mut worker = shared.lock();
                        let now = Instant::now();
                        let (commands, next) = worker.step(input, now, Timestamp::now(), *polls.borrow_and_update());
                        (commands, next, worker.draining())
                    };
                    if let Some(status) = report {
                        let current = next.is_continue().then_some(status);
                        reports.send_if_modified(|held| {
                            let changed = *held != current;
                            *held = current;
                            changed
                        });
                    }
                    for command in commands {
                        match command {
                            Command::Ready => _ = wake_poll.try_send(()),
                            Command::Answer(reply, answer) => drop(reply.send(answer)),
                            Command::Lease(request) => requests.push(Box::pin(async move { Input::Leased(store.lease(&request, worker_config).await) })),
                            Command::Update(changes) => requests.push(Box::pin(async move {
                                let result = store.update(&changes, worker_config).await;
                                Input::Updated { changes, result }
                            })),
                            Command::EnqueueScheduled { schedule, name, due } =>
                                requests.push(Box::pin(async move { Input::Scheduled { schedule, result: store.enqueue_scheduled(&name, due).await } })),
                            Command::RecordStep(step, reply) => requests.push(Box::pin(async move {
                                let recorded = store.record_step(&step).await;
                                Input::StepRecorded { step, recorded, reply }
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
                        Ok(()) = polls.changed() => Input::Tick,
                        Ok(()) = notified.changed() => Input::Changed,
                        Some(()) = OptionFuture::from(wake.map(time::sleep_until)) => Input::Tick,
                    };
                }
            };
            let (ended, ()) = tokio::join!(driving, store.observe_draining(id, statuses, settings));
            ended
        });
        Self {
            id,
            draining,
            inputs,
            request_sequence: AtomicU32::new(1),
            slots,
            state,
            readiness: sync::Mutex::new(readiness),
            stopping,
            config,
            stopped: task.map(|joined| joined.unwrap_or_else(|source| Err(JobsError::WorkerStopped { source: Some(Arc::new(source)) }))).boxed().shared(),
            #[cfg(feature = "postgres")]
            postgres: None,
        }
    }
}
