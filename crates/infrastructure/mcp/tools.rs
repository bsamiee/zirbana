use core::iter;
use core::num::NonZero;
use std::error::Report;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::LocalBoxFuture;
use rmcp::ErrorData;
use rmcp::handler::server::common::FromContextPart;
use rmcp::handler::server::tool::{ToolCallContext, ToolRoute, ToolRouter};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolRequestParams, CallToolResult, EmptyObject, JsonObject, Tool, ToolAnnotations};
use rmcp::task_manager::{TaskContext, TaskExit};
use rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;
use schemars::transform::{RecursiveTransform, Transform};
use schemars::{JsonSchema, Schema};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zirbana::project::Document;
use zirbana::quantities::Duration;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::requests::{self, Connect, Effect, Exec, FailureClass, Logs, Reply, Request, Visitor, defined};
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
#[expect(dead_code, reason = "The schema reads both parts and no code builds them")]
struct Arguments<R> {
    #[schemars(flatten)]
    scope: Scope,
    #[schemars(flatten)]
    request: R,
}

impl FromContextPart<ToolCallContext<'_, Session>> for Scope {
    fn from_context_part(context: &mut ToolCallContext<'_, Session>) -> Result<Self, ErrorData> {
        let mut supplied = context.arguments.take().unwrap_or_default();
        context.arguments = Some(["directory", "within"].into_iter().filter_map(|field| supplied.remove_entry(field)).collect());
        let Parameters(scope) = Parameters::from_context_part(context)?;
        context.arguments = Some(supplied);
        Ok(scope)
    }
}

pub(crate) struct Call {
    pub(crate) scope: Scope,
    pub(crate) work: Box<dyn for<'run> FnOnce(&'run Run, &'run Host) -> LocalBoxFuture<'run, Result<Answer, DeploymentError>>>,
}

// --- [OUTPUTS]

#[derive(Default)]
struct Values(Vec<Value>);

impl Reply for Values {
    fn send(&mut self, value: &dyn requests::Answer) -> Result<(), DeploymentError> {
        self.0.push(serde_json::to_value(value)?);
        Ok(())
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
        let next = error.recovery().map(|(recovery, environment)| {
            let request = CallToolRequestParams::new(tool_name(recovery.request()));
            match environment {
                Some(environment) => {
                    let contested = error.contested().map(|address| ("addresses".to_owned(), json!([address])));
                    request.with_arguments(iter::once(("environment".to_owned(), json!(environment))).chain(contested).collect())
                }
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
    let mut registered = Registered(
        ToolRouter::new()
            .with_route(route(plain::<EmptyObject>("config", "Evaluate the definition and return its document", Effect::Read).with_output_schema::<Document>(), "config", config))
            .with_route(route(tool::<Logs>(Logs::NAME, Logs::ABOUT, Effect::Read).with_output_schema::<Streams>(), Logs::NAME, logs))
            .with_route(command::<Exec>(Exec::NAME, Exec::ABOUT, async |exec, run, host, streams| exec.capture(run, host, streams).await))
            .with_route(command::<Connect>(Connect::NAME, Connect::ABOUT, async |connect, run, host, streams| connect.capture(run, host, streams).await)),
    );
    requests::each(&mut registered);
    registered.0
}

struct Registered(ToolRouter<Session>);

impl Visitor for Registered {
    fn visit<R: Request>(&mut self) { self.0.add_route(route(tool::<R>(R::NAME, R::ABOUT, R::EFFECT), R::NAME, answer::<R>)); }
}

async fn answer<R: Request>(request: R, run: &Run, host: &Host) -> Result<Answer, DeploymentError> {
    let mut values = Values::default();
    let answered = requests::answer(request, run, host, &mut values).await;
    let Values(mut sent) = values;
    let value = if R::REPEATS { (answered.is_ok() || !sent.is_empty()).then(|| json!({ "results": sent })) } else { sent.pop() };
    Ok(Answer::of(value, answered))
}

fn command<R: DeserializeOwned + JsonSchema + clap::Args + 'static>(
    name: &'static str,
    about: &'static str,
    capture: impl AsyncFnOnce(R, &Run, &Host, (&mut Capture, &mut Capture)) -> Result<zirbana_terminal::process::Output<Cancel>, DeploymentError> + Clone + 'static,
) -> ToolRoute<Session> {
    route(tool::<R>(name, about, Effect::Run).with_output_schema::<Execution>(), name, async move |request: R, run: &Run, host: &Host| {
        let mut streams = (captured(), captured());
        Execution::captured(capture(request, run, host, (&mut streams.0, &mut streams.1)).await, streams)
    })
}

fn route<R: DeserializeOwned + 'static>(tool: Tool, command: &'static str, work: impl AsyncFnOnce(R, &Run, &Host) -> Result<Answer, DeploymentError> + Clone + 'static) -> ToolRoute<Session> {
    let background = !tool.annotations.as_ref().and_then(|hints| hints.read_only_hint).unwrap_or_default();
    ToolRoute::new_dyn(tool, move |mut context| {
        let work = work.clone();
        let call = Scope::from_context_part(&mut context).and_then(|scope| {
            let Parameters(request) = Parameters::from_context_part(&mut context)?;
            Ok(Call { scope, work: Box::new(move |run, host| Box::pin(work(request, run, host))) })
        });
        Box::pin(context.service.call(context.request_context, (command, background), call))
    })
}

fn tool<R: JsonSchema + clap::Args + 'static>(name: &'static str, about: &'static str, effect: Effect) -> Tool {
    let mut tool = plain::<R>(name, about, effect);
    let command = R::augment_args(clap::Command::default());
    let mut schema = Schema::from(Arc::unwrap_or_clone(tool.input_schema));
    RecursiveTransform(|level: &mut Schema| describe(&command, level)).transform(&mut schema);
    tool.input_schema = Arc::new(schema.ensure_object().clone());
    tool
}

fn describe(command: &clap::Command, schema: &mut Schema) {
    let properties = schema.get_mut("properties").and_then(Value::as_object_mut);
    properties.into_iter().flatten().filter_map(|(name, property)| Some((name, property.as_object_mut()?))).for_each(|(name, property)| {
        let argument = command.get_arguments().find(|argument| argument.get_id().as_str().replace('_', "").eq_ignore_ascii_case(name));
        if let Some(help) = argument.and_then(clap::Arg::get_help) {
            property.entry("description").or_insert_with(|| help.to_string().into());
        }
    });
}

fn plain<R: JsonSchema + 'static>(name: &'static str, about: &'static str, effect: Effect) -> Tool {
    let annotations = ToolAnnotations::new()
        .read_only(matches!(effect, Effect::Read | Effect::ReadLocal))
        .destructive(matches!(effect, Effect::Replace | Effect::Run))
        .idempotent(!matches!(effect, Effect::Create | Effect::Run))
        .open_world(effect != Effect::ReadLocal);
    Tool::new_with_raw(tool_name(name), Some(about.into()), JsonObject::new()).with_input_schema::<Arguments<R>>().with_annotations(annotations)
}

fn tool_name(request: &str) -> String { request.replace(' ', "-") }

// --- [CAPTURES]

const fn captured() -> Capture {
    const ESCAPED: usize = r"\u0000".len() + r"\\u0000".len();
    const LIMIT: NonZero<usize> = NonZero::new(DEFAULT_MAX_LINE_LENGTH / (4 * ESCAPED).next_power_of_two()).unwrap();
    Capture::new(LIMIT)
}

async fn config(_: EmptyObject, run: &Run, host: &Host) -> Result<Answer, DeploymentError> { defined(run, host, async |_, definition| Ok(Answer::of(Some(definition.value()?), Ok(())))).await }

async fn logs(request: Logs, run: &Run, host: &Host) -> Result<Answer, DeploymentError> {
    const LINES: usize = 100;
    let (mut stdout, mut stderr) = (captured(), captured());
    let read = Logs { tail: request.tail.or(Some(LINES)), ..request }.read(run, host, (&mut stdout, &mut stderr)).await;
    let streams = Streams::captured((stdout, stderr));
    Ok(Answer::of(Some(serde_json::to_value(streams)?), read))
}
