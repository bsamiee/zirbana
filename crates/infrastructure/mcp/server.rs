use core::future::ready;
use core::pin::pin;
use std::rc::Rc;

use jiff::Timestamp;
use rmcp::handler::server::common::reject_cursor;
use rmcp::handler::server::tool::{ToolCallContext, ToolRouter};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CancelTaskParams, CompleteRequestParams, CompleteResult, CreateTaskResult, GetTaskParams, GetTaskResult, Implementation, ListResourceTemplatesResult,
    ListResourcesResult, ListToolsResult, PaginatedRequestParams, ProgressNotificationParam, ProgressToken, ReadResourceRequestParams, ReadResourceResponse, ServerCapabilities, ServerConfig, Tool,
    UpdateTaskParams,
};
use rmcp::service::{Peer, RequestContext, RoleServer};
use rmcp::task_manager::{DEFAULT_TASK_TTL_MS, TaskExit, TaskManager, TaskOptions};
use rmcp::{ErrorData, ServerHandler};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use zirbana::app::process::Stop;
use zirbana::quantities::Duration;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::{Host, Run};

use crate::tools::{self, Answer, Scope};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, derive_more::Debug)]
#[debug("Server")]
pub struct Server(Rc<State>);

struct State {
    host: Host,
    within: Option<Duration>,
    router: ToolRouter<Server>,
    stopped: CancellationToken,
    children: TaskTracker,
    tasks: TaskManager,
}

impl Server {
    #[must_use]
    pub fn new(host: Host, within: Option<Duration>) -> Self {
        Self(Rc::new(State { host, within, router: tools::router(), stopped: CancellationToken::new(), children: TaskTracker::new(), tasks: TaskManager::new() }))
    }

    pub(crate) fn stopped(&self) -> CancellationToken { self.0.stopped.clone() }

    pub(crate) async fn close(&self) {
        self.0.stopped.cancel();
        self.0.children.close();
        self.0.children.wait().await;
        self.0.tasks.shutdown();
    }

    pub(crate) async fn run<T>(
        &self,
        command: &'static str,
        Scope { directory, within }: Scope,
        token: CancellationToken,
        work: impl AsyncFnOnce(&mut Run, &Host) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let State { host, within: limit, .. } = self.0.as_ref();
        let root = directory.map_or_else(|| Ok(host.root.clone()), |path| fs_err::canonicalize(host.root.join(path)))?;
        let host = Host { root, started: Timestamp::now(), ..host.clone() };
        let mut run = Run::new(command, host.started).with_cancellation(token);
        run.bound(within.into_iter().chain(*limit).min());
        work(&mut run, &host).await
    }

    pub(crate) async fn call(
        &self,
        context: RequestContext<RoleServer>,
        (command, background): (&'static str, bool),
        scope: Scope,
        work: impl AsyncFnOnce(&mut Run, &Host) -> Result<Answer, DeploymentError> + 'static,
    ) -> Result<CallToolResponse, ErrorData> {
        let stop = self.0.stopped.child_token();
        let limit = scope.within.into_iter().chain(self.0.within).min();
        let work = {
            let (server, token) = (self.clone(), stop.clone());
            async move { Box::pin(server.run(command, scope, token, work)).await.unwrap_or_else(|error| Answer::failed(&error, None)) }
        };
        match limit.filter(|_| background && context.client_capabilities().is_some_and(|client| client.supports_tasks())) {
            Some(limit) => {
                let budget = core::time::Duration::from(limit).saturating_add(Stop::within().into());
                let ttl = DEFAULT_TASK_TTL_MS.max(u64::try_from(budget.as_millis()).unwrap_or(u64::MAX));
                let options = TaskOptions::new().with_ttl_ms(ttl).with_status_message("Running");
                let task = self.0.tasks.spawn(options, move |task| {
                    let cancel = stop.clone().drop_guard();
                    let worker = task.clone();
                    let operation = self.0.children.spawn_local(async move { observed(work, stop, context, worker.cancelled()).await });
                    Box::pin(async move {
                        let answer = operation.await.map_err(|error| TaskExit::Error(internal(error)))?;
                        drop(cancel.disarm());
                        answer.finish(&task)
                    })
                });
                Ok(CallToolResponse::Task(CreateTaskResult::new(task)))
            }
            None => {
                let cancelled = context.ct.clone();
                let answer = self.0.children.spawn_local(async move { observed(work, stop, context, cancelled.cancelled()).await }).await.map_err(internal)?;
                Ok(answer.result.into())
            }
        }
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().enable_resources().enable_completions().enable_tasks().build())
            .with_server_info(Implementation::new("zirbana", env!("CARGO_PKG_VERSION")))
            .with_instructions("Operate a backend from its definition. Use directory to select a project relative to the server root. Set within to bound a background task.")
    }

    fn get_tool(&self, name: &str) -> Option<Tool> { self.0.router.get(name).cloned() }

    fn list_tools(&self, request: Option<PaginatedRequestParams>, _: RequestContext<RoleServer>) -> impl Future<Output = Result<ListToolsResult, ErrorData>> {
        ready(reject_cursor(request.as_ref()).map(|()| ListToolsResult::with_all_items(self.0.router.list_all())))
    }

    async fn call_tool(&self, request: CallToolRequestParams, context: RequestContext<RoleServer>) -> Result<CallToolResponse, ErrorData> {
        self.0.router.call(ToolCallContext::new(self, request, context)).await
    }

    fn get_task(&self, request: GetTaskParams, _: RequestContext<RoleServer>) -> impl Future<Output = Result<GetTaskResult, ErrorData>> {
        ready(self.0.tasks.get_task(&request.task_id).map(GetTaskResult::new))
    }

    fn update_task(&self, request: UpdateTaskParams, _: RequestContext<RoleServer>) -> impl Future<Output = Result<(), ErrorData>> {
        ready(self.0.tasks.update_task(&request.task_id, request.input_responses))
    }

    fn cancel_task(&self, request: CancelTaskParams, _: RequestContext<RoleServer>) -> impl Future<Output = Result<(), ErrorData>> { ready(self.0.tasks.cancel_task(&request.task_id)) }

    fn list_resources(&self, request: Option<PaginatedRequestParams>, _: RequestContext<RoleServer>) -> impl Future<Output = Result<ListResourcesResult, ErrorData>> {
        Self::resources(request.as_ref())
    }

    fn list_resource_templates(&self, request: Option<PaginatedRequestParams>, _: RequestContext<RoleServer>) -> impl Future<Output = Result<ListResourceTemplatesResult, ErrorData>> {
        Self::resource_templates(request.as_ref())
    }

    async fn complete(&self, request: CompleteRequestParams, context: RequestContext<RoleServer>) -> Result<CompleteResult, ErrorData> { self.complete_environment(request, context).await }

    async fn read_resource(&self, request: ReadResourceRequestParams, context: RequestContext<RoleServer>) -> Result<ReadResourceResponse, ErrorData> { self.resource(request, context).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn internal(error: impl core::fmt::Display) -> ErrorData { ErrorData::internal_error(error.to_string(), None) }

async fn observed(work: impl Future<Output = Answer>, stop: CancellationToken, context: RequestContext<RoleServer>, cancelled: impl Future<Output = ()>) -> Answer {
    let token = context.meta.get_progress_token();
    notify(&context.peer, token.clone(), 0.0, "Started").await;
    let mut operation = pin!(work);
    let answer = tokio::select! {
        answer = &mut operation => answer,
        () = cancelled => {
            stop.cancel();
            operation.await
        }
    };
    if !answer.cancelled {
        notify(&context.peer, token, 1.0, "Finished").await;
    }
    answer
}

async fn notify(peer: &Peer<RoleServer>, token: Option<ProgressToken>, progress: f64, message: &str) {
    if let Some(token) = token {
        drop(peer.notify_progress(ProgressNotificationParam::new(token, progress).with_total(1.0).with_message(message)).await);
    }
}
