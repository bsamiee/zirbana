use core::cell::OnceCell;
use core::{num::NonZero, pin::pin, time::Duration};
use std::path::Path;
use std::rc::Rc;

use futures::FutureExt;
use futures::future::LocalBoxFuture;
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
use zirbana_deployment::host::{DefinitionSource, Host, Run};
use zirbana_deployment::requests::{Invocation, Operation, OperationResult, Place, Project, invoke};
use zirbana_deployment::{DeploymentError, Failure};
use zirbana_service_manager::supervision::Stop;
use zirbana_terminal::capture::Capture;

use crate::server::{Connection, ConnectionState};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Call {
    pub(crate) place: Place,
    pub(crate) stop: CancellationToken,
    pub(crate) follower: Option<Follower>,
}

pub(crate) struct Follower {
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
    // --- [OPERATIONS]

    pub(crate) async fn prepare(
        &self,
        command: &'static str,
        project: Project,
        Call { place: Place { directory, timeout, definition }, stop, follower }: Call,
    ) -> Result<(Run, Host), DeploymentError> {
        let ConnectionState { host, within: limit, .. } = self.0.as_ref();
        let started = Timestamp::now();
        let folder = directory.as_ref().map_or_else(|| host.root.clone(), |path| host.root.join(path));
        let run = Run::new(command, started).with_cancellation(stop).with_directory(directory).within(timeout).within(*limit);
        let run = match follower {
            Some(follower) => run.with_progress(move |event| follower.send(event)),
            None => run,
        };
        let definition = match definition {
            Some(document) => DefinitionSource::Document(serde_json::to_vec(&document)?.into()),
            None => host.definition.clone(),
        };
        let root = run.bounded(async || project.resolve(&folder, &definition).await).await?;
        Ok((run, Host { root, definition, started, ..host.clone() }))
    }

    pub(crate) async fn perform<O: Operation>(self, operation: O, call: Call) -> Result<CallToolResult, Box<Failure<Value>>> {
        let directory = call.place.directory.clone();
        let refused = |error: &DeploymentError, partial| failure(error, partial, directory.as_deref());
        let (run, host) = self.prepare(O::NAME, operation.project(), call).await.map_err(|error| refused(&error, None))?;
        let Invocation { result, is_successful } = invoke(operation, &run, &host, capture).await.map_err(|(error, partial)| refused(&error, partial))?;
        let answer = if is_successful { CallToolResult::structured } else { CallToolResult::structured_error };
        Ok(answer(json!(OperationResult::Completed { result })))
    }

    // --- [ANSWERS]

    pub(crate) async fn call(
        &self,
        context: RequestContext<RoleServer>,
        place: Place,
        work: impl FnOnce(Self, Call) -> LocalBoxFuture<'static, Result<CallToolResult, Box<Failure<Value>>>>,
    ) -> Result<CallToolResponse, ErrorData> {
        let ConnectionState { within, stopped, children, tasks, .. } = self.0.as_ref();
        let limit = place.timeout.into_iter().chain(*within).min();
        let options = context.client_capabilities().filter(ClientCapabilities::supports_tasks).map(|_| {
            let budget = limit.map(|limit| Duration::from(limit).saturating_add(<Stop>::GRACE).as_millis());
            TaskOptions::new().with_ttl_ms(budget.map(|budget| DEFAULT_TASK_TTL_MS.max(u64::try_from(budget).unwrap_or(u64::MAX))))
        });
        let (stop, lagged, task) = (stopped.child_token(), CancellationToken::new(), Rc::new(OnceCell::new()));
        let (sender, events) = mpsc::channel(1024);
        let is_followed = options.is_some() || context.meta.get_progress_token().is_some();
        let follower = is_followed.then(|| Follower { events: sender.downgrade(), lagged: lagged.clone() });
        let working = work(self.clone(), Call { place, stop: stop.clone(), follower }).inspect(move |_| drop(sender));
        let cancelled = context.ct.clone();
        let mut answering = children.spawn_local(answered(working, context, Rc::clone(&task), events, stop.clone(), lagged));
        let finished = |ended: Result<(Result<CallToolResult, Box<Failure<Value>>>, Option<MetaObject>), JoinError>| {
            ended.map(|(answer, meta)| answer.unwrap_or_else(failed).with_meta(meta).into()).map_err(internal)
        };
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
                match answer {
                    Err(failure) if matches!(failure.as_ref(), Failure { cancelled: true, run: None, partial: None, .. }) => Err(TaskExit::Cancelled),
                    answer => Ok(answer.unwrap_or_else(failed).with_meta(meta)),
                }
            })
        });
        Ok(CallToolResponse::Task(CreateTaskResult::new(created)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ANSWERS]

pub(crate) fn failure(error: &DeploymentError, partial: Option<Value>, directory: Option<&Path>) -> Box<Failure<Value>> { Box::new(Failure::from_error(error, partial).in_directory(directory)) }

pub(crate) fn failed(failure: Box<Failure<Value>>) -> CallToolResult { CallToolResult::structured_error(json!(OperationResult::Failed { failure })) }

pub(crate) fn internal(error: impl core::fmt::Display) -> ErrorData { ErrorData::internal_error(error.to_string(), None) }

async fn answered(
    work: impl Future<Output = Result<CallToolResult, Box<Failure<Value>>>>,
    context: RequestContext<RoleServer>,
    task: Rc<OnceCell<TaskContext>>,
    events: mpsc::Receiver<Progress>,
    stop: CancellationToken,
    lagged: CancellationToken,
) -> (Result<CallToolResult, Box<Failure<Value>>>, Option<MetaObject>) {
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

const fn capture() -> Capture {
    const ESCAPED: usize = r"\u0000".len() + r"\\u0000".len();
    const LIMIT: NonZero<usize> = NonZero::new(DEFAULT_MAX_LINE_LENGTH / (4 * ESCAPED).next_power_of_two()).unwrap();
    Capture::new(LIMIT)
}
