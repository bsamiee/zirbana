use core::future::ready;
use std::error::Report;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use itertools::Itertools;
use jiff::Timestamp;
use rmcp::handler::server::common::reject_cursor;
use rmcp::handler::server::tool::{ToolCallContext, ToolRouter};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, CompleteRequestParams, CompleteResult, CompletionInfo, CreateTaskResult, GetTaskParams, GetTaskResult, Implementation,
    ListResourceTemplatesResult, ListResourcesResult, ListToolsResult, PaginatedRequestParams, ProgressNotificationParam, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult,
    Reference, Resource, ResourceContents, ResourceTemplate, ServerCapabilities, ServerConfig, Tool, UpdateTaskParams,
};
use rmcp::service::{QuitReason, RequestContext, RoleServer, ServerInitializeError, serve_server_with_ct};
use rmcp::task_manager::{DEFAULT_TASK_TTL_MS, TaskContext, TaskExit, TaskManager, TaskOptions};
use rmcp::transport::io::stdio_pipes;
use rmcp::{ErrorData, ServerHandler};
use strum::VariantArray;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use zirbana::definition::Document;
use zirbana::identity::LOCAL;
use zirbana::measure::Duration;
use zirbana::process::Stop;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::plan::Target;
use zirbana_deployment::{inspection, metrics, plan};

use crate::definition::Declaration;
use crate::errors::{CliError, McpError, Operation};
use crate::project::{Project, load, shutdown};

mod process;
mod tools;

const NAMESPACE: &str = "zirbana://";

#[derive(Clone, Copy, strum::Display, strum::EnumString, strum::VariantArray)]
#[strum(serialize_all = "kebab-case")]
enum EnvironmentResource {
    State,
    Plan,
    Metrics,
    Backups,
}

impl EnvironmentResource {
    fn template(self) -> String { format!("{NAMESPACE}{self}/{{environment}}") }

    const fn local(self) -> bool { matches!(self, Self::Plan | Self::Metrics) }

    fn match_uri(uri: &str) -> Option<(Self, &str)> {
        let (subject, name) = uri.strip_prefix(NAMESPACE)?.split_once('/')?;
        Some((subject.parse().ok()?, name))
    }
}

#[derive(Clone)]
struct Server(Rc<ServerState>);

struct ServerState {
    directory: PathBuf,
    project: Project,
    router: ToolRouter<Server>,
    stopped: CancellationToken,
    children: TaskTracker,
    tasks: TaskManager,
}

impl Server {
    fn host(&self, directory: Option<&Path>) -> Result<Host, CliError> {
        let root = directory.map_or_else(|| self.0.directory.clone(), |path| self.0.directory.join(path));
        let host = self.0.project.controller(fs_err::canonicalize(root).map_err(|source| Operation::Directory.failure(source))?)?;
        Ok(Host { started: Timestamp::now(), ..host })
    }

    async fn project<T>(
        &self,
        command: &'static str,
        directory: Option<&Path>,
        within: Option<Duration>,
        token: CancellationToken,
        operation: impl AsyncFnOnce(&mut Run, &Declaration, &Document, &Host) -> Result<T, CliError>,
    ) -> Result<T, CliError> {
        let host = self.host(directory)?;
        let mut run = Run::new(command, host.started).with_cancellation(token);
        let written = load(&mut run, &host, within.into_iter().chain(self.0.project.within()).min()).await?;
        operation(&mut run, &written, written.document(), &host).await.map_err(|error| written.attach(error))
    }
    async fn operation<W>(&self, context: RequestContext<RoleServer>, background: bool, within: Option<Duration>, work: impl FnOnce(CancellationToken) -> W) -> Result<CallToolResponse, ErrorData>
    where W: Future<Output = Outcome> + 'static {
        let stop = self.0.stopped.child_token();
        let work = work(stop.clone());
        let within = within.into_iter().chain(self.0.project.within()).min();
        match (background && context.client_capabilities().is_some_and(|client| client.supports_tasks()), within) {
            (true, Some(within)) => {
                let budget = core::time::Duration::from(within).saturating_add(Stop::within().into());
                let ttl = DEFAULT_TASK_TTL_MS.max(u64::try_from(budget.as_millis()).unwrap_or(u64::MAX));
                let options = TaskOptions::new().with_ttl_ms(ttl).with_status_message("Running");
                let task = self.0.tasks.spawn(options, move |task| {
                    let cancel = stop.clone().drop_guard();
                    let worker = task.clone();
                    let operation = self.0.children.spawn_local(async move { invoke(work, stop, context, worker.cancelled()).await });
                    Box::pin(async move {
                        let result = operation.await.map_err(|error| TaskExit::Error(internal(error)))?;
                        drop(cancel.disarm());
                        result.finish(&task)
                    })
                });
                Ok(CallToolResponse::Task(CreateTaskResult::new(task)))
            }
            _ => {
                let cancelled = context.ct.clone();
                let result = self.0.children.spawn_local(async move { invoke(work, stop, context, cancelled.cancelled()).await }).await.map_err(internal)?;
                Ok(result.result.into())
            }
        }
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().enable_resources().enable_completions().enable_tasks().build())
            .with_server_info(Implementation::new(env!("CARGO_BIN_NAME"), env!("CARGO_PKG_VERSION")))
            .with_instructions("Operate a backend from its declaration. Use directory to select a project relative to the server root. Set within to bound a background task.")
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
        ready(reject_cursor(request.as_ref()).map(|()| {
            ListResourcesResult::with_all_items(vec![
                Resource::new("zirbana://schema", "schema").with_mime_type("application/schema+json"),
                Resource::new("zirbana://document", "document").with_mime_type("application/json"),
            ])
        }))
    }

    fn list_resource_templates(&self, request: Option<PaginatedRequestParams>, _: RequestContext<RoleServer>) -> impl Future<Output = Result<ListResourceTemplatesResult, ErrorData>> {
        ready(reject_cursor(request.as_ref()).map(|()| {
            ListResourceTemplatesResult::with_all_items(
                EnvironmentResource::VARIANTS.iter().map(|kind| ResourceTemplate::new(kind.template(), kind.to_string()).with_mime_type("application/json")).collect(),
            )
        }))
    }

    async fn complete(&self, request: CompleteRequestParams, context: RequestContext<RoleServer>) -> Result<CompleteResult, ErrorData> {
        match (request.r#ref, request.argument) {
            (Reference::Resource(resource), argument) if argument.name == "environment" => {
                let template = EnvironmentResource::match_uri(&resource.uri).filter(|(_, name)| *name == "{environment}");
                match template {
                    Some((kind, _)) => {
                        let names = self
                            .project("complete environment", None, None, context.ct, async |_, _, declaration, _| {
                                Ok(declaration
                                    .environments
                                    .iter()
                                    .map(|environment| environment.id.name().as_ref())
                                    .chain(kind.local().then_some(LOCAL))
                                    .filter(|name| name.starts_with(&argument.value))
                                    .sorted_unstable()
                                    .dedup()
                                    .map(str::to_owned)
                                    .collect::<Vec<_>>())
                            })
                            .await
                            .map_err(resource_error)?;
                        let total = names.len();
                        let suggestions = names.into_iter().take(CompletionInfo::MAX_VALUES).collect();
                        let info = CompletionInfo::with_pagination(suggestions, u32::try_from(total).ok(), total > CompletionInfo::MAX_VALUES).map_err(internal)?;
                        Ok(CompleteResult::new(info))
                    }
                    None => Ok(CompleteResult::default()),
                }
            }
            _ => Ok(CompleteResult::default()),
        }
    }

    async fn read_resource(&self, request: ReadResourceRequestParams, context: RequestContext<RoleServer>) -> Result<ReadResourceResponse, ErrorData> {
        let uri = request.uri;
        let (text, mime_type) = match uri.as_str() {
            "zirbana://schema" => (serde_json::to_string(&Document::schema()).map_err(internal)?, "application/schema+json"),
            "zirbana://document" => {
                let bytes = self.project("read document", None, None, context.ct, async |_, written, _, _| Ok(written.bytes.clone())).await.map_err(resource_error)?;
                (String::from_utf8(bytes).map_err(internal)?, "application/json")
            }
            address if let Some((kind, selector)) = EnvironmentResource::match_uri(address) => {
                let target = selector.parse::<Target>().map_err(|error| ErrorData::invalid_params(error.to_string(), None))?;
                if matches!(target, Target::Local) && !kind.local() {
                    return Err(ErrorData::invalid_params("a named environment is required", None));
                }
                let encoded = self
                    .project("read environment", None, None, context.ct, async |run, _, declaration, host| {
                        let value = match (kind, &target) {
                            (EnvironmentResource::Plan, _) => serde_json::to_string(&plan::inspect(run, declaration, &target, host).await?),
                            (EnvironmentResource::Metrics, _) => serde_json::to_string(&metrics::collect(run, declaration, &target, host).await?),
                            (EnvironmentResource::State, Target::Named(name)) => serde_json::to_string(&inspection::inspect(run, declaration, host, name).await?),
                            (EnvironmentResource::Backups, Target::Named(name)) => serde_json::to_string(&crate::backup::archives(run, declaration, name, host, None).await?),
                            (EnvironmentResource::State | EnvironmentResource::Backups, Target::Local) => return Err(zirbana_deployment::observation::Failure::Environment.into()),
                        };
                        Ok(value.map_err(zirbana_deployment::DeploymentError::from)?)
                    })
                    .await
                    .map_err(resource_error)?;
                (encoded, "application/json")
            }
            _ => return Err(ErrorData::resource_not_found(uri, None)),
        };
        Ok(ReadResourceResult::new(vec![ResourceContents::text(text, uri).with_mime_type(mime_type)]).into())
    }
}

pub(crate) async fn serve(project: &Project) -> Result<(), CliError> {
    let signal = shutdown()?;
    let stopped = CancellationToken::new();
    let children = TaskTracker::new();
    let server = Server(Rc::new(ServerState {
        directory: project.directory()?,
        project: project.clone(),
        router: tools::router(),
        stopped: stopped.clone(),
        children: children.clone(),
        tasks: TaskManager::new(),
    }));
    let tasks = server.0.tasks.clone();
    let listening = async {
        match serve_server_with_ct(server, stdio_pipes(), stopped.clone()).await {
            Ok(service) => match service.waiting().await.map_err(McpError::from)? {
                QuitReason::JoinError(error) => Err(McpError::from(error).into()),
                QuitReason::Cancelled | QuitReason::Closed => Ok(()),
                _ => Err(McpError::Stopped.into()),
            },
            Err(ServerInitializeError::Cancelled | ServerInitializeError::ConnectionClosed(_)) => Ok(()),
            Err(error) => Err(McpError::Initialize(Box::new(error)).into()),
        }
    };
    let mut listening = core::pin::pin!(listening);
    let result = tokio::select! {
        result = &mut listening => result,
        () = signal => {
            stopped.cancel();
            listening.await
        }
    };
    stopped.cancel();
    children.close();
    children.wait().await;
    tasks.shutdown();
    result
}

struct Outcome {
    result: CallToolResult,
    cancelled: bool,
    has_evidence: bool,
}

impl Outcome {
    fn finish(self, task: &TaskContext) -> Result<CallToolResult, TaskExit> {
        task.set_status_message(match (self.cancelled, self.has_evidence) {
            (true, true) => "Cancelled with results",
            (true, false) => "Cancelled",
            (false, _) => "Finished",
        });
        match (task.is_cancel_requested(), self.cancelled, self.has_evidence) {
            (true, true, false) => Err(TaskExit::Cancelled),
            _ => Ok(self.result),
        }
    }
}

async fn invoke(work: impl Future<Output = Outcome>, stop: CancellationToken, context: RequestContext<RoleServer>, cancelled: impl Future<Output = ()>) -> Outcome {
    let progress = context.meta.get_progress_token();
    progress_note(&context.peer, progress.clone(), 0.0, "Started").await;
    let mut operation = core::pin::pin!(work);
    let result = tokio::select! {
        result = &mut operation => result,
        () = cancelled => {
            stop.cancel();
            operation.await
        }
    };
    if !result.cancelled {
        progress_note(&context.peer, progress, 1.0, "Finished").await
    }
    result
}

fn resource_error(error: CliError) -> ErrorData { internal(Report::new(error)) }

fn internal(error: impl core::fmt::Display) -> ErrorData { ErrorData::internal_error(error.to_string(), None) }

async fn progress_note(peer: &rmcp::Peer<RoleServer>, token: Option<rmcp::model::ProgressToken>, progress: f64, message: &str) {
    if let Some(token) = token {
        drop(peer.notify_progress(ProgressNotificationParam::new(token, progress).with_total(1.0).with_message(message)).await);
    }
}
