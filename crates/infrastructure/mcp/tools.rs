use core::{mem, num::NonZero};
use std::{path::PathBuf, rc::Rc, sync::Arc};

use itertools::Itertools;
use rmcp::handler::server::tool::{ToolCallContext, ToolRoute, ToolRouter};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;
use schemars::generate::SchemaSettings;
use schemars::transform::{RecursiveTransform, Transform};
use schemars::{JsonSchema, Schema};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use zirbana::quantities::Duration;
use zirbana_deployment::FailureClass;
use zirbana_deployment::requests::{self, Answers, Command, Effect, Execution, Failure, Operation, OperationResult, Request, Streams, Visitor};
use zirbana_terminal::capture::Capture;

use crate::results::{ToolOutcome, failed};
use crate::server::{Call, Connection, Stopped};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ARGUMENTS]

#[derive(Default, Deserialize, JsonSchema)]
pub(crate) struct Scope {
    #[schemars(description = "Project directory relative to the server root, or an absolute path")]
    pub(crate) directory: Option<PathBuf>,
    #[schemars(description = "Give up after this time. A session that already runs stays")]
    pub(crate) within: Option<Duration>,
}

#[derive(JsonSchema)]
#[schemars(deny_unknown_fields)]
struct Arguments<Input> {
    #[schemars(flatten)]
    scope: Scope,
    #[schemars(flatten)]
    request: Input,
}

impl<Input: DeserializeOwned> Arguments<Input> {
    fn decode(tool: &str, properties: &[String], mut arguments: JsonObject) -> Result<Self, String> {
        fn deserialize<T: DeserializeOwned>(fields: JsonObject) -> Result<T, String> { serde_path_to_error::deserialize(Value::Object(fields)).map_err(|error| error.to_string()) }

        arguments.keys().find(|name| !properties.contains(name)).map_or(Ok(()), |unknown| {
            let known = properties.iter().format_with(", ", |name, out| out(&format_args!("`{name}`")));
            Err(format!("`{tool}` takes no `{unknown}`. It takes {known}"))
        })?;
        let scope = ["directory", "within"].into_iter().filter_map(|field| arguments.remove_entry(field)).collect();
        Ok(Self { scope: deserialize(scope)?, request: deserialize(arguments)? })
    }
}

// --- [REGISTRATION]

struct ToolRegistration(ToolRouter<Connection>);

impl Visitor for ToolRegistration {
    fn request<R: Request>(&mut self) {
        let mut tool = tool::<R>();
        let answering = match R::ANSWERS {
            Answers::Held => {
                let about = format!("End the session `{}` holds for this directory. Its containers stop unless another session of the directory runs", tool.name);
                let hints = ToolAnnotations::new().read_only(false).destructive(false).idempotent(true).open_world(false);
                let down = Tool::new("down", about, JsonObject::new()).with_input_schema::<Scope>().with_raw_output_schema(output::<Stopped>()).with_annotations(hints);
                self.0.add_route(route(down, Connection::stop_session));
                tool.description = Some(format!("{}. Answers once they run, follows edits and holds them until `down`, the next call for this directory, or the end of this server", R::ABOUT).into());
                route(tool, Connection::start_session::<R>)
            }
            Answers::Once | Answers::Each => route(tool, run_request::<R>),
        };
        self.0.add_route(answering);
    }

    fn command<C: Command>(&mut self) { self.0.add_route(route(tool::<C>(), run_command::<C>)); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CALLS]

async fn run_request<R: Request>(connection: Connection, call: Call, request: R) -> ToolOutcome {
    match connection.prepare_run(R::NAME, request.project(), call).await {
        Ok((run, host)) => requests::invoke(request, &run, &host).await.map_or_else(|(error, partial)| ToolOutcome::Failed { error: *error, partial }, ToolOutcome::answered),
        Err(error) => ToolOutcome::Failed { error, partial: None },
    }
}

async fn run_command<C: Command>(connection: Connection, call: Call, command: C) -> ToolOutcome {
    let (mut stdout, mut stderr) = (capture(), capture());
    let output = async {
        let (run, host) = connection.prepare_run(C::NAME, command.project(), call).await?;
        command.execute(&run, &host, Some(Streams { stdout: &mut stdout, stderr: &mut stderr })).await
    }
    .await;
    let (execution, failure) = Execution::collect(output, stdout, stderr);
    match failure {
        Some(error) => ToolOutcome::Failed { error, partial: execution.has_output().then(|| json!(execution)) },
        None => ToolOutcome::Complete { result: json!(execution), unsuccessful: execution.exit_code != Some(0) },
    }
}

fn route<Input: DeserializeOwned + 'static>(tool: Tool, work: impl AsyncFnOnce(Connection, Call, Input) -> ToolOutcome + Clone + 'static) -> ToolRoute<Connection> {
    let read_only = tool.annotations.as_ref().and_then(|hints| hints.read_only_hint);
    let known = tool.input_schema.get("properties").and_then(Value::as_object).into_iter().flat_map(JsonObject::keys).cloned().collect::<Rc<[_]>>();
    ToolRoute::new_dyn(tool, move |context: ToolCallContext<'_, Connection>| {
        let (work, known) = (work.clone(), known.clone());
        Box::pin(async move {
            let Arguments { scope, request } = match Arguments::decode(&context.name, &known, context.arguments.unwrap_or_default()) {
                Ok(asked) => asked,
                Err(refused) => return Ok(failed(Box::new(Failure::diagnostic(FailureClass::Refused, refused))).into()),
            };
            context.service.call(context.request_context, read_only, scope, move |connection, call| Box::pin(work(connection, call, request))).await
        })
    })
}

// --- [SCHEMAS]

pub(crate) fn tool_name(request: &str) -> String { request.replace(' ', "-") }

fn tool<O: Operation>() -> Tool {
    let annotations = ToolAnnotations::new()
        .read_only(O::EFFECT == Effect::Read)
        .destructive(matches!(O::EFFECT, Effect::Replace | Effect::Run))
        .idempotent(!matches!(O::EFFECT, Effect::Create | Effect::Run))
        .open_world(true);
    let mut tool = Tool::new_with_raw(tool_name(O::NAME), Some(O::ABOUT.into()), JsonObject::new())
        .with_input_schema::<Arguments<O>>()
        .with_raw_output_schema(output::<O::Output>())
        .with_annotations(annotations);
    let command = O::augment_args(clap::Command::default());
    let mut schema = Schema::from(Arc::unwrap_or_clone(tool.input_schema));
    RecursiveTransform(|level: &mut Schema| describe(&command, level)).transform(&mut schema);
    tool.input_schema = Arc::new(mem::take(schema.ensure_object()));
    tool
}

fn output<T: JsonSchema>() -> Arc<JsonObject> {
    let mut schema = SchemaSettings::draft2020_12().for_serialize().into_generator().into_root_schema_for::<OperationResult<T>>();
    let fields = schema.ensure_object();
    fields.insert("type".to_owned(), json!("object"));
    Arc::new(mem::take(fields))
}

fn describe(command: &clap::Command, schema: &mut Schema) {
    let properties = schema.get_mut("properties").and_then(Value::as_object_mut);
    properties.into_iter().flatten().filter_map(|(name, property)| Some((name, property.as_object_mut()?))).for_each(|(name, property)| {
        let argument = command.get_arguments().find(|argument| argument.get_id().as_str().replace('_', "").eq_ignore_ascii_case(name));
        argument.and_then(clap::Arg::get_help).into_iter().for_each(|help| _ = property.entry("description").or_insert_with(|| help.to_string().into()));
    });
}

// --- [CAPTURES]

const fn capture() -> Capture {
    const ESCAPED: usize = r"\u0000".len() + r"\\u0000".len();
    const LIMIT: NonZero<usize> = NonZero::new(DEFAULT_MAX_LINE_LENGTH / (4 * ESCAPED).next_power_of_two()).unwrap();
    Capture::new(LIMIT)
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(crate) fn router() -> ToolRouter<Connection> {
    let mut registration = ToolRegistration(ToolRouter::new());
    requests::each(&mut registration);
    registration.0
}
