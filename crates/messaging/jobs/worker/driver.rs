use core::{ops::ControlFlow, pin::pin};
use std::sync::{Arc, nonpoison::Mutex};

use futures::future::{BoxFuture, FutureExt, OptionFuture};
use futures::stream::{FuturesUnordered, StreamExt};
use jiff::Timestamp;
use tokio::sync::{self, mpsc, watch};
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::state_machine::{Command, Input, WorkerState};
use super::{Link, Worker, WorkerConfig};
use crate::{errors::JobsError, store::Store};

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
        let (statuses, stop) = (draining.clone(), stopping.clone());
        #[cfg(feature = "postgres")]
        let postgres = store.postgres().cloned();
        let task = tokio::spawn(async move {
            config.check_schedules()?;
            let (store, config) = (&store, config.as_ref());
            let driving = async move {
                let mut requests = FuturesUnordered::<BoxFuture<'_, Input>>::new();
                let mut stop_requested = pin!(stop.cancelled().fuse());
                let mut input = stop_requested.as_mut().now_or_never().map_or(Input::Tick, |()| Input::ShutdownRequested);
                loop {
                    let (commands, next, report) = {
                        let mut worker = shared.lock();
                        let (commands, next) = worker.step(input, Instant::now(), Timestamp::now(), *polls.borrow_and_update());
                        (commands, next, worker.draining())
                    };
                    let report = report.filter(|_| next.is_continue());
                    reports.send_if_modified(|reported| (*reported != report).then(|| *reported = report).is_some());
                    for command in commands {
                        match command {
                            Command::Ready => _ = wake_poll.try_send(()),
                            Command::Answer(reply, answer) => drop(reply.send(answer)),
                            Command::Completed(reply, answer) => drop(reply.send(answer)),
                            Command::Record { request, step } =>
                                requests.push(Box::pin(async move { Input::Recorded { delivery: step.lease.delivery, request, answer: store.record_step(&step).await } })),
                            Command::Lease(request) => requests.push(Box::pin(async move { Input::Leased(store.lease(&request, config).await) })),
                            Command::Update(changes) => requests.push(Box::pin(async move { Input::Updated { result: store.update(&changes, config).await, changes } })),
                            Command::EnqueueScheduled { schedule, name, due } =>
                                requests.push(Box::pin(async move { Input::Scheduled { schedule, result: store.enqueue_scheduled(&name, due).await } })),
                        }
                    }
                    let wake = match next {
                        ControlFlow::Continue(wake) => wake,
                        ControlFlow::Break(ended) => {
                            received.close();
                            return ended;
                        }
                    };
                    input = tokio::select! {
                        biased;
                        () = &mut stop_requested => Input::ShutdownRequested,
                        Some(answered) = requests.next() => answered,
                        Some(sent) = received.recv() => sent,
                        Ok(()) = polls.changed() => Input::Tick,
                        Ok(()) = notified.changed() => Input::Changed,
                        Some(()) = OptionFuture::from(wake.map(time::sleep_until)) => Input::Tick,
                    };
                }
            };
            let (ended, ()) = tokio::join!(driving, store.observe_draining(id, statuses, config));
            ended
        });
        let stopped = task.map(|joined| joined.unwrap_or_else(|source| Err(JobsError::WorkerStopped { source: Some(Arc::new(source)) }))).boxed().shared();
        let link = Link {
            inputs,
            stopping,
            stopped,
            #[cfg(feature = "postgres")]
            postgres,
        };
        Self { id, link: Arc::new(link), draining, slots, state, readiness: sync::Mutex::new(readiness) }
    }
}
