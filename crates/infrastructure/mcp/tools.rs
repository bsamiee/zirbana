use core::{mem, num::NonZero};
use std::{path::PathBuf, sync::Arc};

use itertools::Itertools;
use rmcp::handler::server::tool::{ToolCallContext, ToolRoute, ToolRouter};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;
use schemars::transform::{RecursiveTransform, Transform};
use schemars::{JsonSchema, Schema};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use zirbana::quantities::Duration;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::releases::runs::RunReport;
use zirbana_deployment::requests::{self, Answers, Command, Effect, Failure, Operation, OperationResult, Request, ToolCall, Visitor};
use zirbana_deployment::{DeploymentError, FailureClass};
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
    #[schemars(description = "Compiled definition to use in place of the directory's own, as `config` returns it. Its paths start in the directory, and `next` does not repeat it")]
    pub(crate) definition: Option<JsonObject>,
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
    fn decode(tool: &str, schema: &JsonObject, mut arguments: JsonObject) -> Result<Self, String> {
        fn deserialize<T: DeserializeOwned>(fields: JsonObject) -> Result<T, String> { serde_path_to_error::deserialize(Value::Object(fields)).map_err(|error| error.to_string()) }

        let properties = schema.get("properties").and_then(Value::as_object);
        arguments.keys().find(|name| properties.is_none_or(|known| !known.contains_key(*name))).map_or(Ok(()), |unknown| {
            let known = properties.into_iter().flat_map(JsonObject::keys).format_with(", ", |name, out| out(&format_args!("`{name}`")));
            Err(format!("`{tool}` takes no `{unknown}`. It takes {known}"))
        })?;
        let scope = ["directory", "within", "definition"].into_iter().filter_map(|field| arguments.remove_entry(field)).collect();
        Ok(Self { scope: deserialize(scope)?, request: deserialize(arguments)? })
    }
}

// --- [REGISTRATION]

struct ToolRegistration(ToolRouter<Connection>);

impl Visitor for ToolRegistration {
    fn request<R: Request>(&mut self) {
        let mut tool = tool::<R, R::Output>();
        let answering = match R::ANSWERS {
            Answers::Held => {
                let about = format!("End the session `{}` holds for this directory. Its containers stop unless another session of the directory runs", tool.name);
                let hints = ToolAnnotations::new().read_only(false).destructive(false).idempotent(true).open_world(false);
                let down = Tool::new("down", about, JsonObject::new()).with_input_schema::<Scope>().with_output_schema::<OperationResult<Stopped, ToolCall>>().with_annotations(hints);
                self.0.add_route(route(down, Connection::stop_session));
                tool.description = Some(format!("{}. Answers once they run, follows edits and holds them until `down`, the next call for this directory, or the end of this server", R::ABOUT).into());
                route(tool, Connection::start_session)
            }
            Answers::Once | Answers::Each => operation(tool, async |request: R, run, host, _| {
                requests::invoke(request, &run, &host).await.map_or_else(|(error, partial)| ToolOutcome::Failed { error: *error, partial }, ToolOutcome::answered)
            }),
        };
        self.0.add_route(answering);
    }

    fn run<R: Request<Output = RunReport>>(&mut self, handler: impl AsyncFnOnce(R, &Run, &Host) -> Result<RunReport, DeploymentError> + Clone + 'static) {
        self.0.add_route(operation(tool::<R, RunReport<ToolCall>>(), async move |request: R, run, host, directory| match handler(request, &run, &host).await {
            Ok(report) => ToolOutcome::answered(report.map_next(|call| call.into_tool(directory.as_deref()))),
            Err(error) => ToolOutcome::Failed { error, partial: None },
        }));
    }

    fn command<C: Command>(&mut self) {
        self.0.add_route(operation(tool::<C, C::Output>(), async |command: C, run, host, _| match command.capture(&run, &host, capture).await {
            Ok(execution) => ToolOutcome::executed(execution),
            Err((error, partial)) => ToolOutcome::Failed { error: *error, partial: partial.map(|execution| json!(execution)) },
        }));
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CALLS]

fn operation<O: Operation>(tool: Tool, work: impl AsyncFnOnce(O, Run, Host, Option<PathBuf>) -> ToolOutcome + Clone + 'static) -> ToolRoute<Connection> {
    route(tool, async move |connection, call, operation: O| match connection.prepare_run(O::NAME, operation.project(), call).await {
        Ok((run, host, directory)) => work(operation, run, host, directory).await,
        Err(error) => ToolOutcome::Failed { error, partial: None },
    })
}

fn route<Input: DeserializeOwned + 'static>(tool: Tool, work: impl AsyncFnOnce(Connection, Call, Input) -> ToolOutcome + Clone + 'static) -> ToolRoute<Connection> {
    let read_only = tool.annotations.as_ref().and_then(|hints| hints.read_only_hint);
    let schema = Arc::clone(&tool.input_schema);
    ToolRoute::new_dyn(tool, move |context: ToolCallContext<'_, Connection>| {
        let (work, schema) = (work.clone(), Arc::clone(&schema));
        Box::pin(async move {
            let Arguments { scope, request } = match Arguments::decode(&context.name, &schema, context.arguments.unwrap_or_default()) {
                Ok(asked) => asked,
                Err(refused) => return Ok(failed(Box::new(Failure::diagnostic(FailureClass::Refused, refused))).into()),
            };
            context.service.call(context.request_context, read_only, scope, move |connection, call| Box::pin(work(connection, call, request))).await
        })
    })
}

// --- [SCHEMAS]

fn tool<O: Operation, Output: JsonSchema + 'static>() -> Tool {
    let annotations = ToolAnnotations::new()
        .read_only(O::EFFECT == Effect::Read)
        .destructive(matches!(O::EFFECT, Effect::Replace | Effect::Run))
        .idempotent(!matches!(O::EFFECT, Effect::Create | Effect::Run))
        .open_world(true);
    let mut tool = Tool::new_with_raw(O::NAME.replace(' ', "-"), Some(O::ABOUT.into()), JsonObject::new())
        .with_input_schema::<Arguments<O>>()
        .with_output_schema::<OperationResult<Output, ToolCall>>()
        .with_annotations(annotations);
    let command = O::augment_args(clap::Command::default());
    let mut schema = Schema::from(Arc::unwrap_or_clone(tool.input_schema));
    RecursiveTransform(|level: &mut Schema| describe(&command, level)).transform(&mut schema);
    tool.input_schema = Arc::new(mem::take(schema.ensure_object()));
    tool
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
