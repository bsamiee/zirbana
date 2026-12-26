use core::cell::{OnceCell, RefCell};
use core::{future::ready, pin::pin};
use std::{collections::BTreeMap, error::Report, path::PathBuf, rc::Rc};

use futures::future::{LocalBoxFuture, OptionFuture};
use jiff::Timestamp;
use rmcp::handler::server::common::reject_cursor;
use rmcp::handler::server::tool::{ToolCallContext, ToolRouter};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, CreateTaskResult, GetTaskParams, GetTaskResult, Implementation, JsonObject, ListResourcesResult, ListToolsResult,
    PaginatedRequestParams, ProgressNotificationParam, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, ServerCapabilities, ServerConfig,
};
use rmcp::service::{QuitReason, RequestContext, RoleServer, ServerInitializeError, serve_server_with_ct};
use rmcp::task_manager::{DEFAULT_TASK_TTL_MS, TaskContext, TaskExit, TaskManager, TaskOptions};
use rmcp::{ErrorData, ServerHandler, transport::IntoTransport};
use serde::de::IgnoredAny;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::LocalSet;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use zirbana::{project::Document, quantities::Duration};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::requests::{self, Reply, Request, defined};
use zirbana_service_manager::supervision::Stop;

use crate::results::{Failure, ToolOutcome};
use crate::tools::{self, Scope};

// --- [VALUES] --------------------------------------------------------------------------

const SCHEMA: &str = "zirbana://schema";

const DOCUMENT: &str = "zirbana://document";

const SESSIONS: &str = "zirbana://sessions";

const INSTRUCTIONS: &str = "Operate a backend from its definition. `directory` selects a project by path. \
    `plan`, `rollback`, `repeat` and `destroy` change nothing deployed: save their plan with `out` and pass that file to `apply` as `plan`. \
    `up` answers once the apps run, also when a terminal already runs them, follows your edits, and `down` ends what it holds. \
    zirbana://sessions holds the ports of each session `up` holds, with the `failures` of the last edit and the `earlier` processes that still serve, \
    or the failure that ended it. Call `up` again to restore one. \
    A failure names its class, the call to make next and what finished before it.";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Server {
    host: Host,
    within: Option<Duration>,
}

#[derive(Clone)]
pub(crate) struct Connection(Rc<ConnectionState>);

struct ConnectionState {
    host: Host,
    within: Option<Duration>,
    router: ToolRouter<Connection>,
    stopped: CancellationToken,
    children: TaskTracker,
    tasks: TaskManager,
    sessions: RefCell<BTreeMap<PathBuf, Rc<DevelopmentSession>>>,
}

struct DevelopmentSession {
    stop: CancellationToken,
    response: RefCell<Value>,
    failure: OnceCell<Failure>,
}

pub(crate) struct Call {
    scope: Scope,
    stop: CancellationToken,
    progress: Option<mpsc::UnboundedSender<String>>,
}

struct SessionReply {
    session: Rc<DevelopmentSession>,
    started: Option<oneshot::Sender<()>>,
}

impl Reply for SessionReply {
    fn send(&mut self, value: &dyn requests::Answer) -> Result<(), DeploymentError> {
        self.session.response.replace(serde_json::to_value(value)?);
        self.started.take().into_iter().for_each(|started| _ = started.send(()));
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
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
                let connection = Connection(Rc::new(ConnectionState {
                    host: self.host,
                    within: self.within,
                    router: tools::router(),
                    stopped: CancellationToken::new(),
                    children: TaskTracker::new(),
                    tasks: TaskManager::new(),
                    sessions: RefCell::default(),
                }));
                let stopped = &connection.0.stopped;
                let listening = async {
                    match serve_server_with_ct(connection.clone(), transport, stopped.clone()).await {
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
                connection.0.children.close();
                connection.0.children.wait().await;
                connection.0.tasks.shutdown();
                result
            })
            .await
    }

    #[cfg(feature = "stdio")]
    pub async fn serve_stdio(self, shutdown: impl Future<Output = ()>) -> Result<(), TransportError> { self.serve(rmcp::transport::io::stdio_pipes(), shutdown).await }
}

impl Connection {
    pub(crate) async fn prepare_run(&self, command: &'static str, Call { scope: Scope { directory, within }, stop, progress }: Call) -> Result<(Run, Host), DeploymentError> {
        let ConnectionState { host, within: limit, .. } = self.0.as_ref();
        let started = Timestamp::now();
        let run = Run::new(command, started).with_cancellation(stop).within(within).within(*limit);
        let run = match progress {
            Some(progress) => run.with_progress(progress),
            None => run,
        };
        let folder = host.root.join(directory.unwrap_or_default());
        let root = run.bounded(async || fs_err::tokio::canonicalize(folder).await.map_err(DeploymentError::from)).await?;
        Ok((run, Host { root, started, ..host.clone() }))
    }

    pub(crate) async fn call(
        &self,
        context: RequestContext<RoleServer>,
        read_only: Option<bool>,
        scope: Scope,
        work: Box<dyn FnOnce(Self, Call) -> LocalBoxFuture<'static, ToolOutcome>>,
    ) -> Result<CallToolResponse, ErrorData> {
        let ConnectionState { within, stopped, children, tasks, .. } = self.0.as_ref();
        let (progress, messages) = mpsc::unbounded_channel();
        let (stop, directory, limit) = (stopped.child_token(), scope.directory.clone(), scope.within.into_iter().chain(*within).min());
        let work = work(self.clone(), Call { scope, stop: stop.clone(), progress: Some(progress) });
        match (read_only, context.client_capabilities().is_some_and(|client| client.supports_tasks())) {
            (None | Some(false), true) => {
                let ttl_ms = limit.map(|limit| {
                    let budget = core::time::Duration::from(limit).saturating_add(<Stop>::GRACE);
                    DEFAULT_TASK_TTL_MS.max(u64::try_from(budget.as_millis()).unwrap_or(u64::MAX))
                });
                let task = tasks.spawn(TaskOptions::new().with_ttl_ms(ttl_ms), move |task| {
                    let abandoned = stop.clone().drop_guard();
                    let operation = children.spawn_local(async move {
                        let answer = with_progress(work, stop, messages, context, Some(task)).await;
                        (!answer.is_cancelled_without_result()).then(|| answer.into_result(directory.as_deref())).ok_or(TaskExit::Cancelled)
                    });
                    Box::pin(async move {
                        let ended = operation.await;
                        drop(abandoned.disarm());
                        ended.map_err(|error| TaskExit::Error(internal(error)))?
                    })
                });
                Ok(CallToolResponse::Task(CreateTaskResult::new(task)))
            }
            _ => {
                let answer = children.spawn_local(with_progress(work, stop, messages, context, None)).await.map_err(internal)?;
                Ok(answer.into_result(directory.as_deref()).into())
            }
        }
    }

    async fn document(&self, call: Call) -> Result<Vec<u8>, DeploymentError> {
        let (run, host) = self.prepare_run("read document", call).await?;
        defined(&run, &host, async |_, definition| Ok(definition.bytes().to_vec())).await
    }

    pub(crate) async fn start_session<R: Request>(self, call: Call, request: R) -> ToolOutcome {
        let (stop, directory) = (call.stop.clone(), call.scope.directory.clone());
        let ConnectionState { children, sessions, .. } = self.0.as_ref();
        let startup = async {
            let (run, host) = self.prepare_run(R::NAME, call).await?;
            let root = host.root.clone();
            let session = Rc::new(DevelopmentSession { stop, response: RefCell::default(), failure: OnceCell::new() });
            let (started, first) = oneshot::channel();
            let mut reply = SessionReply { session: Rc::clone(&session), started: Some(started) };
            let running = children.spawn_local(async move {
                request.answer(&run, &host, &mut reply).await.inspect_err(|error| {
                    tracing::warn!(command = R::NAME, error = %Report::new(error), "session ended");
                    drop(reply.session.failure.set(Failure::new(error, None, directory.as_deref())));
                })
            });
            match first.await {
                Ok(()) => {
                    let response = session.response.borrow().clone();
                    sessions.borrow_mut().insert(root, session).into_iter().for_each(|previous| previous.stop.cancel());
                    Ok(response)
                }
                Err(_) => running.await.map_err(|error| DeploymentError::Reported(error.to_string()))?.map(|()| json!({})),
            }
        };
        startup.await.map_or_else(|error| ToolOutcome::Failed { error, partial: None }, |value| ToolOutcome::Complete(CallToolResult::structured(value)))
    }

    pub(crate) async fn stop_session(self, Call { scope, .. }: Call, _: IgnoredAny) -> ToolOutcome {
        let directory = self.0.host.root.join(scope.directory.unwrap_or_default());
        let root = fs_err::tokio::canonicalize(&directory).await.unwrap_or(directory);
        let removed = self.0.sessions.borrow_mut().remove(&root).inspect(|session| session.stop.cancel());
        ToolOutcome::Complete(CallToolResult::structured(json!({ "ended": removed.is_some() })))
    }

    fn session_status(&self) -> JsonObject {
        self.0
            .sessions
            .borrow()
            .iter()
            .filter(|(_, session)| !session.stop.is_cancelled())
            .map(|(root, session)| {
                let status = session.failure.get().map_or_else(|| json!({ "running": &*session.response.borrow() }), |failure| json!({ "lost": failure }));
                (root.display().to_string(), status)
            })
            .collect()
    }
}

impl ServerHandler for Connection {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().enable_resources().enable_tasks().build())
            .with_server_info(Implementation::new("zirbana", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }

    fn list_tools(&self, request: Option<PaginatedRequestParams>, _: RequestContext<RoleServer>) -> impl Future<Output = Result<ListToolsResult, ErrorData>> {
        ready(reject_cursor(request.as_ref()).map(|()| ListToolsResult::with_all_items(self.0.router.list_all())))
    }

    async fn call_tool(&self, request: CallToolRequestParams, context: RequestContext<RoleServer>) -> Result<CallToolResponse, ErrorData> {
        self.0.router.call(ToolCallContext::new(self, request, context)).await
    }

    fn get_task(&self, request: GetTaskParams, _: RequestContext<RoleServer>) -> impl Future<Output = Result<GetTaskResult, ErrorData>> {
        ready(self.0.tasks.get_task(&request.task_id).map(GetTaskResult::new))
    }

    fn cancel_task(&self, request: CancelTaskParams, _: RequestContext<RoleServer>) -> impl Future<Output = Result<(), ErrorData>> { ready(self.0.tasks.cancel_task(&request.task_id)) }

    fn list_resources(&self, request: Option<PaginatedRequestParams>, _: RequestContext<RoleServer>) -> impl Future<Output = Result<ListResourcesResult, ErrorData>> {
        ready(reject_cursor(request.as_ref()).map(|()| {
            ListResourcesResult::with_all_items(vec![
                Resource::new(SCHEMA, "schema").with_mime_type("application/schema+json").with_description("JSON Schema of a definition"),
                Resource::new(DOCUMENT, "document").with_mime_type("application/json").with_description("The evaluated definition of the server's project"),
                Resource::new(SESSIONS, "sessions")
                    .with_mime_type("application/json")
                    .with_description("Each directory `up` holds, with its ports, endpoints and what its last edit failed on, or the failure that ended its session"),
            ])
        }))
    }

    async fn read_resource(&self, ReadResourceRequestParams { uri, .. }: ReadResourceRequestParams, context: RequestContext<RoleServer>) -> Result<ReadResourceResponse, ErrorData> {
        let (text, mime_type) = match uri.as_str() {
            SCHEMA => (json!(Document::schema()).to_string(), "application/schema+json"),
            DOCUMENT => {
                let read = self.document(Call { scope: Scope::default(), stop: context.ct, progress: None }).await;
                (String::from_utf8(read.map_err(|error| Failure::new(&error, None, None).into_error_data())?).map_err(internal)?, "application/json")
            }
            SESSIONS => (json!(self.session_status()).to_string(), "application/json"),
            _ => return Err(ErrorData::resource_not_found(uri, None)),
        };
        Ok(ReadResourceResult::new(vec![ResourceContents::text(text, uri).with_mime_type(mime_type)]).into())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn internal(error: impl core::fmt::Display) -> ErrorData { ErrorData::internal_error(error.to_string(), None) }

async fn with_progress(
    mut work: LocalBoxFuture<'static, ToolOutcome>,
    stop: CancellationToken,
    mut messages: mpsc::UnboundedReceiver<String>,
    context: RequestContext<RoleServer>,
    task: Option<TaskContext>,
) -> ToolOutcome {
    let token = context.meta.get_progress_token();
    let cancelled = async {
        match &task {
            Some(task) => task.cancelled().await,
            None => context.ct.cancelled().await,
        }
    };
    let notify = async {
        for step in 1_u32.. {
            let message = messages.recv().await?;
            task.iter().for_each(|task| task.set_status_message(&message));
            let notice = token.clone().map(|token| context.peer.notify_progress(ProgressNotificationParam::new(token, step.into()).with_message(message)));
            drop(OptionFuture::from(notice).await);
        }
        None::<ToolOutcome>
    };
    tokio::select! {
        biased;
        () = cancelled => {
            stop.cancel();
            work.await
        }
        Some(answer) = notify => answer,
        answer = &mut work => answer,
    }
}
