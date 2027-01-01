use core::future::pending;
use std::rc::Rc;

use rmcp::handler::server::common::reject_cursor;
use rmcp::handler::server::tool::ToolRouter;
use rmcp::model::{
    CancelTaskParams, GetTaskParams, GetTaskResult, Implementation, ListResourcesResult, PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
    ResourceContents, ServerCapabilities, ServerConfig,
};
use rmcp::service::{QuitReason, RequestContext, RoleServer, RxJsonRpcMessage, ServerInitializeError, TxJsonRpcMessage, serve_server_with_ct};
use rmcp::task_manager::TaskManager;
use rmcp::transport::{IntoTransport, Transport};
use rmcp::{ErrorData, ServerHandler};
use serde_json::json;
use tokio::task::LocalSet;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use zirbana::{project::Document, quantities::Duration};
use zirbana_deployment::host::Host;
use zirbana_deployment::requests::development::Config;
use zirbana_deployment::requests::{Operation, Request};
use zirbana_deployment::{DeploymentError, FailureClass};

use crate::calls::capture;
use crate::sessions::Sessions;
use crate::tools;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Server {
    pub(crate) host: Host,
    pub(crate) within: Option<Duration>,
}

impl Server {
    pub const fn new(host: Host, within: Option<Duration>) -> Self { Self { host, within } }

    pub async fn serve<E, A>(self, transport: impl IntoTransport<RoleServer, E, A>, shutdown: impl Future<Output = ()>) -> Result<(), DeploymentError>
    where E: core::error::Error + Send + Sync + 'static {
        LocalSet::new()
            .run_until(async {
                let connection = Connection {
                    server: Rc::new(self),
                    stopped: CancellationToken::new(),
                    children: TaskTracker::new(),
                    tasks: TaskManager::new(),
                    sessions: Sessions::default(),
                    router: Rc::new(tools::router()),
                };
                let Connection { stopped, children, tasks, .. } = &connection;
                let listening = async {
                    let client = ClientTransport { transport: transport.into_transport(), stopped: stopped.clone() };
                    let service = match serve_server_with_ct(connection.clone(), client, stopped.clone()).await {
                        Err(ServerInitializeError::Cancelled | ServerInitializeError::ConnectionClosed(_)) => return Ok(()),
                        opened => opened.map_err(|error| DeploymentError::reported(FailureClass::Unavailable, error).during("open the MCP transport"))?,
                    };
                    match service.waiting().await {
                        Ok(QuitReason::Cancelled | QuitReason::Closed) => Ok(()),
                        Ok(QuitReason::JoinError(error)) | Err(error) => Err(DeploymentError::reported(FailureClass::Defect, error).during("serve the MCP transport")),
                        Ok(_) => Err(DeploymentError::reported(FailureClass::Unavailable, "the MCP transport stopped unexpectedly")),
                    }
                };
                let result = tokio::select! {
                    result = listening => result,
                    never = async {
                        shutdown.await;
                        stopped.cancel();
                        pending().await
                    } => never,
                };
                stopped.cancel();
                children.close();
                children.wait().await;
                tasks.shutdown();
                result
            })
            .await
    }

    #[cfg(feature = "stdio")]
    pub async fn serve_stdio(self, shutdown: impl Future<Output = ()>) -> Result<(), DeploymentError> { self.serve(rmcp::transport::io::stdio_pipes(), shutdown).await }
}

#[derive(Clone)]
pub(crate) struct Connection {
    pub(crate) server: Rc<Server>,
    pub(crate) stopped: CancellationToken,
    pub(crate) children: TaskTracker,
    pub(crate) tasks: TaskManager,
    pub(crate) sessions: Sessions,
    router: Rc<ToolRouter<Self>>,
}

impl Connection {
    const SCHEMA: &str = "zirbana://schema";
    const DOCUMENT: &str = "zirbana://document";
    const SESSIONS: &str = "zirbana://sessions";
}

#[rmcp::tool_handler(router = self.router)]
impl ServerHandler for Connection {
    fn get_info(&self) -> ServerConfig {
        const INSTRUCTIONS: &str = "Operate a backend from its definition. `directory` under `in` selects a project by path. \
            `plan`, `rollback`, `repeat` and `destroy` change nothing deployed: save their plan with `out` and pass that file to `apply` as `plan`. \
            `up` answers once the apps run, also when a terminal already runs them, follows your edits, and `down` ends what it holds. \
            Read zirbana://sessions after an edit. Under `up` and `running`, `settled` is true once the edit is through and `revision` names it. \
            Each of the `components` has under `current` what runs, with the digest of its `source`, ports and URLs. \
            Its `update` says what it waits for or the failure that keeps the earlier version serving. \
            `failure` is what stopped the whole edit, such as a definition that does not evaluate. `lost` has the failure that ended a session. Call `up` again to restore one. \
            Disconnecting requests cancellation of an attached apply. With `detach` or `handoff`, save the receipt's environment and run ID for `run-follow`, `run-resume` or `run-cancel`. \
            A completed `run-follow` reports the run's outcome in `result.status.state`. Disconnecting a follower leaves the worker running. \
            A failure names its class, the call to make next and what finished before it.";
        ServerConfig::new(ServerCapabilities::builder().enable_tools().enable_resources().enable_tasks().build())
            .with_server_info(Implementation::new("zirbana", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }

    async fn get_task(&self, request: GetTaskParams, _: RequestContext<RoleServer>) -> Result<GetTaskResult, ErrorData> { self.tasks.get_task(&request.task_id).map(GetTaskResult::new) }
    async fn cancel_task(&self, request: CancelTaskParams, _: RequestContext<RoleServer>) -> Result<(), ErrorData> { self.tasks.cancel_task(&request.task_id) }

    async fn list_resources(&self, request: Option<PaginatedRequestParams>, _: RequestContext<RoleServer>) -> Result<ListResourcesResult, ErrorData> {
        reject_cursor(request.as_ref())?;
        Ok(ListResourcesResult::with_all_items(vec![
            Resource::new(Self::SCHEMA, "schema").with_mime_type("application/schema+json").with_description("JSON Schema of a definition"),
            Resource::new(Self::DOCUMENT, "document").with_mime_type("application/json").with_description("The evaluated definition of the server's project, as `config` returns it"),
            Resource::new(Self::SESSIONS, "sessions")
                .with_mime_type("application/json")
                .with_description("What `up` and others hold in each directory, with what runs at which address, what an edit still waits for or failed on, or the failure that ended the session"),
        ]))
    }

    async fn read_resource(&self, ReadResourceRequestParams { uri, .. }: ReadResourceRequestParams, context: RequestContext<RoleServer>) -> Result<ReadResourceResponse, ErrorData> {
        let (content, mime_type) = match uri.as_str() {
            Self::SCHEMA => (json!(Document::schema()), "application/schema+json"),
            Self::DOCUMENT => {
                let (run, host) = self.begin(Config::NAME, context.ct);
                let reading = self.children.track_future(Box::pin(Request::from(Config { schema: false }).invoke(run, &host, capture)));
                let document = reading.await.into_result().into_result();
                (document.map_err(|failure| ErrorData::internal_error(failure.message.clone(), Some(json!(failure))))?, "application/json")
            }
            Self::SESSIONS => (json!(self.sessions.status()), "application/json"),
            _ => return Err(ErrorData::resource_not_found(uri, None)),
        };
        Ok(ReadResourceResult::new(vec![ResourceContents::text(content.to_string(), uri).with_mime_type(mime_type)]).into())
    }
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
