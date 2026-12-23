use core::num::NonZero;
use std::error::Report;
use std::io::{self, Cursor};
use std::path::PathBuf;

use rmcp::ErrorData;
use rmcp::handler::server::common::FromContextPart;
use rmcp::handler::server::tool::{ToolCallContext, ToolRoute, ToolRouter};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, JsonObject, Tool, ToolAnnotations};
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
    Adopt, Apply, BackupCreate, BackupList, BackupTest, Carry, Connect, Cost, Delivery, Destroy, Exec, Generate, Inspect, Logs, Metrics, Objective, Plan, Probe, Query, ReleaseImport, Repair, Reply,
    Request, Revisions, Rollback, Unlock, defined,
};
use zirbana_deployment::{Cancel, DeploymentError};
use zirbana_terminal::capture::{Capture, Contents};
use zirbana_terminal::process::ExitStatus;

use crate::server::Server;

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
struct Arguments<R> {
    #[schemars(flatten)]
    scope: Scope,
    #[schemars(flatten)]
    request: R,
}

impl<R: DeserializeOwned> FromContextPart<ToolCallContext<'_, Server>> for Arguments<R> {
    fn from_context_part(context: &mut ToolCallContext<'_, Server>) -> Result<Self, ErrorData> {
        let mut supplied = context.arguments.take().unwrap_or_default();
        context.arguments = Some(["directory", "within"].into_iter().filter_map(|field| supplied.remove_entry(field)).collect());
        let Parameters(scope) = Parameters::from_context_part(context)?;
        context.arguments = Some(supplied);
        let Parameters(request) = Parameters::from_context_part(context)?;
        Ok(Self { scope, request })
    }
}

struct Owner(Server);

impl FromContextPart<ToolCallContext<'_, Server>> for Owner {
    fn from_context_part(context: &mut ToolCallContext<'_, Server>) -> Result<Self, ErrorData> { Ok(Self(context.service.clone())) }
}

#[derive(Deserialize, JsonSchema)]
#[expect(clippy::empty_structs_with_brackets, reason = "A request without arguments reads from an empty object")]
struct Config {}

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
    fn send(&mut self, value: &(impl Serialize + core::fmt::Display)) -> Result<(), DeploymentError> {
        self.0.push(serde_json::to_value(value)?);
        Ok(())
    }
}

impl Values {
    pub(crate) fn into_value(mut self, repeats: bool) -> Option<Value> {
        match self.0.len() {
            0 => None,
            1 if !repeats => self.0.pop(),
            _ => Some(json!({ "results": self.0 })),
        }
    }
}

#[derive(Serialize, JsonSchema)]
struct Streams {
    stdout: Output,
    stderr: Output,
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
    exit_code: Option<u8>,
    signal: Option<i32>,
    stdout: Output,
    stderr: Output,
    input_error: Option<String>,
    wait_error: Option<String>,
    interruption: Option<Interruption>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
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
    fn captured(output: zirbana_terminal::process::Output<Cancel>, (stdout, stderr): (Capture, Capture)) -> Result<Answer, DeploymentError> {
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
        Ok(Answer { result, cancelled: execution.interruption == Some(Interruption::Cancelled), has_evidence: true })
    }
}

#[derive(Serialize)]
struct Failure {
    message: String,
    next: Option<String>,
    partial: Option<Value>,
    cancelled: bool,
    positions: Vec<Position>,
}

#[derive(Serialize)]
struct Position {
    file: String,
    line: NonZero<u32>,
    related: bool,
}

pub(crate) struct Answer {
    pub(crate) result: CallToolResult,
    pub(crate) cancelled: bool,
    has_evidence: bool,
}

impl Answer {
    fn of(value: Option<Value>, answered: Result<(), DeploymentError>) -> Self {
        match answered {
            Ok(()) => Self { result: CallToolResult::structured(value.unwrap_or_else(|| json!({}))), cancelled: false, has_evidence: true },
            Err(error) => Self::failed(&error, value),
        }
    }

    pub(crate) fn failed(error: &DeploymentError, partial: Option<Value>) -> Self {
        let cancelled = error.is_cancelled();
        let has_evidence = partial.is_some();
        let positions = error.positions().into_iter().map(|(position, related)| Position { file: position.0.display().to_string(), line: position.1, related }).collect();
        let next = error.recovery().map(|recovery| {
            let (request, environment) = recovery.request();
            environment.map_or_else(|| tool_name(request), |environment| format!("{} {environment}", tool_name(request)))
        });
        let failure = Failure { message: Report::new(error).to_string(), next, partial, cancelled, positions };
        Self { result: CallToolResult::structured_error(json!(failure)), cancelled, has_evidence }
    }

    pub(crate) fn finish(self, task: &TaskContext) -> Result<CallToolResult, TaskExit> {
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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ROUTES]

pub(crate) fn router() -> ToolRouter<Server> {
    let inspect = || annotations(true, false, true);
    let change = || annotations(false, false, true);
    let replace = || annotations(false, true, true);
    let command = || annotations(false, true, false);
    let create = || annotations(false, false, false);
    ToolRouter::new()
        .with_route(route(tool::<Config>("config", "Evaluate the definition and return its document", inspect()).with_output_schema::<Document>(), ("config", false), config))
        .with_route(request::<Generate>(change(), false))
        .with_route(request::<Plan>(inspect(), false))
        .with_route(request::<Apply>(replace(), true))
        .with_route(request::<Destroy>(inspect(), false))
        .with_route(request::<Carry<Destroy>>(replace(), true))
        .with_route(request::<Rollback>(inspect(), false))
        .with_route(request::<Carry<Rollback>>(replace(), true))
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
        .with_route(route(tool::<Logs>(Logs::NAME, Logs::ABOUT, inspect()).with_output_schema::<Streams>(), (Logs::NAME, false), logs))
        .with_route(route(tool::<Exec>(Exec::NAME, Exec::ABOUT, command()).with_output_schema::<Execution>(), (Exec::NAME, false), async |exec: Exec, run: &mut Run, host: &Host| {
            let mut streams = (capture(), capture());
            Execution::captured(exec.capture(run, host, (&mut streams.0, &mut streams.1)).await?, streams)
        }))
        .with_route(route(tool::<Connect>(Connect::NAME, Connect::ABOUT, command()).with_output_schema::<Execution>(), (Connect::NAME, false), async |connect: Connect, run: &mut Run, host: &Host| {
            let mut streams = (capture(), capture());
            Execution::captured(connect.capture(run, host, (&mut streams.0, &mut streams.1)).await?, streams)
        }))
        .with_route(route(
            tool::<Fixtures>("session-attach", "Exchange fixture requests over a local session held for the input", command()).with_output_schema::<Output>(),
            ("session-attach", false),
            fixtures,
        ))
}

fn request<R: Request + DeserializeOwned + JsonSchema + 'static>(annotations: ToolAnnotations, background: bool) -> ToolRoute<Server> {
    route(tool::<R>(R::NAME, R::ABOUT, annotations), (R::NAME, background), async |request: R, run: &mut Run, host: &Host| {
        let mut values = Values::default();
        let answered = request.answer(run, host, &mut values).await;
        Ok(Answer::of(values.into_value(R::REPEATS), answered))
    })
}

fn route<R: DeserializeOwned + 'static>(
    tool: Tool,
    command: (&'static str, bool),
    work: impl AsyncFnOnce(R, &mut Run, &Host) -> Result<Answer, DeploymentError> + Clone + 'static,
) -> ToolRoute<Server> {
    ToolRoute::new(tool, async move |Owner(server): Owner, context: RequestContext<RoleServer>, Arguments { scope, request }: Arguments<R>| {
        server.call(context, command, scope, async move |run: &mut Run, host: &Host| work(request, run, host).await).await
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

async fn config(_: Config, run: &mut Run, host: &Host) -> Result<Answer, DeploymentError> { defined(run, host, async |_, definition| Ok(Answer::of(Some(definition.value()?), Ok(())))).await }

async fn logs(request: Logs, run: &mut Run, host: &Host) -> Result<Answer, DeploymentError> {
    const LINES: usize = 100;
    let (mut stdout, mut stderr) = (capture(), capture());
    let read = Logs { tail: request.tail.or(Some(LINES)), ..request }.read(run, host, (&mut stdout, &mut stderr)).await;
    let streams = Streams { stdout: Output::text(stdout, None), stderr: Output::text(stderr, None) };
    Ok(Answer::of(Some(serde_json::to_value(streams)?), read))
}

async fn fixtures(Fixtures { stdin }: Fixtures, run: &mut Run, host: &Host) -> Result<Answer, DeploymentError> {
    let holder = zirbana_leases::Process::current().map_err(io::Error::other)?;
    let mut stdout = capture();
    let exchange = tokio::io::join(Cursor::new(stdin.unwrap_or_default().into_bytes()), &mut stdout);
    let attached = run.bounded(async || sessions::attach(&host.home, &host.engine, holder, exchange).await.map_err(DeploymentError::from)).await;
    Ok(Answer::of(Some(serde_json::to_value(Output::documents(stdout))?), attached))
}
