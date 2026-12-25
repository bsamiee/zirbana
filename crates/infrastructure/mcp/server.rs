use core::cell::RefCell;
use core::future::ready;
use core::pin::pin;
use std::collections::BTreeMap;
use std::error::Report;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use jiff::Timestamp;
use rmcp::handler::server::common::reject_cursor;
use rmcp::handler::server::tool::{ToolCallContext, ToolRouter};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CancelTaskParams, CreateTaskResult, GetTaskParams, GetTaskResult, Implementation, ListResourcesResult, ListToolsResult, PaginatedRequestParams,
    ProgressNotificationParam, ProgressToken, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, ServerCapabilities, ServerConfig, Tool,
    UpdateTaskParams,
};
use rmcp::service::{Peer, QuitReason, RequestContext, RoleServer, ServerInitializeError, serve_server_with_ct};
use rmcp::task_manager::{DEFAULT_TASK_TTL_MS, TaskExit, TaskManager, TaskOptions};
use rmcp::transport::IntoTransport;
use rmcp::{ErrorData, ServerHandler};
use tokio::sync::oneshot;
use tokio::task::LocalSet;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use zirbana::project::Document;
use zirbana::quantities::Duration;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::requests::defined;
use zirbana_service_manager::supervision::Stop;

use crate::tools::{self, Answer, Call, Failure, Scope, Traits};

// --- [VALUES] --------------------------------------------------------------------------

const SCHEMA: &str = "zirbana://schema";

const DOCUMENT: &str = "zirbana://document";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Server {
    host: Host,
    within: Option<Duration>,
}

#[derive(Clone, derive_more::Debug)]
#[debug("Session")]
pub(crate) struct Session(Rc<State>);

struct State {
    host: Host,
    within: Option<Duration>,
    router: ToolRouter<Session>,
    stopped: CancellationToken,
    children: TaskTracker,
    tasks: TaskManager,
    held: RefCell<BTreeMap<PathBuf, CancellationToken>>,
}

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("could not open the MCP transport")]
    Initialize(#[source] Box<ServerInitializeError>),
    #[error("the MCP transport task ended")]
    Serve(#[from] tokio::task::JoinError),
    #[error("the MCP transport stopped unexpectedly")]
    Stopped,
}

impl Server {
    #[must_use]
    pub const fn new(host: Host, within: Option<Duration>) -> Self { Self { host, within } }

    pub async fn serve<E, A>(self, transport: impl IntoTransport<RoleServer, E, A>, shutdown: impl Future<Output = ()>) -> Result<(), TransportError>
    where E: core::error::Error + Send + Sync + 'static {
        LocalSet::new()
            .run_until(async {
                let session = Session(Rc::new(State {
                    host: self.host,
                    within: self.within,
                    router: tools::router(),
                    stopped: CancellationToken::new(),
                    children: TaskTracker::new(),
                    tasks: TaskManager::new(),
                    held: RefCell::default(),
                }));
                let stopped = &session.0.stopped;
                let listening = async {
                    match serve_server_with_ct(session.clone(), transport, stopped.clone()).await {
                        Ok(service) => match service.waiting().await? {
                            QuitReason::JoinError(error) => Err(error.into()),
                            QuitReason::Cancelled | QuitReason::Closed => Ok(()),
                            _ => Err(TransportError::Stopped),
                        },
                        Err(ServerInitializeError::Cancelled | ServerInitializeError::ConnectionClosed(_)) => Ok(()),
                        Err(error) => Err(TransportError::Initialize(Box::new(error))),
                    }
                };
                let mut listening = pin!(listening);
                let result = tokio::select! {
                    result = &mut listening => result,
                    () = shutdown => {
                        stopped.cancel();
                        listening.await
                    }
                };
                stopped.cancel();
                session.0.children.close();
                session.0.children.wait().await;
                session.0.tasks.shutdown();
                result
            })
            .await
    }

    #[cfg(feature = "stdio")]
    pub async fn serve_stdio(self, shutdown: impl Future<Output = ()>) -> Result<(), TransportError> { self.serve(rmcp::transport::io::stdio_pipes(), shutdown).await }
}

impl Session {
    pub(crate) async fn run<T>(
        &self,
        command: &'static str,
        Scope { directory, within }: Scope,
        token: CancellationToken,
        work: impl AsyncFnOnce(&Run, &Host) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let State { host, within: limit, .. } = self.0.as_ref();
        let started = Timestamp::now();
        let run = Run::new(command, started).with_cancellation(token).within(within).within(*limit);
        let root = match directory {
            Some(path) => run.bounded(async || fs_err::tokio::canonicalize(host.root.join(path)).await.map_err(DeploymentError::from)).await?,
            None => host.root.clone(),
        };
        let host = Host { root, started, ..host.clone() };
        work(&run, &host).await
    }

    async fn answered(self, Traits { command, is_held, .. }: Traits, Call { scope, work }: Call, stop: CancellationToken) -> Answer {
        let (session, token, directory) = (self.clone(), stop.clone(), scope.directory.clone());
        let (sender, first) = oneshot::channel();
        let running = self.0.children.spawn_local(async move {
            let ended = Box::pin(session.run(command, scope, token, async move |run, host| work(run, host, sender).await)).await;
            is_held.then_some(&ended).and_then(|ended| ended.as_ref().err()).into_iter().for_each(|failure| tracing::warn!(command, error = %Report::new(failure), "ended"));
            ended
        });
        let answer = match first.await {
            Ok(answer) => answer,
            Err(_) => match running.await {
                Ok(Err(error)) => Answer::failed(&error, None),
                Ok(Ok(())) => Answer::failed(&DeploymentError::Reported(format!("{command} gave no answer")), None),
                Err(panicked) => Answer::failed(&DeploymentError::Reported(panicked.to_string()), None),
            },
        };
        if is_held && matches!(answer, Answer::Complete(_)) {
            let former = self.0.held.borrow_mut().insert(self.0.host.root.join(directory.as_deref().unwrap_or_else(|| Path::new(""))), stop);
            former.into_iter().for_each(|former| former.cancel());
        }
        answer.in_directory(directory.as_deref())
    }

    pub(crate) async fn call(&self, context: RequestContext<RoleServer>, traits: Traits, call: Result<Call, ErrorData>) -> Result<CallToolResponse, ErrorData> {
        let call = call?;
        let stop = self.0.stopped.child_token();
        let limit = call.scope.within.into_iter().chain(self.0.within).min();
        let work = self.clone().answered(traits, call, stop.clone());
        if traits.is_background && context.client_capabilities().is_some_and(|client| client.supports_tasks()) {
            let retained = limit.map(|limit| {
                let budget = core::time::Duration::from(limit).saturating_add(<Stop>::GRACE);
                DEFAULT_TASK_TTL_MS.max(u64::try_from(budget.as_millis()).unwrap_or(u64::MAX))
            });
            let options = TaskOptions::new().with_ttl_ms(retained).with_status_message("Running");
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
        } else {
            let cancelled = context.ct.clone();
            let answer = self.0.children.spawn_local(async move { observed(work, stop, context, cancelled.cancelled()).await }).await.map_err(internal)?;
            Ok(answer.into_result().into())
        }
    }

    fn resources(request: Option<&PaginatedRequestParams>) -> impl Future<Output = Result<ListResourcesResult, ErrorData>> + use<> {
        ready(reject_cursor(request).map(|()| {
            ListResourcesResult::with_all_items(vec![Resource::new(SCHEMA, "schema").with_mime_type("application/schema+json"), Resource::new(DOCUMENT, "document").with_mime_type("application/json")])
        }))
    }

    async fn resource(&self, request: ReadResourceRequestParams, context: RequestContext<RoleServer>) -> Result<ReadResourceResponse, ErrorData> {
        let uri = request.uri;
        let (text, mime_type) = match uri.as_str() {
            SCHEMA => (serde_json::to_string(&Document::schema()).map_err(internal)?, "application/schema+json"),
            DOCUMENT => {
                let read = self.run("read document", Scope::default(), context.ct, async |run, host| defined(run, host, async |_, definition| Ok(definition.bytes().to_vec())).await);
                (String::from_utf8(read.await.map_err(|error| Failure::new(&error, None).into_error_data())?).map_err(internal)?, "application/json")
            }
            _ => return Err(ErrorData::resource_not_found(uri, None)),
        };
        Ok(ReadResourceResult::new(vec![ResourceContents::text(text, uri).with_mime_type(mime_type)]).into())
    }
}

impl ServerHandler for Session {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().enable_resources().enable_tasks().build())
            .with_server_info(Implementation::new("zirbana", env!("CARGO_PKG_VERSION")))
            .with_instructions("Operate a backend from its definition. Use directory to select a project by path. Set within to bound a background task. The up tool answers once the apps run, and they stay until this server ends. Call it again after a change.")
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

    async fn read_resource(&self, request: ReadResourceRequestParams, context: RequestContext<RoleServer>) -> Result<ReadResourceResponse, ErrorData> { self.resource(request, context).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn internal(error: impl core::fmt::Display) -> ErrorData { ErrorData::internal_error(error.to_string(), None) }

async fn observed(work: impl Future<Output = Answer>, stop: CancellationToken, context: RequestContext<RoleServer>, cancelled: impl Future<Output = ()>) -> Answer {
    let token = context.meta.get_progress_token();
    let mut operation = pin!(async {
        stop.run_until_cancelled(notify(&context.peer, token.clone(), 0.0, "Started")).await.unwrap_or_default();
        let answer = work.await;
        stop.run_until_cancelled(notify(&context.peer, token, 1.0, "Finished")).await.unwrap_or_default();
        answer
    });
    tokio::select! {
        answer = &mut operation => answer,
        () = cancelled => {
            stop.cancel();
            operation.await
        }
    }
}

async fn notify(peer: &Peer<RoleServer>, token: Option<ProgressToken>, progress: f64, message: &str) {
    if let Some(token) = token {
        drop(peer.notify_progress(ProgressNotificationParam::new(token, progress).with_total(1.0).with_message(message)).await);
    }
}
