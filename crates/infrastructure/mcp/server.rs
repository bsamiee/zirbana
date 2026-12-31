use core::{future::ready, pin::pin};
use std::rc::Rc;

use rmcp::handler::server::common::reject_cursor;
use rmcp::handler::server::tool::{ToolCallContext, ToolRouter};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CancelTaskParams, GetTaskParams, GetTaskResult, Implementation, ListResourcesResult, ListToolsResult, PaginatedRequestParams, ReadResourceRequestParams,
    ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, ServerCapabilities, ServerConfig,
};
use rmcp::service::{QuitReason, RequestContext, RoleServer, RxJsonRpcMessage, ServerInitializeError, TxJsonRpcMessage, serve_server_with_ct};
use rmcp::task_manager::TaskManager;
use rmcp::transport::{IntoTransport, Transport};
use rmcp::{ErrorData, ServerHandler};
use serde_json::json;
use tokio::task::LocalSet;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use zirbana::{project::Document, quantities::Duration};
use zirbana_deployment::definition::Definition;
use zirbana_deployment::host::Host;
use zirbana_deployment::requests::{Request, development::Config};
use zirbana_deployment::{DeploymentError, Failure, FailureClass};

use crate::calls::internal;
use crate::sessions::Sessions;
use crate::tools;

// --- [VALUES] --------------------------------------------------------------------------

const SCHEMA: &str = "zirbana://schema";

const DOCUMENT: &str = "zirbana://document";

const SESSIONS: &str = "zirbana://sessions";

const INSTRUCTIONS: &str = "Operate a backend from its definition. `directory` under `in` selects a project by path. \
    `plan`, `rollback`, `repeat` and `destroy` change nothing deployed: save their plan with `out` and pass that file to `apply` as `plan`. \
    `up` answers once the apps run, also when a terminal already runs them, follows your edits, and `down` ends what it holds. \
    Read zirbana://sessions after an edit. Under `up` and `running`, `settled` is true once the edit is through and `revision` names it. \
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
        let sending = self.transport.send(item);
        async move { sending.await.inspect_err(|_| stopped.cancel()) }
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
pub(crate) struct Connection(pub(crate) Rc<ConnectionState>);

pub(crate) struct ConnectionState {
    pub(crate) host: Host,
    pub(crate) within: Option<Duration>,
    pub(crate) stopped: CancellationToken,
    pub(crate) children: TaskTracker,
    pub(crate) tasks: TaskManager,
    pub(crate) sessions: Sessions,
    router: ToolRouter<Connection>,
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

impl From<TransportError> for DeploymentError {
    fn from(error: TransportError) -> Self {
        let class = match &error {
            TransportError::Serve(task) if task.is_panic() => FailureClass::Defect,
            TransportError::Initialize(_) | TransportError::Serve(_) | TransportError::Stopped => FailureClass::Unavailable,
        };
        Self::foreign(class, error)
    }
}

impl Server {
    pub const fn new(host: Host, within: Option<Duration>) -> Self { Self { host, within } }

    pub async fn serve<E, A>(self, transport: impl IntoTransport<RoleServer, E, A>, shutdown: impl Future<Output = ()>) -> Result<(), TransportError>
    where E: core::error::Error + Send + Sync + 'static {
        LocalSet::new()
            .run_until(async {
                let connection = Connection(Rc::new(ConnectionState {
                    host: self.host,
                    within: self.within,
                    stopped: CancellationToken::new(),
                    children: TaskTracker::new(),
                    tasks: TaskManager::new(),
                    sessions: Sessions::default(),
                    router: tools::router(),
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
    async fn document(&self, stop: CancellationToken) -> Result<Vec<u8>, DeploymentError> {
        let (run, host) = self.begin("read document", stop);
        let call = Request::from(Config { schema: false }).open(run, &host).await?;
        Ok(Definition::load(&call.run, &call.host).await?.bytes().to_vec())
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
                    .with_description("What `up` and others hold in each directory, with what runs at which address, what an edit still waits for or failed on, or the failure that ended the session"),
            ])
        }))
    }

    async fn read_resource(&self, ReadResourceRequestParams { uri, .. }: ReadResourceRequestParams, context: RequestContext<RoleServer>) -> Result<ReadResourceResponse, ErrorData> {
        let (text, mime_type) = match uri.as_str() {
            SCHEMA => (json!(Document::schema()).to_string(), "application/schema+json"),
            DOCUMENT => {
                let read = self.0.children.track_future(self.document(context.ct)).await;
                let document = read.map_err(|error| {
                    let failure = Failure::from_error(&error, None);
                    ErrorData::internal_error(failure.message.clone(), Some(json!(failure)))
                })?;
                (String::from_utf8(document).map_err(internal)?, "application/json")
            }
            SESSIONS => (json!(self.0.sessions.status()).to_string(), "application/json"),
            _ => return Err(ErrorData::resource_not_found(uri, None)),
        };
        Ok(ReadResourceResult::new(vec![ResourceContents::text(text, uri).with_mime_type(mime_type)]).into())
    }
}
