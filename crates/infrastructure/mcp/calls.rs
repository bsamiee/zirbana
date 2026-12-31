use core::cell::OnceCell;
use core::future::pending;
use core::{num::NonZero, pin::pin, time::Duration};
use std::rc::Rc;

use futures::future::OptionFuture;
use jiff::Timestamp;
use rmcp::ErrorData;
use rmcp::model::{CallToolResponse, CallToolResult, ClientCapabilities, CreateTaskResult, JsonObject, MetaObject, ProgressNotificationParam};
use rmcp::service::{RequestContext, RoleServer, ServiceError};
use rmcp::task_manager::{DEFAULT_POLL_INTERVAL_MS, DEFAULT_TASK_TTL_MS, TaskContext, TaskExit, TaskOptions};
use rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;
use serde_json::{Value, json};
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use zirbana_deployment::host::progress::Progress;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::requests::{Invocation, OperationResult, Request};
use zirbana_service_manager::supervision::Stop;
use zirbana_terminal::capture::Capture;

use crate::server::{Connection, ConnectionState};

// --- [TYPES] ---------------------------------------------------------------------------

struct Caller {
    context: RequestContext<RoleServer>,
    task: OnceCell<TaskContext>,
}

impl Caller {
    async fn cancelled(&self) {
        self.context.ct.cancelled().await;
        OptionFuture::from(self.task.get().map(TaskContext::cancelled)).await;
    }

    async fn tell(&self, step: u32, event: &Progress) -> Result<(), ServiceError> {
        let message = event.to_string();
        if let Some(task) = self.task.get() {
            let numbered = if let Progress::RunEvent { id, environment, event } = event { Some(format!("run {id} in {environment}, event {}: {message}", event.sequence)) } else { None };
            task.set_status_message(numbered.unwrap_or_else(|| message.clone()));
        }
        let Some(token) = self.context.meta.get_progress_token() else { return Ok(()) };
        let mut notice = ProgressNotificationParam::new(token, step.into()).with_message(message);
        notice.meta = Some(MetaObject(JsonObject::from_iter([("zirbana/progress".to_owned(), json!(event))])).into());
        self.context.peer.notify_progress(notice).await
    }

    async fn follow(&self, mut events: broadcast::Receiver<Progress>) -> bool {
        let mut is_complete = true;
        for step in 1_u32.. {
            match events.recv().await {
                Ok(event) => is_complete &= self.tell(step, &event).await.is_ok(),
                Err(RecvError::Lagged(_)) => is_complete = false,
                Err(RecvError::Closed) => break,
            }
        }
        is_complete
    }

    async fn answered(&self, work: impl Future<Output = Invocation>, events: broadcast::Receiver<Progress>, stop: &CancellationToken) -> (CallToolResult, bool) {
        let following = async {
            tokio::select! {
                is_complete = self.follow(events) => is_complete,
                () = stop.cancelled() => false,
            }
        };
        let mut answer = pin!(async { tokio::join!(work, following) });
        let (answer, is_complete) = tokio::select! {
            biased;
            () = self.cancelled() => {
                stop.cancel();
                answer.await
            }
            answer = &mut answer => answer,
        };
        let is_missing = !is_complete && self.context.meta.get_progress_token().is_some();
        let meta = is_missing.then(|| MetaObject(JsonObject::from_iter([("zirbana/progressIncomplete".to_owned(), Value::Bool(true))])));
        let is_cancelled = matches!(&answer.result, OperationResult::Failed { failure } if failure.cancelled && failure.run.is_none() && failure.partial.is_none());
        (tool_result(&answer).with_meta(meta), is_cancelled)
    }
}

impl Connection {
    pub(crate) fn begin(&self, command: &'static str, stop: CancellationToken) -> (Run, Host) {
        let ConnectionState { host, within, .. } = self.0.as_ref();
        let started = Timestamp::now();
        (Run::new(command, started).with_cancellation(stop).within(*within), Host { started, ..host.clone() })
    }

    pub(crate) async fn call<Input: 'static>(
        &self,
        context: RequestContext<RoleServer>,
        command: &'static str,
        request: Request<Input>,
        work: impl AsyncFnOnce(Self, Request<Input>, Run, Host) -> Invocation + 'static,
    ) -> Result<CallToolResponse, ErrorData> {
        let ConnectionState { stopped, children, tasks, .. } = self.0.as_ref();
        let stop = stopped.child_token();
        let (run, host) = self.begin(command, stop.clone());
        let limit = run.within(request.place.timeout).timeout;
        let options = context.client_capabilities().filter(ClientCapabilities::supports_tasks).map(|_| {
            let budget = limit.map(|limit| Duration::from(limit).saturating_add(<Stop>::GRACE).as_millis());
            TaskOptions::new().with_ttl_ms(budget.map(|budget| DEFAULT_TASK_TTL_MS.max(u64::try_from(budget).unwrap_or(u64::MAX))))
        });
        let (events, followed) = broadcast::channel(1024);
        let open = events.downgrade();
        let run = run.with_progress(move |event| {
            if let Some(events) = open.upgrade() {
                drop(events.send(event))
            }
        });
        let connection = self.clone();
        let working = async move {
            let answer = Box::pin(work(connection, request, run, host)).await;
            drop(events);
            answer
        };
        let caller = Rc::new(Caller { context, task: OnceCell::new() });
        let (listener, stopping) = (Rc::clone(&caller), stop.clone());
        let mut answering = children.spawn_local(async move { listener.answered(working, followed, &stopping).await });
        let lasting = async {
            sleep(Duration::from_millis(DEFAULT_POLL_INTERVAL_MS)).await;
            if options.is_none() || caller.context.ct.is_cancelled() {
                pending::<()>().await;
            }
        };
        tokio::select! {
            biased;
            ended = &mut answering => return ended.map(|(result, _)| result.into()).map_err(internal),
            () = lasting => {}
        }
        let abandoned = stop.drop_guard();
        let created = tasks.spawn(options.unwrap_or_default(), move |context| {
            drop(caller.task.set(context));
            Box::pin(async move {
                let (result, is_cancelled) = answering.await.map_err(|error| TaskExit::Error(internal(error)))?;
                drop(abandoned.disarm());
                if is_cancelled { Err(TaskExit::Cancelled) } else { Ok(result) }
            })
        });
        Ok(CallToolResponse::Task(CreateTaskResult::new(created)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ANSWERS]

pub(crate) fn tool_result(answer: &Invocation) -> CallToolResult {
    let form = if answer.is_successful() { CallToolResult::structured } else { CallToolResult::structured_error };
    form(json!(answer.result))
}

pub(crate) fn internal(error: impl core::fmt::Display) -> ErrorData { ErrorData::internal_error(error.to_string(), None) }

// --- [CAPTURES]

pub(crate) const fn capture() -> Capture {
    const ESCAPED: usize = r"\u0000".len() + r"\\u0000".len();
    const LIMIT: NonZero<usize> = NonZero::new(DEFAULT_MAX_LINE_LENGTH / (4 * ESCAPED).next_power_of_two()).unwrap();
    Capture::new(LIMIT)
}
