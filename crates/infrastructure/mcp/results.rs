use std::path::Path;

use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use serde::Serialize;
use serde_json::{Value, json};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::requests::{Execution, Failure, OperationResult, ToolCall};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) enum ToolOutcome {
    Complete(CallToolResult),
    Failed { error: DeploymentError, partial: Option<Value> },
}

impl ToolOutcome {
    pub(crate) fn answered(result: impl Serialize) -> Self { Self::Complete(CallToolResult::structured(json!(OperationResult::<_, ToolCall>::Completed { result }))) }

    pub(crate) fn executed(result: Execution) -> Self {
        match result.exit_code {
            Some(0) => Self::answered(result),
            _ => Self::Complete(CallToolResult::structured_error(json!(OperationResult::<_, ToolCall>::Completed { result }))),
        }
    }

    pub(crate) fn into_result(self, directory: Option<&Path>) -> Result<CallToolResult, Box<Failure<Value, ToolCall>>> {
        match self {
            Self::Complete(answer) => Ok(answer),
            Self::Failed { error, partial } => Err(Box::new(failure(&error, partial, directory))),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn failure(error: &DeploymentError, partial: Option<Value>, directory: Option<&Path>) -> Failure<Value, ToolCall> {
    Failure::from_error(error, partial, None).map_next(|call| call.into_tool(directory))
}

pub(crate) fn failed(failure: Box<Failure<Value, ToolCall>>) -> CallToolResult { CallToolResult::structured_error(json!(OperationResult::Failed { failure })) }

pub(crate) fn resource_failure(error: &DeploymentError) -> ErrorData {
    let cause = failure(error, None, None);
    let body = json!(cause);
    ErrorData::internal_error(cause.message, Some(body))
}
