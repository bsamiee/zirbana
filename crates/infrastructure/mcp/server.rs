use core::cell::{OnceCell, RefCell};
use core::future::ready;
use core::pin::pin;
use std::collections::BTreeMap;
use std::error::Report;
use std::path::PathBuf;
use std::rc::Rc;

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
use rmcp::transport::IntoTransport;
use rmcp::{ErrorData, ServerHandler};
use serde::de::IgnoredAny;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::LocalSet;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use zirbana::project::Document;
use zirbana::quantities::Duration;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::requests::{self, Reply, Request, defined};
use zirbana_service_manager::supervision::Stop;

use crate::tools::{self, Answer, Failure, Scope};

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
    held: RefCell<BTreeMap<PathBuf, Held>>,
}

struct Held {
    stop: CancellationToken,
    value: Rc<RefCell<Value>>,
    lost: Rc<OnceCell<Failure>>,
}

pub(crate) struct Call {
    scope: Scope,
    stop: CancellationToken,
    progress: mpsc::UnboundedSender<String>,
}

struct Latest {
    value: Rc<RefCell<Value>>,
    first: Option<oneshot::Sender<()>>,
}

impl Reply for Latest {
    fn send(&mut self, value: &dyn requests::Answer) -> Result<(), DeploymentError> {
        self.value.replace(serde_json::to_value(value)?);
        self.first.take().into_iter().for_each(|first| _ = first.send(()));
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
    pub(crate) async fn open(&self, command: &'static str, Call { scope: Scope { directory, within }, stop, progress }: Call) -> Result<(Run, Host), DeploymentError> {
        let State { host, within: limit, .. } = self.0.as_ref();
        let started = Timestamp::now();
        let run = Run::new(command, started).with_cancellation(stop).with_progress(progress).within(within).within(*limit);
        let folder = host.root.join(directory.unwrap_or_default());
        let root = run.bounded(async || fs_err::tokio::canonicalize(folder).await.map_err(DeploymentError::from)).await?;
        Ok((run, Host { root, started, ..host.clone() }))
    }

    pub(crate) async fn call(
        &self,
        context: RequestContext<RoleServer>,
        is_read: bool,
        scope: Scope,
        work: Box<dyn FnOnce(Self, Call) -> LocalBoxFuture<'static, Answer>>,
    ) -> Result<CallToolResponse, ErrorData> {
        let State { within, stopped, children, tasks, .. } = self.0.as_ref();
        let (progress, steps) = mpsc::unbounded_channel();
        let (stop, directory, limit) = (stopped.child_token(), scope.directory.clone(), scope.within.into_iter().chain(*within).min());
        let work = work(self.clone(), Call { scope, stop: stop.clone(), progress });
        if !is_read && context.client_capabilities().is_some_and(|client| client.supports_tasks()) {
            let retained = limit.map(|limit| {
                let budget = core::time::Duration::from(limit).saturating_add(<Stop>::GRACE);
                DEFAULT_TASK_TTL_MS.max(u64::try_from(budget.as_millis()).unwrap_or(u64::MAX))
            });
            let task = tasks.spawn(TaskOptions::new().with_ttl_ms(retained), move |task| {
                let abandoned = stop.clone().drop_guard();
                let operation = children.spawn_local(async move {
                    let answer = observed(work, stop, steps, context, Some(task)).await;
                    if answer.is_withdrawn() { Err(TaskExit::Cancelled) } else { Ok(answer.into_result(directory.as_deref())) }
                });
                Box::pin(async move {
                    let ended = operation.await;
                    drop(abandoned.disarm());
                    ended.map_err(|error| TaskExit::Error(internal(error)))?
                })
            });
            Ok(CallToolResponse::Task(CreateTaskResult::new(task)))
        } else {
            let answer = children.spawn_local(observed(work, stop, steps, context, None)).await.map_err(internal)?;
            Ok(answer.into_result(directory.as_deref()).into())
        }
    }

    async fn document(&self, call: Call) -> Result<Vec<u8>, DeploymentError> {
        let (run, host) = self.open("read document", call).await?;
        defined(&run, &host, async |_, definition| Ok(definition.bytes().to_vec())).await
    }

    fn sessions(&self) -> JsonObject {
        let held = self.0.held.borrow();
        let standing = held.iter().filter(|(_, session)| !session.stop.is_cancelled());
        standing.map(|(root, Held { value, lost, .. })| (root.display().to_string(), lost.get().map_or_else(|| json!({ "running": &*value.borrow() }), |failure| json!({ "lost": failure })))).collect()
    }
}

impl ServerHandler for Session {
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
                let read = self.document(Call { scope: Scope::default(), stop: context.ct, progress: mpsc::unbounded_channel().0 }).await;
                (String::from_utf8(read.map_err(|error| Failure::new(&error, None, None).into_error_data())?).map_err(internal)?, "application/json")
            }
            SESSIONS => (json!(self.sessions()).to_string(), "application/json"),
            _ => return Err(ErrorData::resource_not_found(uri, None)),
        };
        Ok(ReadResourceResult::new(vec![ResourceContents::text(text, uri).with_mime_type(mime_type)]).into())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn internal(error: impl core::fmt::Display) -> ErrorData { ErrorData::internal_error(error.to_string(), None) }

// --- [SESSIONS]

pub(crate) async fn hold<R: Request>(request: R, session: Session, call: Call) -> Answer {
    let (stop, directory) = (call.stop.clone(), call.scope.directory.clone());
    let State { children, held, .. } = session.0.as_ref();
    let started = async {
        let (run, host) = session.open(R::NAME, call).await?;
        let (root, lost, value, (answered, first)) = (host.root.clone(), Rc::<OnceCell<Failure>>::default(), Rc::<RefCell<Value>>::default(), oneshot::channel());
        let (ended, mut latest) = (Rc::clone(&lost), Latest { value: Rc::clone(&value), first: Some(answered) });
        let running = children.spawn_local(async move {
            request.answer(&run, &host, &mut latest).await.inspect_err(|error| {
                tracing::warn!(command = R::NAME, error = %Report::new(error), "ended");
                drop(ended.set(Failure::new(error, None, directory.as_deref())));
            })
        });
        match first.await {
            Ok(()) => {
                let answer = value.borrow().clone();
                let former = held.borrow_mut().insert(root, Held { stop, value, lost });
                former.into_iter().for_each(|former| former.stop.cancel());
                Ok(answer)
            }
            Err(_) => running.await.map_err(|panicked| DeploymentError::Reported(panicked.to_string()))?.map(|()| json!({})),
        }
    };
    started.await.map_or_else(|error| Answer::Failed { error, partial: None }, |value| Answer::Complete(CallToolResult::structured(value)))
}

pub(crate) async fn release(_: IgnoredAny, session: Session, Call { scope, .. }: Call) -> Answer {
    let folder = session.0.host.root.join(scope.directory.unwrap_or_default());
    let root = fs_err::tokio::canonicalize(&folder).await.unwrap_or(folder);
    let released = session.0.held.borrow_mut().remove(&root).inspect(|held| held.stop.cancel());
    Answer::Complete(CallToolResult::structured(json!({ "ended": released.is_some() })))
}

// --- [PROGRESS]

async fn observed(
    mut work: LocalBoxFuture<'static, Answer>,
    stop: CancellationToken,
    mut steps: mpsc::UnboundedReceiver<String>,
    context: RequestContext<RoleServer>,
    task: Option<TaskContext>,
) -> Answer {
    let token = context.meta.get_progress_token();
    let cancelled = async {
        match &task {
            Some(task) => task.cancelled().await,
            None => context.ct.cancelled().await,
        }
    };
    let following = async {
        for step in 1_u32.. {
            let message = steps.recv().await?;
            task.iter().for_each(|task| task.set_status_message(&message));
            let notice = token.clone().map(|token| context.peer.notify_progress(ProgressNotificationParam::new(token, step.into()).with_message(message)));
            drop(OptionFuture::from(notice).await);
        }
        None::<Answer>
    };
    tokio::select! {
        biased;
        () = cancelled => {
            stop.cancel();
            work.await
        }
        Some(answer) = following => answer,
        answer = &mut work => answer,
    }
}
