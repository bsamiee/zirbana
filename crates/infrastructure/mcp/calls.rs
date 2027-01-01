use core::future::pending;
use core::{num::NonZero, time::Duration};
use std::sync::{Arc, OnceLock};

use futures::channel::mpsc;
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use rmcp::ErrorData;
use rmcp::model::{CallToolResponse, CallToolResult, ClientCapabilities, CreateTaskResult, JsonObject, MetaObject, ProgressNotificationParam};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::task_manager::{DEFAULT_POLL_INTERVAL_MS, DEFAULT_TASK_TTL_MS, TaskContext, TaskExit, TaskOptions};
use rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;
use serde_json::json;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use zirbana_deployment::host::progress::Progress;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::requests::{Invocation, Request};
use zirbana_service_manager::supervision::Stop;
use zirbana_terminal::capture::Capture;

use crate::server::{Connection, Server};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Connection {
    pub(crate) fn begin(&self, command: &'static str, stop: CancellationToken) -> (Run, Host) {
        let Server { host, within } = &*self.server;
        (Run::new(command).with_cancellation(stop).within(*within), host.clone())
    }

    pub(crate) async fn call<Input: 'static>(
        &self,
        context: RequestContext<RoleServer>,
        command: &'static str,
        request: Request<Input>,
        work: impl AsyncFnOnce(Self, Request<Input>, Run, Host) -> Invocation + 'static,
    ) -> Result<CallToolResponse, ErrorData> {
        let Self { stopped, children, tasks, .. } = self;
        let (stop, task) = (stopped.child_token(), Arc::new(OnceLock::<TaskContext>::new()));
        let (run, host) = self.begin(command, stop.clone());
        let budget = run.within(request.place.timeout).timeout.map(|limit| Duration::from(limit).saturating_add(<Stop>::GRACE).as_millis());
        let patience = context.client_capabilities().filter(ClientCapabilities::supports_tasks).map_or(Duration::MAX, |_| Duration::from_millis(DEFAULT_POLL_INTERVAL_MS));
        let (events, followed) = mpsc::unbounded();
        let (reported, observed) = (events.clone(), Arc::clone(&task));
        let run = run.with_progress(move |event| {
            observed.get().into_iter().for_each(|task| task.set_status_message(status(&event)));
            drop(reported.unbounded_send(event));
        });
        let (connection, stopping, accepted) = (self.clone(), stop.clone(), Arc::clone(&task));
        let mut answering = children.spawn_local(async move {
            let working = async {
                let answer = Box::pin(work(connection, request, run, host)).await;
                events.close_channel();
                answer
            };
            let token = context.meta.get_progress_token();
            let telling = followed.zip(stream::iter(1_u32..)).for_each(async |(event, step)| {
                let Some(token) = token.clone() else { return };
                let mut notice = ProgressNotificationParam::new(token, step.into()).with_message(event.to_string());
                notice.meta = Some(MetaObject(JsonObject::from_iter([("zirbana/progress".to_owned(), json!(event))])).into());
                drop(context.peer.notify_progress(notice).await);
            });
            let (answer, ()) = tokio::select! {
                ended = async { tokio::join!(working, telling) } => ended,
                never = async {
                    context.ct.cancelled().await;
                    OptionFuture::from(accepted.get().map(TaskContext::cancelled)).await;
                    stopping.cancel();
                    pending().await
                } => never,
            };
            (answer.is_cancelled(), tool_result(answer))
        });
        if let Ok(ended) = timeout(patience, &mut answering).await {
            return ended.map(|(_, result)| result.into()).map_err(internal);
        }
        let abandoned = stop.drop_guard();
        let options = TaskOptions::new().with_ttl_ms(budget.map(|budget| DEFAULT_TASK_TTL_MS.max(u64::try_from(budget).unwrap_or(u64::MAX))));
        let created = tasks.spawn(options, move |context| {
            drop(task.set(context));
            Box::pin(async move {
                let (is_cancelled, result) = answering.await.map_err(|error| TaskExit::Error(internal(error)))?;
                drop(abandoned.disarm());
                if is_cancelled { Err(TaskExit::Cancelled) } else { Ok(result) }
            })
        });
        Ok(CallToolResponse::Task(CreateTaskResult::new(created)))
    }
}

pub(crate) fn tool_result(answer: Invocation) -> CallToolResult {
    let form = if answer.is_successful() { CallToolResult::structured } else { CallToolResult::structured_error };
    form(json!(answer.into_result()))
}

pub(crate) const fn capture() -> Capture {
    const ESCAPED: usize = r"\u0000".len() + r"\\u0000".len();
    const LIMIT: NonZero<usize> = NonZero::new(DEFAULT_MAX_LINE_LENGTH / (4 * ESCAPED).next_power_of_two()).unwrap();
    Capture::new(LIMIT)
}

fn status(event: &Progress) -> String {
    match event {
        Progress::RunEvent { id, environment, event: recorded } => format!("run {id} in {environment}, event {}: {event}", recorded.sequence),
        _ => event.to_string(),
    }
}

fn internal(error: impl core::fmt::Display) -> ErrorData { ErrorData::internal_error(error.to_string(), None) }
