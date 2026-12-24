use core::num::NonZero;
use std::error::Report;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};

use rmcp::ErrorData;
use rmcp::handler::server::common::FromContextPart;
use rmcp::handler::server::tool::{ToolCallContext, ToolRoute, ToolRouter};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolRequestParams, CallToolResult, EmptyObject, JsonObject, Tool, ToolAnnotations};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::task_manager::{TaskContext, TaskExit};
use rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zirbana::decoding::read;
use zirbana::project::Document;
use zirbana::quantities::Duration;
use zirbana_deployment::development::sessions;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::requests::{
    Adopt, Apply, ApplyPlan, BackupCreate, BackupList, BackupTest, Connect, Cost, Daemon, Delivery, Destroy, Exec, FailureClass, Generate, Inspect, Logs, Metrics, Objective, Plan, Probe, Query,
    ReleaseImport, Repair, Reply, Request, Retention, Revisions, Rollback, Unlock, defined,
};
use zirbana_deployment::{Cancel, DeploymentError};
use zirbana_terminal::capture::{Capture, Contents};
use zirbana_terminal::process::ExitStatus;

use crate::server::Session;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [INPUTS]

#[derive(Default, Deserialize, JsonSchema)]
pub(crate) struct Scope {
    #[schemars(description = "Project directory relative to the server root, or an absolute path")]
    pub(crate) directory: Option<PathBuf>,
    #[schemars(description = "Maximum duration of this operation")]
    pub(crate) within: Option<Duration>,
}

#[derive(JsonSchema)]
#[schemars(deny_unknown_fields)]
struct Arguments<R> {
    #[schemars(flatten)]
    scope: Scope,
    #[schemars(flatten)]
    request: R,
}

impl<R: DeserializeOwned> FromContextPart<ToolCallContext<'_, Session>> for Arguments<R> {
    fn from_context_part(context: &mut ToolCallContext<'_, Session>) -> Result<Self, ErrorData> {
        let mut supplied = context.arguments.take().unwrap_or_default();
        context.arguments = Some(["directory", "within"].into_iter().filter_map(|field| supplied.remove_entry(field)).collect());
        let Parameters(scope) = Parameters::from_context_part(context)?;
        context.arguments = Some(supplied);
        let Parameters(request) = Parameters::from_context_part(context)?;
        Ok(Self { scope, request })
    }
}

impl FromContextPart<ToolCallContext<'_, Self>> for Session {
    fn from_context_part(context: &mut ToolCallContext<'_, Self>) -> Result<Self, ErrorData> { Ok(context.service.clone()) }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Fixtures {
    #[schemars(description = "Fixture requests, one JSON document per line")]
    stdin: Option<String>,
}

// --- [OUTPUTS]

#[derive(Default)]
pub(crate) struct Values(Vec<Value>);

impl Reply for Values {
    fn send(&mut self, value: &dyn zirbana_deployment::requests::Answer) -> Result<(), DeploymentError> {
        self.0.push(serde_json::to_value(value)?);
        Ok(())
    }
}

impl Values {
    pub(crate) fn into_value(mut self, repeats: bool, complete: bool) -> Option<Value> {
        match (self.0.len(), repeats, complete) {
            (0, false, _) | (0, true, false) => None,
            (1, false, _) => self.0.pop(),
            _ => Some(json!({ "results": self.0 })),
        }
    }
}

#[derive(Serialize, JsonSchema)]
struct Streams {
    stdout: Output,
    stderr: Output,
}

impl Streams {
    fn captured((stdout, stderr): (Capture, Capture)) -> Self { Self { stdout: Output::text(stdout, None), stderr: Output::text(stderr, None) } }
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Output {
    value: Value,
    omitted_bytes: usize,
    error: Option<String>,
}

impl Output {
    fn text(capture: Capture, error: Option<String>) -> Self {
        match capture.finish() {
            Contents::Whole(bytes) => Self { value: Value::String(String::from_utf8_lossy(&bytes).into_owned()), omitted_bytes: 0, error },
            Contents::Ends { first, last, omitted } => Self { value: json!({ "first": first, "last": last }), omitted_bytes: omitted, error },
        }
    }

    fn documents(capture: Capture) -> Self {
        match capture.finish() {
            Contents::Whole(bytes) => {
                let lines = bytes.split(|byte| *byte == b'\n').filter(|line| !line.is_empty());
                let value = lines.map(read::<Value>).collect::<Result<Vec<_>, _>>().map_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()), Value::Array);
                Self { value, omitted_bytes: 0, error: None }
            }
            Contents::Ends { first, last, omitted } => Self { value: json!({ "first": first, "last": last }), omitted_bytes: omitted, error: None },
        }
    }
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Execution {
    exit_code: Option<u32>,
    signal: Option<i32>,
    stdout: Output,
    stderr: Output,
    input_error: Option<String>,
    wait_error: Option<String>,
    interruption: Option<Interruption>,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Interruption {
    Cancelled,
    Deadline,
    Signal,
}

impl From<Cancel> for Interruption {
    fn from(cancel: Cancel) -> Self {
        match cancel {
            Cancel::Requested => Self::Cancelled,
            Cancel::Timeout(_) => Self::Deadline,
            Cancel::Signal(_) => Self::Signal,
        }
    }
}

impl Execution {
    fn captured(output: Result<zirbana_terminal::process::Output<Cancel>, DeploymentError>, streams: (Capture, Capture)) -> Result<Answer, DeploymentError> {
        let output = match output {
            Ok(output) => output,
            Err(error) => {
                let streams = Streams::captured(streams);
                let written = [&streams.stdout, &streams.stderr].into_iter().any(|stream| stream.value.as_str().is_none_or(|text| !text.is_empty()));
                let partial = written.then(|| serde_json::to_value(streams)).transpose()?;
                return Ok(Answer::failed(&error, partial));
            }
        };
        let (stdout, stderr) = streams;
        let error = |source: io::Error| source.to_string();
        let (exit_code, signal) = match output.status {
            Some(ExitStatus::Exited(code)) => (Some(code), None),
            Some(ExitStatus::Signalled(signal)) => (None, Some(signal)),
            None => (None, None),
        };
        let execution = Self {
            exit_code,
            signal,
            stdout: Output::text(stdout, output.stdout_error.map(error)),
            stderr: Output::text(stderr, output.stderr_error.map(error)),
            input_error: output.input_error.map(error),
            wait_error: output.wait_error.map(error),
            interruption: output.interruption.map(Into::into),
        };
        let failed = [&execution.input_error, &execution.wait_error, &execution.stdout.error, &execution.stderr.error].into_iter().any(Option::is_some);
        let complete = execution.exit_code == Some(0) && execution.interruption.is_none() && !failed;
        let value = serde_json::to_value(&execution)?;
        let result = if complete { CallToolResult::structured(value) } else { CallToolResult::structured_error(value) };
        Ok(Answer::Complete(result))
    }
}

#[derive(Serialize)]
pub(crate) struct Failure {
    message: String,
    class: FailureClass,
    next: Option<CallToolRequestParams>,
    partial: Option<Value>,
    cancelled: bool,
    positions: Vec<Position>,
}

impl Failure {
    pub(crate) fn new(error: &DeploymentError, partial: Option<Value>) -> Self {
        let positions = error.positions().into_iter().map(|(position, related)| Position { file: position.0.display().to_string(), line: position.1, related }).collect();
        let next = error.recovery().map(|recovery| {
            let (request, environment) = recovery.request();
            let request = CallToolRequestParams::new(tool_name(request));
            match environment {
                Some(environment) => request.with_arguments(JsonObject::from_iter([("environment".to_owned(), json!(environment))])),
                None => request,
            }
        });
        Self { message: Report::new(error).to_string(), class: error.class(), next, partial, cancelled: error.is_cancelled(), positions }
    }

    pub(crate) fn into_error_data(self) -> ErrorData {
        let data = json!(self);
        ErrorData::internal_error(self.message, Some(data))
    }
}

#[derive(Serialize)]
struct Position {
    file: String,
    line: NonZero<u32>,
    related: bool,
}

pub(crate) enum Answer {
    Complete(CallToolResult),
    Failed(Failure),
}

impl Answer {
    fn of(value: Option<Value>, answered: Result<(), DeploymentError>) -> Self {
        match answered {
            Ok(()) => Self::Complete(CallToolResult::structured(value.unwrap_or_else(|| json!({})))),
            Err(error) => Self::failed(&error, value),
        }
    }

    pub(crate) fn failed(error: &DeploymentError, partial: Option<Value>) -> Self { Self::Failed(Failure::new(error, partial)) }

    pub(crate) fn in_directory(mut self, directory: Option<&Path>) -> Self {
        if let (Self::Failed(Failure { next: Some(request), .. }), Some(directory)) = (&mut self, directory) {
            request.arguments.get_or_insert_with(JsonObject::new).insert("directory".to_owned(), json!(directory));
        }
        self
    }

    pub(crate) fn into_result(self) -> CallToolResult {
        match self {
            Self::Complete(result) => result,
            Self::Failed(failure) => CallToolResult::structured_error(json!(failure)),
        }
    }

    pub(crate) fn finish(self, task: &TaskContext) -> Result<CallToolResult, TaskExit> {
        match self {
            Self::Failed(Failure { cancelled: true, partial: None, .. }) if task.is_cancel_requested() => {
                task.set_status_message("Cancelled");
                Err(TaskExit::Cancelled)
            }
            Self::Failed(failure) => {
                task.set_status_message(match (failure.cancelled, failure.partial.is_some()) {
                    (true, true) => "Cancelled with results",
                    (true, false) => "Cancelled",
                    (false, _) => "Failed",
                });
                Err(TaskExit::Error(failure.into_error_data()))
            }
            Self::Complete(result) => {
                task.set_status_message("Finished");
                Ok(result)
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ROUTES]

pub(crate) fn router() -> ToolRouter<Session> {
    let inspect = || annotations(true, false, true);
    let change = || annotations(false, false, true);
    let replace = || annotations(false, true, true);
    let command = || annotations(false, true, false);
    let create = || annotations(false, false, false);
    ToolRouter::new()
        .with_route(route(tool::<EmptyObject>("config", "Evaluate the definition and return its document", inspect()).with_output_schema::<Document>(), ("config", false), config))
        .with_route(route(tool::<EmptyObject>(Generate::NAME, Generate::ABOUT, change()), (Generate::NAME, false), async |_: EmptyObject, run: &mut Run, host: &Host| {
            answer(Generate, run, host).await
        }))
        .with_route(request::<Plan>(inspect(), false))
        .with_route(request::<Apply>(replace(), true))
        .with_route(request::<Destroy>(inspect(), false))
        .with_route(request::<ApplyPlan<Destroy>>(replace(), true))
        .with_route(request::<Rollback>(inspect(), false))
        .with_route(request::<ApplyPlan<Rollback>>(replace(), true))
        .with_route(request::<Delivery>(replace(), true))
        .with_route(request::<Inspect>(inspect(), false))
        .with_route(request::<Revisions>(inspect(), false))
        .with_route(request::<Repair>(change(), true))
        .with_route(request::<Adopt>(change(), false))
        .with_route(request::<Unlock>(replace(), false))
        .with_route(request::<BackupList>(inspect(), false))
        .with_route(request::<BackupCreate>(create(), true))
        .with_route(request::<BackupTest>(create(), true))
        .with_route(request::<Cost>(inspect(), false))
        .with_route(request::<Metrics>(change(), false))
        .with_route(request::<Query>(inspect().open_world(false), false))
        .with_route(request::<Probe>(change(), false))
        .with_route(request::<Objective>(change(), false))
        .with_route(request::<ReleaseImport>(change(), true))
        .with_route(request::<Retention>(replace(), false))
        .with_route(request::<Daemon>(command(), false))
        .with_route(route(tool::<Logs>(Logs::NAME, Logs::ABOUT, inspect()).with_output_schema::<Streams>(), (Logs::NAME, false), logs))
        .with_route(route(tool::<Exec>(Exec::NAME, Exec::ABOUT, command()).with_output_schema::<Execution>(), (Exec::NAME, false), async |exec: Exec, run: &mut Run, host: &Host| {
            let mut streams = (capture(), capture());
            Execution::captured(exec.capture(run, host, (&mut streams.0, &mut streams.1)).await, streams)
        }))
        .with_route(route(tool::<Connect>(Connect::NAME, Connect::ABOUT, command()).with_output_schema::<Execution>(), (Connect::NAME, false), async |connect: Connect, run: &mut Run, host: &Host| {
            let mut streams = (capture(), capture());
            Execution::captured(connect.capture(run, host, (&mut streams.0, &mut streams.1)).await, streams)
        }))
        .with_route(route(
            tool::<Fixtures>("session-attach", "Exchange fixture requests over a local session held for the input", command()).with_output_schema::<Output>(),
            ("session-attach", false),
            fixtures,
        ))
}

fn request<R: Request + DeserializeOwned + JsonSchema + 'static>(annotations: ToolAnnotations, background: bool) -> ToolRoute<Session> {
    route(tool::<R>(R::NAME, R::ABOUT, annotations), (R::NAME, background), answer::<R>)
}

async fn answer<R: Request>(request: R, run: &mut Run, host: &Host) -> Result<Answer, DeploymentError> {
    let mut values = Values::default();
    let answered = request.answer(run, host, &mut values).await;
    Ok(Answer::of(values.into_value(R::REPEATS, answered.is_ok()), answered))
}

fn route<R: DeserializeOwned + 'static>(
    tool: Tool,
    command: (&'static str, bool),
    work: impl AsyncFnOnce(R, &mut Run, &Host) -> Result<Answer, DeploymentError> + Clone + 'static,
) -> ToolRoute<Session> {
    ToolRoute::new(tool, async move |session: Session, context: RequestContext<RoleServer>, Arguments { scope, request }: Arguments<R>| {
        session.call(context, command, scope, async move |run: &mut Run, host: &Host| work(request, run, host).await).await
    })
}

fn tool<R: JsonSchema + 'static>(name: &'static str, about: &'static str, annotations: ToolAnnotations) -> Tool {
    Tool::new_with_raw(tool_name(name), Some(about.into()), JsonObject::new()).with_input_schema::<Arguments<R>>().with_annotations(annotations)
}

fn tool_name(request: &str) -> String { request.replace(' ', "-") }

fn annotations(read_only: bool, destructive: bool, idempotent: bool) -> ToolAnnotations { ToolAnnotations::new().read_only(read_only).destructive(destructive).idempotent(idempotent).open_world(true) }

// --- [CAPTURES]

const fn capture() -> Capture {
    const ESCAPED: usize = r"\u0000".len() + r"\\u0000".len();
    const LIMIT: NonZero<usize> = NonZero::new(DEFAULT_MAX_LINE_LENGTH / (4 * ESCAPED).next_power_of_two()).unwrap();
    Capture::new(LIMIT)
}

async fn config(_: EmptyObject, run: &mut Run, host: &Host) -> Result<Answer, DeploymentError> { defined(run, host, async |_, definition| Ok(Answer::of(Some(definition.value()?), Ok(())))).await }

async fn logs(request: Logs, run: &mut Run, host: &Host) -> Result<Answer, DeploymentError> {
    const LINES: usize = 100;
    let (mut stdout, mut stderr) = (capture(), capture());
    let read = Logs { tail: request.tail.or(Some(LINES)), ..request }.read(run, host, (&mut stdout, &mut stderr)).await;
    let streams = Streams::captured((stdout, stderr));
    Ok(Answer::of(Some(serde_json::to_value(streams)?), read))
}

async fn fixtures(Fixtures { stdin }: Fixtures, run: &mut Run, host: &Host) -> Result<Answer, DeploymentError> {
    let holder = zirbana_leases::Process::current().map_err(io::Error::other)?;
    let mut stdout = capture();
    let exchange = tokio::io::join(Cursor::new(stdin.unwrap_or_default().into_bytes()), &mut stdout);
    let attached = run.bounded(async || sessions::attach(&host.home, &host.engine, holder, exchange).await.map_err(DeploymentError::from)).await;
    Ok(Answer::of(Some(serde_json::to_value(Output::documents(stdout))?), attached))
}
