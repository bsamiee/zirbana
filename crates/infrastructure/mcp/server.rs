use core::cell::RefCell;
use core::{future::ready, pin::pin};
use std::path::{Path, PathBuf};
use std::{collections::BTreeMap, error::Report, rc::Rc};

use futures::future::{LocalBoxFuture, join_all};
use futures::{FutureExt, TryFutureExt};
use jiff::Timestamp;
use rmcp::handler::server::common::reject_cursor;
use rmcp::handler::server::tool::{ToolCallContext, ToolRouter};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CancelTaskParams, CreateTaskResult, GetTaskParams, GetTaskResult, Implementation, JsonObject, ListResourcesResult, ListToolsResult, MetaObject,
    PaginatedRequestParams, ProgressNotificationParam, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, ServerCapabilities, ServerConfig,
};
use rmcp::service::{QuitReason, RequestContext, RoleServer, RxJsonRpcMessage, ServerInitializeError, TxJsonRpcMessage, serve_server_with_ct};
use rmcp::task_manager::{DEFAULT_TASK_TTL_MS, TaskContext, TaskExit, TaskManager, TaskOptions};
use rmcp::transport::{IntoTransport, Transport};
use rmcp::{ErrorData, ServerHandler};
use schemars::JsonSchema;
use serde::{Serialize, de::IgnoredAny};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, LocalSet};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use zirbana::{project::Document, quantities::Duration};
use zirbana_deployment::definition::{Language, Source};
use zirbana_deployment::development::Update;
use zirbana_deployment::host::progress::{Progress, Session};
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::requests::development::Up;
use zirbana_deployment::requests::{Failure, Operation, Project, Reply, Request, ToolCall, defined};
use zirbana_deployment::{Cancel, DeploymentError};
use zirbana_service_manager::supervision::Stop;

use crate::results::{ToolOutcome, failed, failure, resource_failure};
use crate::tools::{self, Scope};

// --- [VALUES] --------------------------------------------------------------------------

const SCHEMA: &str = "zirbana://schema";

const DOCUMENT: &str = "zirbana://document";

const SESSIONS: &str = "zirbana://sessions";

const INSTRUCTIONS: &str = "Operate a backend from its definition. `directory` selects a project by path. \
    `plan`, `rollback`, `repeat` and `destroy` change nothing deployed: save their plan with `out` and pass that file to `apply` as `plan`. \
    `up` answers once the apps run, also when a terminal already runs them, follows your edits, and `down` ends what it holds. \
    Read zirbana://sessions after an edit. Under `running`, `settled` is true once the edit is through and `revision` names it. \
    Each of the `components` has under `current` what runs, with the digest of its `source`, ports and URLs. \
    Its `update` says what it waits for or the failure that keeps the earlier version serving. \
    `failure` is what stopped the whole edit, such as a definition that does not evaluate. `lost` has the failure that ended a session. Call `up` again to restore one. \
    Results include a completion or failure status. Progress notifications carry the change under `zirbana/progress` in `_meta`. \
    Disconnecting requests cancellation of an attached apply. With `detach` or `handoff`, save the receipt's environment and run ID for `run-follow`, `run-resume` or `run-cancel`. \
    A completed `run-follow` reports the run's outcome in `result.status.state`. Disconnecting a follower leaves the worker running. \
    A failure names its class, the call to make next and what finished before it.";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Server {
    host: Host,
    within: Option<Duration>,
}

struct ClientTransport<T> {
    transport: T,
    stopped: CancellationToken,
}

impl<T: Transport<RoleServer>> Transport<RoleServer> for ClientTransport<T> {
    type Error = T::Error;

    fn send(&mut self, item: TxJsonRpcMessage<RoleServer>) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        let stopped = self.stopped.clone();
        self.transport.send(item).inspect_err(move |_| stopped.cancel())
    }

    async fn receive(&mut self) -> Option<RxJsonRpcMessage<RoleServer>> {
        self.transport.receive().await.or_else(|| {
            self.stopped.cancel();
            None
        })
    }

    async fn close(&mut self) -> Result<(), Self::Error> { self.transport.close().await }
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
    sessions: RefCell<BTreeMap<PathBuf, Vec<DevelopmentSession>>>,
}

struct DevelopmentSession {
    stop: CancellationToken,
    status: watch::Receiver<Result<Session, Failure<Value, ToolCall>>>,
    running: JoinHandle<Result<(), DeploymentError>>,
}

impl DevelopmentSession {
    async fn finish(sessions: Vec<Self>) -> Result<(), DeploymentError> {
        let ended = join_all(sessions.into_iter().map(|session| {
            session.stop.cancel();
            session.running
        }))
        .await;
        DeploymentError::all(ended.into_iter().filter_map(|result| result.map_err(|error| DeploymentError::Reported(error.to_string())).flatten().err()))
    }
}

pub(crate) struct Call {
    scope: Scope,
    stop: CancellationToken,
    progress: Option<(mpsc::WeakSender<Progress>, CancellationToken)>,
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct Stopped {
    ended: bool,
}

struct SessionReply(watch::Sender<Result<Session, Failure<Value, ToolCall>>>);

impl Reply<Up> for SessionReply {
    fn send(&mut self, Update { session, .. }: &Update<'_>) -> Result<(), DeploymentError> {
        drop(self.0.send_replace(Ok((*session).clone())));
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
                    let client = ClientTransport { transport: transport.into_transport(), stopped: stopped.clone() };
                    match serve_server_with_ct(connection.clone(), client, stopped.clone()).await {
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
    // --- [CALLS]

    pub(crate) async fn prepare_run(
        &self,
        command: &'static str,
        project: Project,
        Call { scope: Scope { directory, within, definition }, stop, progress }: Call,
    ) -> Result<(Run, Host, Option<PathBuf>), DeploymentError> {
        let ConnectionState { host, within: limit, .. } = self.0.as_ref();
        let started = Timestamp::now();
        let run = Run::new(command, started).with_cancellation(stop).within(within).within(*limit);
        let run = match progress {
            None => run,
            Some((sender, lagged)) => run.with_progress(move |event| {
                let Some(sender) = sender.upgrade().filter(|_| !lagged.is_cancelled()) else { return };
                drop(sender.try_send(event).inspect_err(|_| lagged.cancel()));
            }),
        };
        let folder = directory.as_ref().map(|path| host.root.join(path));
        let source = match definition {
            Some(document) => Source::Document(serde_json::to_vec(&document)?.into()),
            None => host.definition.clone(),
        };
        let root = run.bounded(async || project.resolve(folder.as_deref().unwrap_or(&host.root), &source).await).await?;
        Ok((run, Host { root, definition: source, started, ..host.clone() }, directory))
    }

    pub(crate) async fn call(
        &self,
        context: RequestContext<RoleServer>,
        read_only: Option<bool>,
        scope: Scope,
        work: impl FnOnce(Self, Call) -> LocalBoxFuture<'static, ToolOutcome>,
    ) -> Result<CallToolResponse, ErrorData> {
        let ConnectionState { within, stopped, children, tasks, .. } = self.0.as_ref();
        let (stop, directory, limit) = (stopped.child_token(), scope.directory.clone(), scope.within.into_iter().chain(*within).min());
        let task_options = context.client_capabilities().filter(|client| !read_only.unwrap_or_default() && client.supports_tasks()).map(|_| {
            let ttl_ms = limit.map(|limit| {
                let budget = core::time::Duration::from(limit).saturating_add(<Stop>::GRACE);
                DEFAULT_TASK_TTL_MS.max(u64::try_from(budget.as_millis()).unwrap_or(u64::MAX))
            });
            TaskOptions::new().with_ttl_ms(ttl_ms)
        });
        let (sender, messages) = mpsc::channel(1024);
        let lagged = CancellationToken::new();
        let progress = (task_options.is_some() || context.meta.get_progress_token().is_some()).then(|| (sender.downgrade(), lagged.clone()));
        let answering = work(self.clone(), Call { scope, stop: stop.clone(), progress }).inspect(move |_| drop(sender));
        let incomplete = lagged.clone();
        let meta = move || incomplete.is_cancelled().then(|| MetaObject(JsonObject::from_iter([("zirbana/progressIncomplete".to_owned(), Value::Bool(true))])));
        let answer = async move |task, cancellation| {
            let answer = with_progress(answering, cancellation, messages, lagged, context, task, directory.as_deref()).await;
            answer.into_result(directory.as_deref())
        };
        match task_options {
            Some(options) => {
                let task = tasks.spawn(options, move |task| {
                    let abandoned = stop.clone().drop_guard();
                    let operation = children.spawn_local(async move {
                        match answer(Some(task), stop).await {
                            Err(failure) if matches!(failure.as_ref(), Failure { cancelled: true, run: None, partial: None, .. }) => Err(TaskExit::Cancelled),
                            answer => Ok(answer.unwrap_or_else(failed).with_meta(meta())),
                        }
                    });
                    Box::pin(async move {
                        let ended = operation.await;
                        drop(abandoned.disarm());
                        ended.map_err(|error| TaskExit::Error(internal(error)))?
                    })
                });
                Ok(CallToolResponse::Task(CreateTaskResult::new(task)))
            }
            None => {
                let answer = children.spawn_local(answer(None, stop)).await.map_err(internal)?;
                Ok(answer.unwrap_or_else(failed).with_meta(meta()).into())
            }
        }
    }

    // --- [SESSIONS]

    pub(crate) async fn start_session(self, call: Call, up: Up) -> ToolOutcome {
        let stop = call.stop.clone();
        let ConnectionState { children, sessions, .. } = self.0.as_ref();
        let startup = async {
            let (run, host, directory) = self.prepare_run(Up::NAME, up.project(), call).await?;
            let root = host.root.clone();
            let (updates, mut status) = watch::channel(Ok(Session::default()));
            let running = children.spawn_local(async move {
                let mut reply = SessionReply(updates);
                up.answer(&run, &host, &mut reply).await.inspect_err(|error| {
                    tracing::warn!(command = Up::NAME, error = %Report::new(error), "session ended");
                    drop(reply.0.send(Err(failure(error, None, directory.as_deref()))));
                })
            });
            sessions.borrow_mut().entry(root.clone()).or_default().push(DevelopmentSession { stop: stop.clone(), status: status.clone(), running });
            let settled = status.wait_for(|status| status.as_ref().map_or(true, |session| session.settled)).await.ok().and_then(|status| status.as_ref().ok().cloned());
            let cancelled = || DeploymentError::Ended { command: Up::NAME, cancel: Cancel::Requested };
            let (response, removed) = {
                let mut sessions = sessions.borrow_mut();
                let held = sessions.get_mut(&root).ok_or_else(cancelled)?;
                let (index, session) = held.iter().enumerate().find(|(_, session)| session.status.same_channel(&status)).ok_or_else(cancelled)?;
                match settled {
                    Some(settled) if !stop.is_cancelled() && !session.running.is_finished() => (Some(settled), held.drain(..index).collect()),
                    _ => {
                        let ended = held.try_remove(index).ok_or_else(cancelled)?;
                        drop(held.is_empty().then(|| sessions.remove(&root)));
                        (None, vec![ended])
                    }
                }
            };
            let interrupted = stop.is_cancelled();
            let ended = DevelopmentSession::finish(removed).await;
            match response {
                Some(settled) if !stop.is_cancelled() => Ok(settled),
                response => {
                    ended?;
                    Err((interrupted || response.is_some()).then(cancelled).unwrap_or_else(|| DeploymentError::Reported(format!("{} ended before its session settled", Up::NAME))))
                }
            }
        };
        startup.await.map_or_else(|error| ToolOutcome::Failed { error, partial: None }, ToolOutcome::answered)
    }

    pub(crate) async fn stop_session(self, Call { scope, .. }: Call, _: IgnoredAny) -> ToolOutcome {
        let directory = self.0.host.root.join(scope.directory.unwrap_or_default());
        let project = Project::Directory
            .resolve(&directory, &self.0.host.definition)
            .and_then(async |folder| {
                let (root, language) = Language::project_at(&folder).await?;
                Ok((folder, language.map(|_| root)))
            })
            .await;
        let removed = {
            let mut sessions = self.0.sessions.borrow_mut();
            match project {
                Ok((folder, root)) => folder.ancestors().take_while(|path| root.as_ref().is_none_or(|root| path.starts_with(root))).find_map(|path| sessions.remove(path)),
                Err(error) => match sessions.remove(&directory) {
                    Some(session) => Some(session),
                    None => return ToolOutcome::Failed { error, partial: None },
                },
            }
        };
        let ended = removed.is_some();
        DevelopmentSession::finish(removed.unwrap_or_default()).await.map_or_else(|error| ToolOutcome::Failed { error, partial: None }, |()| ToolOutcome::answered(Stopped { ended }))
    }

    // --- [RESOURCES]

    async fn document(&self, call: Call) -> Result<Vec<u8>, DeploymentError> {
        let (run, host, _) = self.prepare_run("read document", Project::Required, call).await?;
        defined(&run, &host, async |_, definition| Ok(definition.bytes().to_vec())).await
    }

    fn session_status(&self) -> JsonObject {
        self.0
            .sessions
            .borrow()
            .iter()
            .filter_map(|(root, held)| {
                let session = held.iter().rev().find(|session| !session.stop.is_cancelled())?;
                let status = match &*session.status.borrow() {
                    Ok(session) => json!({ "running": session }),
                    Err(failure) => json!({ "lost": failure }),
                };
                Some((root.display().to_string(), status))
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
                    .with_description("Each directory `up` holds, with what runs at which address, what an edit still waits for or failed on, or the failure that ended the session"),
            ])
        }))
    }

    async fn read_resource(&self, ReadResourceRequestParams { uri, .. }: ReadResourceRequestParams, context: RequestContext<RoleServer>) -> Result<ReadResourceResponse, ErrorData> {
        let (text, mime_type) = match uri.as_str() {
            SCHEMA => (json!(Document::schema()).to_string(), "application/schema+json"),
            DOCUMENT => {
                let read = self.0.children.track_future(self.document(Call { scope: Scope::default(), stop: context.ct, progress: None })).await;
                (String::from_utf8(read.map_err(|error| resource_failure(&error))?).map_err(internal)?, "application/json")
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
    work: impl Future<Output = ToolOutcome>,
    stop: CancellationToken,
    mut messages: mpsc::Receiver<Progress>,
    lagged: CancellationToken,
    context: RequestContext<RoleServer>,
    task: Option<TaskContext>,
    directory: Option<&Path>,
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
            let event = messages.recv().await?;
            let message = event.to_string();
            task.iter().for_each(|task| {
                task.set_status_message(match &event {
                    Progress::RunEvent { id, environment, event } => format!("run {id} in {environment}, event {}: {message}", event.sequence),
                    _ => message.clone(),
                })
            });
            let Some(token) = token.clone() else { continue };
            let mut notice = ProgressNotificationParam::new(token, step.into()).with_message(message);
            let progress = event.map_next(|call| call.into_tool(directory));
            notice.meta = Some(MetaObject(JsonObject::from_iter([("zirbana/progress".to_owned(), json!(progress))])).into());
            tokio::select! {
                () = stop.cancelled() => {
                    lagged.cancel();
                    break;
                }
                sent = context.peer.notify_progress(notice) => sent.inspect_err(|_| lagged.cancel()).ok()?,
            };
        }
        None::<()>
    };
    let mut response = pin!(async { tokio::join!(notify, work).1 });
    tokio::select! {
        biased;
        () = cancelled => {
            stop.cancel();
            response.await
        }
        answer = &mut response => answer,
    }
}
