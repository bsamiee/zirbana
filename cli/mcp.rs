use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;

use clap::CommandFactory;
use rmcp::model::{CallToolRequestParams, CallToolResponse, Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool};
use rmcp::service::{QuitReason, RequestContext, RoleServer, ServerInitializeError, serve_server_with_ct};
use rmcp::transport::io::stdio_pipes;
use rmcp::{ErrorData, ServerHandler};
use tokio::signal::unix::{SignalKind, signal};
use tokio::task::JoinError;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::invocation::Arguments;

mod arguments;
mod process;

use self::{arguments::Operation, process::internal};

// --- [ERRORS] ----------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub(crate) enum McpError {
    #[error("could not open the MCP transport")]
    Initialize(#[from] ServerInitializeError),
    #[error("the MCP transport task ended")]
    Serve(#[from] JoinError),
    #[error("the MCP transport stopped unexpectedly: {0:?}")]
    Stopped(QuitReason),
    #[error(transparent)]
    Io(#[from] io::Error),
}

// --- [SERVER] ----------------------------------------------------------------------------

#[derive(Debug)]
struct Server {
    executable: PathBuf,
    directory: PathBuf,
    operations: BTreeMap<Cow<'static, str>, Operation>,
    stopped: CancellationToken,
    children: TaskTracker,
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(Implementation::new(env!("CARGO_BIN_NAME"), env!("CARGO_PKG_VERSION")))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> { self.operations.get(name).map(|operation| operation.tool.clone()) }

    async fn list_tools(&self, request: Option<PaginatedRequestParams>, _: RequestContext<RoleServer>) -> Result<ListToolsResult, ErrorData> {
        match request.and_then(|request| request.cursor) {
            None => Ok(ListToolsResult::with_all_items(self.operations.values().map(|operation| operation.tool.clone()).collect())),
            Some(_) => Err(ErrorData::invalid_params("the tool catalog has one page", None)),
        }
    }

    async fn call_tool(&self, request: CallToolRequestParams, context: RequestContext<RoleServer>) -> Result<CallToolResponse, ErrorData> {
        let operation = self.operations.get(request.name.as_ref()).ok_or_else(|| ErrorData::invalid_params(format!("unknown tool {}", request.name), None))?;
        let invocation = operation.invocation(request.arguments.unwrap_or_default())?;
        let executable = self.executable.clone();
        let directory = self.directory.clone();
        let stopped = self.stopped.clone();
        self.children.spawn(async move { process::run(&executable, &directory, invocation, context.ct, stopped).await })
            .await.map_err(internal)??.tool_result().map(Into::into)
    }
}

pub(crate) async fn serve() -> Result<(), McpError> {
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let stopped = CancellationToken::new();
    let children = TaskTracker::new();
    let server = Server {
        executable: std::env::current_exe()?,
        directory: std::env::current_dir()?,
        operations: Operation::catalog(Arguments::command()).map(|operation| (operation.tool.name.clone(), operation)).collect(),
        stopped: stopped.clone(),
        children: children.clone(),
    };
    let listening = async {
        match serve_server_with_ct(server, stdio_pipes(), stopped.clone()).await {
            Ok(service) => match service.waiting().await? {
                QuitReason::JoinError(error) => Err(error.into()),
                QuitReason::Cancelled | QuitReason::Closed => Ok(()),
                other => Err(McpError::Stopped(other)),
            },
            Err(ServerInitializeError::Cancelled | ServerInitializeError::ConnectionClosed(_)) => Ok(()),
            Err(error) => Err(error.into()),
        }
    };
    let signals = async {
        tokio::select! {
            Some(()) = interrupt.recv() => (),
            Some(()) = terminate.recv() => (),
        }
        stopped.cancel();
    };
    let mut listening = core::pin::pin!(listening);
    let outcome = tokio::select! {
        outcome = &mut listening => outcome,
        () = signals => listening.await,
    };
    stopped.cancel();
    children.close();
    children.wait().await;
    outcome
}
