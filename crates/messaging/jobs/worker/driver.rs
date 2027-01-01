use core::{ops::ControlFlow, time::Duration};
use std::sync::{Arc, nonpoison::Mutex};

use futures::future::{BoxFuture, FutureExt, OptionFuture, join_all};
use futures::stream::{FuturesUnordered, StreamExt};
use jiff::{SignedDuration, Timestamp};
use tokio::sync::{self, mpsc, watch};
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::state_machine::WorkerState;
use super::{Command, Input, Link, Worker};
use crate::configuration::WorkerConfig;
use crate::errors::JobsError;
use crate::schedule::Schedule;
use crate::store::{LeaseRequest, ScheduleState, Store, WorkerActivity, WorkerRecord};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Worker {
    pub(crate) fn spawn(store: impl Store, mut notified: watch::Receiver<impl Send + Sync + 'static>, config: WorkerConfig) -> Self {
        let (id, config, stopping) = (Uuid::now_v7(), Arc::new(config), CancellationToken::new());
        let (inputs, mut received) = mpsc::unbounded_channel();
        let (wake_poll, readiness) = mpsc::channel(1);
        let shared = Arc::new(Mutex::new(WorkerState::new(Arc::clone(&config), Instant::now())));
        let state = Arc::downgrade(&shared);
        let (reports, activity) = watch::channel(WorkerActivity::default());
        let (store, worker, stop, events) = (Arc::new(store), WorkerRecord { id, config, activity: activity.clone() }, stopping.clone(), inputs.clone());
        let shared_store = Arc::clone(&store);
        let task = tokio::spawn(async move {
            worker.config.check_schedules()?;
            let (store, worker) = (&*store, &worker);
            let scheduling = join_all(worker.config.schedules.iter().map(|schedule| enqueue_due(store, schedule, worker.config.retry_interval(), &events).boxed()));
            let driving = async move {
                let mut requests = FuturesUnordered::<BoxFuture<'_, Input>>::new();
                let mut input = Input::Tick;
                loop {
                    let (commands, next, current) = {
                        let mut state = shared.lock();
                        let (commands, next) = state.step(input, Instant::now());
                        (commands, next, state.activity())
                    };
                    reports.send_if_modified(|reported| (*reported != current).then(|| *reported = current).is_some());
                    for command in commands {
                        match command {
                            Command::Ready => _ = wake_poll.try_send(()),
                            Command::Record { request, step } =>
                                requests.push(Box::pin(async move { Input::Recorded { delivery: step.lease.delivery, request, record: store.record_step(&step).await } })),
                            Command::Lease(request) => requests.push(Box::pin(async move { lease(store, &request, worker).await })),
                            Command::Update(changes) => requests.push(Box::pin(async move { Input::Updated { result: store.update(&changes, worker).await, changes } })),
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
                        Some(answered) = requests.next() => answered,
                        Some(sent) = received.recv() => sent,
                        Ok(()) = notified.changed() => Input::Changed,
                        Some(()) = OptionFuture::from(wake.map(time::sleep_until)) => Input::Tick,
                    };
                }
            };
            let (ended, (), _stopped) = tokio::join!(driving, store.observe(worker), stop.run_until_cancelled(scheduling));
            ended
        });
        let stopped = task.map(|joined| joined.unwrap_or_else(|source| Err(JobsError::WorkerStopped { source: Arc::new(source) }))).boxed().shared();
        let link = Link { inputs, stopping, stopped, store: shared_store };
        Self { id, link: Arc::new(link), activity, state, readiness: sync::Mutex::new(readiness) }
    }
}

async fn lease(store: &impl Store, request: &LeaseRequest, worker: &WorkerRecord) -> Input {
    loop {
        let asked = Instant::now();
        match store.lease(request, worker).await {
            Err(failure) if failure.is_transient() && request.submitted().is_some() => time::sleep(worker.config.retry_interval()).await,
            result => break Input::Leased { asked, result },
        }
    }
}

async fn enqueue_due(store: &impl Store, Schedule { cron, name, missed }: &Schedule, retry_interval: Duration, events: &mpsc::UnboundedSender<Input>) -> ! {
    let (mut due, mut opened) = (None, None);
    loop {
        let (event, wait) = match store.enqueue_scheduled(name, due.take()).await {
            Ok(ScheduleState { last, clock }) => {
                let ahead = clock.duration_since(Timestamp::now());
                if opened.is_none() && ahead.abs() > SignedDuration::from_mins(1) {
                    tracing::warn!(%cron, ahead = %format_args!("{ahead:#}"), "Clock of the job store differs from the clock of this machine, its schedules follow the store");
                }
                let next = cron.due(*missed, last, *opened.get_or_insert(clock), clock).next().or_else(|| cron.following(clock));
                let wait = next.map_or(SignedDuration::MAX, |slot| slot.duration_since(clock)).clamp(SignedDuration::ZERO, SignedDuration::from_mins(1));
                due = next.filter(|&slot| slot <= clock + wait);
                (Input::Changed, wait.unsigned_abs())
            }
            Err(failure) => (Input::Failed(failure), retry_interval),
        };
        drop(events.send(event));
        time::sleep(wait).await;
    }
}
