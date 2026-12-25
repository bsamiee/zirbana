use core::iter;
use core::num::NonZero;
use std::error::Report;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use itertools::Itertools;
use rmcp::ErrorData;
use rmcp::handler::server::tool::{ToolCallContext, ToolRoute, ToolRouter};
use rmcp::model::{CallToolResult, ContentBlock, JsonObject, Tool, ToolAnnotations};
use rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;
use schemars::generate::SchemaSettings;
use schemars::transform::{RecursiveTransform, Transform};
use schemars::{JsonSchema, Schema};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zirbana::quantities::Duration;
use zirbana_deployment::requests::{self, Advice, Answers, Command, Effect, Operation, Reply, Request, Streams, Visitor};
use zirbana_deployment::retirement::Selection;
use zirbana_deployment::{Cancel, DeploymentError, FailureClass};
use zirbana_terminal::capture::{Capture, Contents};
use zirbana_terminal::process::ExitStatus;

use crate::server::{Call, Session, hold, release};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [INPUTS]

#[derive(Default, Deserialize, JsonSchema)]
pub(crate) struct Scope {
    #[schemars(description = "Project directory relative to the server root, or an absolute path")]
    pub(crate) directory: Option<PathBuf>,
    #[schemars(description = "Give up after this time. A session that already runs stays")]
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
#[serde(rename_all = "camelCase")]
struct Output {
    value: Value,
    omitted_bytes: usize,
}

impl From<Capture> for Output {
    fn from(capture: Capture) -> Self {
        match capture.finish() {
            Contents::Whole(bytes) => Self { value: Value::String(String::from_utf8_lossy(&bytes).into_owned()), omitted_bytes: 0 },
            Contents::Ends { first, last, omitted } => Self { value: json!({ "first": first, "last": last }), omitted_bytes: omitted },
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
    fn captured(ended: Result<Result<ExitStatus, Cancel>, DeploymentError>, stdout: Capture, stderr: Capture) -> Answer {
        let (exit_code, signal, interruption, failure) = match ended {
            Ok(Ok(ExitStatus::Exited(code))) => (Some(code), None, None, None),
            Ok(Ok(ExitStatus::Signalled(signal))) => (None, Some(signal), None, None),
            Ok(Err(cancel)) => (None, None, Some(cancel.into()), None),
            Err(error) => (None, None, None, Some(error)),
        };
        let execution = Self { exit_code, signal, stdout: stdout.into(), stderr: stderr.into(), interruption };
        let is_written = [&execution.stdout, &execution.stderr].into_iter().any(|stream| stream.value.as_str().is_none_or(|text| !text.is_empty()));
        let value = json!(execution);
        match failure {
            Some(error) => Answer::Failed { error, partial: is_written.then_some(value) },
            None if exit_code == Some(0) => Answer::Complete(CallToolResult::structured(value)),
            None => Answer::Complete(CallToolResult::structured_error(value)),
        }
    }
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct Failure {
    message: String,
    #[schemars(with = "String")]
    class: FailureClass,
    #[schemars(description = "The tool to call next, with its arguments")]
    next: Option<Next>,
    #[schemars(description = "What the operation answered before it failed")]
    partial: Option<Value>,
    cancelled: bool,
    positions: Vec<Position>,
}

impl Failure {
    pub(crate) fn new(error: &DeploymentError, partial: Option<Value>, directory: Option<&Path>) -> Self {
        let positions = error.positions().into_iter().map(|(position, related)| Position { file: position.0.display().to_string(), line: position.1, related }).collect();
        let next = error.advice().map(|Advice { command, environment, selection }| {
            let selected = selection.map(|selection| match selection {
                Selection::Obsolete { data } => ("delete".to_owned(), json!(data)),
                Selection::Workloads => ("workloads".to_owned(), json!(true)),
            });
            let directory = directory.map(|directory| ("directory".to_owned(), json!(directory)));
            Next { name: tool_name(command), arguments: iter::chain([("environment".to_owned(), json!(environment))], selected).chain(directory).collect() }
        });
        Self { message: Report::new(error).to_string(), class: error.class(), next, partial, cancelled: error.is_cancelled(), positions }
    }

    pub(crate) fn into_error_data(self) -> ErrorData {
        let data = json!(self);
        ErrorData::internal_error(self.message, Some(data))
    }
}

#[derive(Serialize, JsonSchema)]
struct Next {
    name: String,
    arguments: JsonObject,
}

#[derive(Serialize, JsonSchema)]
struct Position {
    file: String,
    line: NonZero<u32>,
    related: bool,
}

pub(crate) enum Answer {
    Complete(CallToolResult),
    Failed { error: DeploymentError, partial: Option<Value> },
}

impl Answer {
    pub(crate) fn is_withdrawn(&self) -> bool { matches!(self, Self::Failed { error, partial: None } if error.is_cancelled()) }

    pub(crate) fn into_result(self, directory: Option<&Path>) -> CallToolResult {
        match self {
            Self::Complete(result) => result,
            Self::Failed { error, partial } => CallToolResult::structured_error(json!(Failure::new(&error, partial, directory))),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ROUTES]

pub(crate) fn router() -> ToolRouter<Session> {
    let mut registered = Registered(ToolRouter::new());
    requests::each(&mut registered);
    registered.0
}

struct Registered(ToolRouter<Session>);

impl Visitor for Registered {
    fn request<R: Request>(&mut self) {
        let mut tool = tool::<R>();
        let answering = match R::ANSWERS {
            Answers::Held => {
                let about = format!("End the session `{}` holds for this directory. Its containers stop unless another session of the directory runs", tool.name);
                let hints = ToolAnnotations::new().read_only(false).destructive(false).idempotent(true).open_world(false);
                self.0.add_route(route(Tool::new("down", about, JsonObject::new()).with_input_schema::<Scope>().with_annotations(hints), release));
                tool.description = Some(format!("{}. Answers once they run, follows edits and holds them until `down`, the next call for this directory, or the end of this server", R::ABOUT).into());
                route(tool, hold::<R>)
            }
            Answers::Stated(schema) => route(tool.with_raw_output_schema(or_failure(schema())), answer::<R>),
            Answers::Once | Answers::Each => route(tool, answer::<R>),
        };
        self.0.add_route(answering);
    }

    fn command<C: Command>(&mut self) { self.0.add_route(route(tool::<C>().with_raw_output_schema(or_failure(inlined::<Execution>())), capture::<C>)); }
}

async fn answer<R: Request>(request: R, session: Session, call: Call) -> Answer {
    let mut sent = Values::default();
    let answered = async {
        let (run, host) = session.open(R::NAME, call).await?;
        request.answer(&run, &host, &mut sent).await
    }
    .await;
    let value = match R::ANSWERS {
        Answers::Each => (answered.is_ok() || !sent.0.is_empty()).then(|| json!({ "results": sent.0 })),
        Answers::Once | Answers::Stated(_) | Answers::Held => sent.0.pop(),
    };
    match answered {
        Ok(()) => Answer::Complete(CallToolResult::structured(value.unwrap_or_else(|| json!({})))),
        Err(error) => Answer::Failed { error, partial: value },
    }
}

async fn capture<C: Command>(command: C, session: Session, call: Call) -> Answer {
    let (mut stdout, mut stderr) = (captured(), captured());
    let output = async {
        let (run, host) = session.open(C::NAME, call).await?;
        command.execute(&run, &host, Some(Streams { stdout: &mut stdout, stderr: &mut stderr })).await
    }
    .await;
    Execution::captured(output, stdout, stderr)
}

fn route<Asked: DeserializeOwned + 'static>(tool: Tool, work: impl AsyncFnOnce(Asked, Session, Call) -> Answer + Clone + 'static) -> ToolRoute<Session> {
    let is_read = tool.annotations.as_ref().and_then(|hints| hints.read_only_hint) == Some(true);
    let known = tool.input_schema.get("properties").and_then(Value::as_object).into_iter().flat_map(JsonObject::keys).cloned().collect::<Rc<[_]>>();
    ToolRoute::new_dyn(tool, move |context: ToolCallContext<'_, Session>| {
        let (work, known) = (work.clone(), known.clone());
        Box::pin(async move {
            let (scope, request) = match read(&context.name, &known, context.arguments.unwrap_or_default()) {
                Ok(asked) => asked,
                Err(refused) => return Ok(CallToolResult::error(vec![ContentBlock::text(refused)]).into()),
            };
            context.service.call(context.request_context, is_read, scope, Box::new(move |session, call| Box::pin(work(request, session, call)))).await
        })
    })
}

fn read<Asked: DeserializeOwned>(tool: &str, known: &[String], mut supplied: JsonObject) -> Result<(Scope, Asked), String> {
    fn decoded<T: DeserializeOwned>(fields: JsonObject) -> Result<T, String> { serde_path_to_error::deserialize(Value::Object(fields)).map_err(|refused| refused.to_string()) }
    let taken = known.iter().format_with(", ", |name, out| out(&format_args!("`{name}`")));
    supplied.keys().find(|name| !known.contains(name)).map_or(Ok(()), |unknown| Err(format!("`{tool}` takes no `{unknown}`. It takes {taken}")))?;
    let shared = ["directory", "within"].into_iter().filter_map(|field| supplied.remove_entry(field)).collect();
    Ok((decoded(shared)?, decoded(supplied)?))
}

fn tool<O: Operation>() -> Tool {
    let annotations = ToolAnnotations::new()
        .read_only(O::EFFECT.is_read())
        .destructive(matches!(O::EFFECT, Effect::Replace | Effect::Run))
        .idempotent(!matches!(O::EFFECT, Effect::Create | Effect::Run))
        .open_world(O::EFFECT != Effect::ReadLocal);
    let mut tool = Tool::new_with_raw(tool_name(O::NAME), Some(O::ABOUT.into()), JsonObject::new()).with_input_schema::<Arguments<O>>().with_annotations(annotations);
    let command = O::augment_args(clap::Command::default());
    let mut schema = Schema::from(Arc::unwrap_or_clone(tool.input_schema));
    RecursiveTransform(|level: &mut Schema| describe(&command, level)).transform(&mut schema);
    tool.input_schema = Arc::new(schema.ensure_object().clone());
    tool
}

fn inlined<T: JsonSchema>() -> Schema {
    let settings = SchemaSettings::draft2020_12().for_serialize().with(|settings| {
        settings.inline_subschemas = true;
        settings.meta_schema = None;
    });
    settings.into_generator().into_root_schema_for::<T>()
}

fn or_failure(mut answer: Schema) -> Arc<JsonObject> {
    let shared = ["$schema", "$defs"].into_iter().filter_map(|name| Some((name.to_owned(), answer.remove(name)?))).collect::<Vec<_>>();
    let either = [("type", json!("object")), ("anyOf", json!([answer, inlined::<Failure>()]))].map(|(name, value)| (name.to_owned(), value));
    Arc::new(shared.into_iter().chain(either).collect())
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

fn tool_name(request: &str) -> String { request.replace(' ', "-") }

// --- [CAPTURES]

const fn captured() -> Capture {
    const ESCAPED: usize = r"\u0000".len() + r"\\u0000".len();
    const LIMIT: NonZero<usize> = NonZero::new(DEFAULT_MAX_LINE_LENGTH / (4 * ESCAPED).next_power_of_two()).unwrap();
    Capture::new(LIMIT)
}
