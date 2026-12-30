use core::mem;
use std::sync::Arc;

use itertools::Itertools;
use rmcp::handler::server::tool::{ToolCallContext, ToolRoute, ToolRouter};
use rmcp::model::{CallToolResult, JsonObject, Tool, ToolAnnotations};
use schemars::{JsonSchema, Schema};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use zirbana_deployment::Failure;
use zirbana_deployment::requests::{self, Answer, Effect, Kind, Operation, OperationResult, Request, Visitor};

use crate::calls::{Call, failed, failure};
use crate::server::Connection;
use crate::sessions::Stopped;

// --- [VALUES] --------------------------------------------------------------------------

const DOWN: &str = "down";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ARGUMENTS]

#[expect(clippy::empty_structs_with_brackets, reason = "Tool arguments decode from a JSON object, which a unit struct refuses")]
#[derive(Deserialize, JsonSchema, clap::Args)]
struct Down {}

// --- [REGISTRATION]

#[derive(Default)]
struct Tools {
    router: ToolRouter<Connection>,
    watched: Vec<&'static str>,
}

impl Visitor for Tools {
    fn operation<O: Operation>(&mut self) {
        let tool = tool::<O>();
        self.router.add_route(match <O::Answer<'static> as Answer>::KIND {
            Kind::Single | Kind::List | Kind::Process => route(tool, async |connection: Connection, call, operation: O| connection.perform(operation, call).await),
            Kind::Watch { .. } => {
                self.watched.push(O::ID);
                let mut tool = tool;
                let about = format!("{}. Answers once it runs and goes on until `{DOWN}`, the next call for this directory, or the end of this server", O::ABOUT);
                tool.description = Some(about.into());
                route(tool, async |connection: Connection, call, operation: O| connection.start(operation, call).await)
            }
        });
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn route<Input: clap::Args + DeserializeOwned + JsonSchema + 'static>(
    tool: Tool,
    work: impl AsyncFnOnce(Connection, Call, Input) -> Result<CallToolResult, Box<Failure<Value>>> + Clone + 'static,
) -> ToolRoute<Connection> {
    ToolRoute::new_dyn(tool, move |context: ToolCallContext<'_, Connection>| {
        let work = work.clone();
        Box::pin(async move {
            let Request { place, input } = match Request::read(context.arguments.unwrap_or_default()) {
                Ok(request) => request,
                Err(refused) => return Ok(failed(failure(&refused, None, None)).into()),
            };
            context.service.call(context.request_context, place, move |connection, call| Box::pin(work(connection, call, input))).await
        })
    })
}

// --- [SCHEMAS]

fn tool<O: Operation>() -> Tool {
    let annotations = ToolAnnotations::new()
        .read_only(O::EFFECT == Effect::Read)
        .destructive(matches!(O::EFFECT, Effect::Replace | Effect::Run))
        .idempotent(!matches!(O::EFFECT, Effect::Create | Effect::Run))
        .open_world(true);
    let mut tool = Tool::new_with_raw(O::ID, Some(O::ABOUT.into()), JsonObject::new())
        .with_input_schema::<Request<O>>()
        .with_output_schema::<OperationResult<<O::Answer<'static> as Answer>::Output>>()
        .with_annotations(annotations);
    let mut schema = Schema::from(Arc::unwrap_or_clone(tool.input_schema));
    Request::<O>::describe(&mut schema);
    tool.input_schema = Arc::new(mem::take(schema.ensure_object()));
    tool
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(crate) fn router() -> ToolRouter<Connection> {
    let mut tools = Tools::default();
    requests::each(&mut tools);
    let Tools { router, watched } = tools;
    let held = watched.iter().format_with(" and ", |operation, out| out(&format_args!("`{operation}`")));
    let about = format!("End what {held} hold for this directory. Containers stop unless another session of the directory runs");
    let hints = ToolAnnotations::new().read_only(false).destructive(false).idempotent(true).open_world(false);
    let down = Tool::new(DOWN, about, JsonObject::new()).with_input_schema::<Request<Down>>().with_output_schema::<OperationResult<Stopped>>().with_annotations(hints);
    router.with_route(route(down, async |connection: Connection, call, Down {}| connection.stop(call).await))
}
