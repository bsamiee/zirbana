use core::mem;
use std::sync::Arc;

use itertools::Itertools;
use rmcp::handler::server::tool::{ToolCallContext, ToolRoute, ToolRouter};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use schemars::{JsonSchema, Schema};
use serde::de::DeserializeOwned;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::requests::{self, Effect, Invocation, Kind, Operation, OperationResult, Request, Visitor};

use crate::calls::{capture, tool_result};
use crate::server::Connection;
use crate::sessions::{Down, Stopped};

// --- [VALUES] --------------------------------------------------------------------------

const DOWN: &str = "down";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
struct Tools {
    router: ToolRouter<Connection>,
    watched: Vec<&'static str>,
}

impl Visitor for Tools {
    fn operation<O: Operation>(&mut self) {
        let tool = tool::<O>();
        self.router.add_route(match O::KIND {
            Kind::Single | Kind::List | Kind::Process => route(tool, O::NAME, async |_, request: Request<O>, run, host| request.invoke(run, &host, capture).await),
            Kind::Watch { .. } => {
                self.watched.push(O::ID);
                let mut tool = tool;
                let about = format!("{}. Answers once it runs and goes on until `{DOWN}`, the next call for this directory, or the end of this server", O::ABOUT);
                tool.description = Some(about.into());
                route(tool, O::NAME, async |connection: Connection, request: Request<O>, run, host| connection.start(request, run, host).await)
            }
        });
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn route<Input: clap::Args + DeserializeOwned + JsonSchema + 'static>(
    tool: Tool,
    command: &'static str,
    work: impl AsyncFnOnce(Connection, Request<Input>, Run, Host) -> Invocation + Clone + 'static,
) -> ToolRoute<Connection> {
    ToolRoute::new_dyn(tool, move |context: ToolCallContext<'_, Connection>| {
        let work = work.clone();
        Box::pin(async move {
            match Request::read(context.arguments.unwrap_or_default()) {
                Ok(request) => context.service.call(context.request_context, command, request, work).await,
                Err(refused) => Ok(tool_result(&refused.into()).into()),
            }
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
    let mut tool =
        Tool::new_with_raw(O::ID, Some(O::ABOUT.into()), JsonObject::new()).with_input_schema::<Request<O>>().with_output_schema::<OperationResult<O::Output>>().with_annotations(annotations);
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
    router.with_route(route(down, DOWN, async |connection: Connection, request, run, host| connection.stop(request, run, host).await))
}
