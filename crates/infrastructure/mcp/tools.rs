use rmcp::handler::server::tool::{ToolCallContext, ToolRoute, ToolRouter};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::requests::{self, Effect, Invocation, Kind, Operation, OperationResult, Request, Visitor};

use crate::calls::{capture, tool_result};
use crate::server::Connection;
use crate::sessions::{Down, Stopped};

// --- [VALUES] --------------------------------------------------------------------------

const DOWN: &str = "down";

// --- [TYPES] ---------------------------------------------------------------------------

struct Tools(ToolRouter<Connection>);

impl Visitor for Tools {
    fn operation<O: Operation>(&mut self) {
        let hints = ToolAnnotations::new()
            .read_only(O::EFFECT == Effect::Read)
            .destructive(matches!(O::EFFECT, Effect::Replace | Effect::Run))
            .idempotent(!matches!(O::EFFECT, Effect::Create | Effect::Run))
            .open_world(true);
        self.0.add_route(match O::KIND {
            Kind::Single | Kind::List | Kind::Process => route::<O, O::Output>([O::ID, O::NAME], O::ABOUT.to_owned(), hints, async |_, request, run, host| request.invoke(run, &host, capture).await),
            Kind::Watch { .. } => {
                let about = format!("{}. Answers once it runs and goes on until `{DOWN}`, the next call for this directory, or the end of this server", O::ABOUT);
                route::<O, O::Output>([O::ID, O::NAME], about, hints, async |connection, request, run, host| connection.start(request, run, host).await)
            }
        });
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn route<Input: DeserializeOwned + JsonSchema + 'static, Output: JsonSchema + 'static>(
    [id, command]: [&'static str; 2],
    about: String,
    hints: ToolAnnotations,
    work: impl AsyncFnOnce(Connection, Request<Input>, Run, Host) -> Invocation + Clone + 'static,
) -> ToolRoute<Connection> {
    let tool = Tool::new(id, about, JsonObject::new()).with_input_schema::<Request<Input>>().with_output_schema::<OperationResult<Output>>().with_annotations(hints);
    ToolRoute::new_dyn(tool, move |context: ToolCallContext<'_, Connection>| {
        let work = work.clone();
        Box::pin(async move {
            match Request::read(context.arguments.unwrap_or_default()) {
                Ok(request) => context.service.call(context.request_context, command, request, work).await,
                Err(refused) => Ok(tool_result(refused.into()).into()),
            }
        })
    })
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(crate) fn router() -> ToolRouter<Connection> {
    let mut tools = Tools(ToolRouter::default());
    requests::each(&mut tools);
    let about = "End what `up` and others hold for this directory. Containers stop unless another session of the directory runs";
    let hints = ToolAnnotations::new().read_only(false).destructive(false).idempotent(true).open_world(false);
    tools.0.with_route(route::<Down, Stopped>([DOWN; 2], about.to_owned(), hints, async |connection, request, run, host| connection.stop(request, run, host).await))
}
