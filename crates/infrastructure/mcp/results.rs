use std::path::Path;

use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::requests::{Failure, OperationResult};

use crate::tools::tool_name;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) enum ToolOutcome {
    Complete { result: Value, unsuccessful: bool },
    Failed { error: DeploymentError, partial: Option<Value> },
}

impl ToolOutcome {
    pub(crate) const fn answered(result: Value) -> Self { Self::Complete { result, unsuccessful: false } }

    pub(crate) fn into_result(self, directory: Option<&Path>) -> Result<CallToolResult, Box<Failure<Value>>> {
        match self {
            Self::Complete { result, unsuccessful: false } => Ok(CallToolResult::structured(json!(OperationResult::Completed { result }))),
            Self::Complete { result, unsuccessful: true } => Ok(CallToolResult::structured_error(json!(OperationResult::Completed { result }))),
            Self::Failed { error, partial } => Err(Box::new(failure(&error, partial, directory))),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn failed(failure: Box<Failure<Value>>) -> CallToolResult { CallToolResult::structured_error(json!(OperationResult::Failed { failure })) }

pub(crate) fn failure(error: &DeploymentError, partial: Option<Value>, directory: Option<&Path>) -> Failure<Value> {
    let mut failure = Failure::from_error(error, partial, directory);
    failure.next.iter_mut().for_each(|call| {
        call.name = tool_name(&call.name);
        call.arguments.directory = call.directory.take();
    });
    failure
}

pub(crate) fn resource_failure(error: &DeploymentError) -> ErrorData {
    let failure = failure(error, None, None);
    let details = json!(failure);
    ErrorData::internal_error(failure.message, Some(details))
}
