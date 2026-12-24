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
#[cfg(feature = "postgres")]
use crate::postgres::Postgres;
use crate::workflow::{HandlerRequest, HandlerResponse};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Store: Send + Sync {
    fn execute(self: Arc<Self>, request: Request, now: Instant, wall: Timestamp) -> BoxFuture<'static, Result<Response, JobsError>>;

    fn handle(self: Arc<Self>, request: HandlerRequest, now: Instant) -> BoxFuture<'static, Result<HandlerResponse, JobsError>>;

    #[cfg(feature = "postgres")]
    fn postgres(&self) -> Option<Postgres> { None }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Worker {
    pub(crate) fn spawn(store: Arc<dyn Store>, mut changed: watch::Receiver<()>, config: WorkerConfig) -> Self {
        let mut state = WorkerState::new(config, Instant::now(), Timestamp::now());
        let (inputs, mut received) = mpsc::channel(256);
        let (delivered, events) = mpsc::channel(1);
        let (slots, mut polls) = watch::channel(None);
        let (shutdown, mut shutdown_requests) = watch::channel(None);
        #[cfg(feature = "postgres")]
        let postgres = store.postgres();
        let task = tokio::spawn(async move {
            let mut effects = FuturesUnordered::<BoxFuture<'static, Input>>::new();
            let mut wake = None;
            let mut input = Input::Tick;
            loop {
                let (now, wall) = (Instant::now(), Timestamp::now());
                let can_deliver = delivered.capacity() > 0;
                for command in state.step(input, now, wall, can_deliver) {
                    match command {
                        Command::Deliver(event) => drop(delivered.try_send(event)),
                        Command::Complete { reply, result } => drop(reply.send(result)),
                        Command::Respond { reply, result } => drop(reply.send(result)),
                        Command::Handle { delivery, request, reply } => {
                            let effect = tokio::spawn(Arc::clone(&store).handle(request, now));
                            effects.push(Box::pin(async move {
                                let result = effect.await.unwrap_or_else(|failure| std::panic::resume_unwind(failure.into_panic()));
                                Input::HandlerResponded { delivery, result, reply }
                            }));
                        }
                        Command::Request(request) => {
                            let kind = request.kind();
                            let effect = Arc::clone(&store).execute(request, now, wall);
                            effects.push(Box::pin(async move { Input::StoreResponded { request: kind, result: effect.await } }));
                        }
                        Command::Wait { until } => wake = until,
                        Command::Exit(result) => return result,
                    }
                }
                input = tokio::select! {
                    biased;
                    Ok(()) = shutdown_requests.changed() => shutdown_requests.borrow_and_update().map_or(Input::Tick, Input::ShutdownRequested),
                    Some(answered) = effects.next() => answered,
                    message = received.recv() => match message {
                        Some(sent) => sent,
                        None => return Ok(()),
                    },
                    Ok(()) = polls.changed() => Input::Polled(*polls.borrow_and_update()),
                    Ok(_permit) = delivered.reserve(), if !can_deliver => Input::Tick,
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
            stopped: AbortOnDropHandle::new(task).map(|joined| joined.map_err(|source| JobsError::WorkerStopped { source: Some(Arc::new(source)) }).flatten()).boxed().shared(),
            #[cfg(feature = "postgres")]
            postgres,
        }
    }
}
