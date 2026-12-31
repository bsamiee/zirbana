use core::cell::OnceCell;
use core::{num::NonZero, pin::pin, time::Duration};
use std::rc::Rc;

use jiff::Timestamp;
use rmcp::ErrorData;
use rmcp::model::{CallToolResponse, CallToolResult, ClientCapabilities, CreateTaskResult, JsonObject, MetaObject, ProgressNotificationParam};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::task_manager::{DEFAULT_POLL_INTERVAL_MS, DEFAULT_TASK_TTL_MS, TaskContext, TaskExit, TaskOptions};
use rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinError;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use zirbana_deployment::host::progress::Progress;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::requests::{Invocation, OperationResult, Request};
use zirbana_service_manager::supervision::Stop;
use zirbana_terminal::capture::Capture;

use crate::server::{Connection, ConnectionState};

// --- [TYPES] ---------------------------------------------------------------------------

struct Follower {
    events: mpsc::WeakSender<Progress>,
    lagged: CancellationToken,
}

impl Follower {
    fn send(&self, event: Progress) {
        let Some(events) = self.events.upgrade().filter(|_| !self.lagged.is_cancelled()) else { return };
        drop(events.try_send(event).inspect_err(|_| self.lagged.cancel()));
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
        let limit = run.within(request.place.timeout).time_limit();
        let options = context.client_capabilities().filter(ClientCapabilities::supports_tasks).map(|_| {
            let budget = limit.map(|limit| Duration::from(limit).saturating_add(<Stop>::GRACE).as_millis());
            TaskOptions::new().with_ttl_ms(budget.map(|budget| DEFAULT_TASK_TTL_MS.max(u64::try_from(budget).unwrap_or(u64::MAX))))
        });
        let (lagged, task) = (CancellationToken::new(), Rc::new(OnceCell::new()));
        let (sender, events) = mpsc::channel(1024);
        let run = if options.is_some() || context.meta.get_progress_token().is_some() {
            let follower = Follower { events: sender.downgrade(), lagged: lagged.clone() };
            run.with_progress(move |event| follower.send(event))
        } else {
            run
        };
        let connection = self.clone();
        let working = async move {
            let answer = Box::pin(work(connection, request, run, host)).await;
            drop(sender);
            answer
        };
        let cancelled = context.ct.clone();
        let mut answering = children.spawn_local(answered(working, context, Rc::clone(&task), events, stop.clone(), lagged));
        let finished = |ended: Result<(Invocation, Option<MetaObject>), JoinError>| ended.map(|(answer, meta)| tool_result(&answer).with_meta(meta).into()).map_err(internal);
        let Some(options) = options else { return finished(answering.await) };
        if let Ok(ended) = timeout(Duration::from_millis(DEFAULT_POLL_INTERVAL_MS), &mut answering).await {
            return finished(ended);
        }
        if cancelled.is_cancelled() {
            return finished(answering.await);
        }
        let abandoned = stop.drop_guard();
        let created = tasks.spawn(options, move |context| {
            drop(task.set(context));
            Box::pin(async move {
                let (answer, meta) = answering.await.map_err(|error| TaskExit::Error(internal(error)))?;
                drop(abandoned.disarm());
                match &answer.result {
                    OperationResult::Failed { failure } if failure.cancelled && failure.run.is_none() && failure.partial.is_none() => Err(TaskExit::Cancelled),
                    OperationResult::Failed { .. } | OperationResult::Completed { .. } => Ok(tool_result(&answer).with_meta(meta)),
                }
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

async fn answered(
    work: impl Future<Output = Invocation>,
    context: RequestContext<RoleServer>,
    task: Rc<OnceCell<TaskContext>>,
    events: mpsc::Receiver<Progress>,
    stop: CancellationToken,
    lagged: CancellationToken,
) -> (Invocation, Option<MetaObject>) {
    let cancelled = async {
        context.ct.cancelled().await;
        if let Some(task) = task.get() {
            task.cancelled().await;
        }
    };
    let following = async {
        if notify(&context, &task, events, &stop).await.is_none() {
            lagged.cancel();
        }
    };
    let mut answer = pin!(async { tokio::join!(following, work).1 });
    let answer = tokio::select! {
        biased;
        () = cancelled => {
            stop.cancel();
            answer.await
        }
        answer = &mut answer => answer,
    };
    let meta = lagged.is_cancelled().then(|| MetaObject(JsonObject::from_iter([("zirbana/progressIncomplete".to_owned(), Value::Bool(true))])));
    (answer, meta)
}

async fn notify(context: &RequestContext<RoleServer>, task: &OnceCell<TaskContext>, mut events: mpsc::Receiver<Progress>, stop: &CancellationToken) -> Option<()> {
    let token = context.meta.get_progress_token();
    for step in 1_u32.. {
        let Some(event) = events.recv().await else { break };
        let message = event.to_string();
        task.get().into_iter().for_each(|task| {
            task.set_status_message(match &event {
                Progress::RunEvent { id, environment, event } => format!("run {id} in {environment}, event {}: {message}", event.sequence),
                _ => message.clone(),
            });
        });
        let Some(token) = token.clone() else { continue };
        let mut notice = ProgressNotificationParam::new(token, step.into()).with_message(message);
        notice.meta = Some(MetaObject(JsonObject::from_iter([("zirbana/progress".to_owned(), json!(event))])).into());
        tokio::select! {
            () = stop.cancelled() => return None,
            sent = context.peer.notify_progress(notice) => sent.ok()?,
        }
    }
    Some(())
}

// --- [CAPTURES]

pub(crate) const fn capture() -> Capture {
    const ESCAPED: usize = r"\u0000".len() + r"\\u0000".len();
    const LIMIT: NonZero<usize> = NonZero::new(DEFAULT_MAX_LINE_LENGTH / (4 * ESCAPED).next_power_of_two()).unwrap();
    Capture::new(LIMIT)
}
