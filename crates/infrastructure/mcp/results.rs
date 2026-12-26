use core::{iter, num::NonZero};
use std::{error::Report, path::Path};

use rmcp::ErrorData;
use rmcp::model::{CallToolResult, JsonObject};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Value, json};
use zirbana_deployment::{Cancel, DeploymentError, FailureClass, requests::Advice, retirement::Selection};
use zirbana_terminal::capture::{Capture, Contents};
use zirbana_terminal::process::ExitStatus;

use crate::tools::tool_name;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EXECUTION]

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct CapturedStream {
    value: Value,
    omitted_bytes: usize,
}

impl From<Capture> for CapturedStream {
    fn from(capture: Capture) -> Self {
        match capture.finish() {
            Contents::Whole(bytes) => Self { value: Value::String(String::from_utf8_lossy_owned(bytes)), omitted_bytes: 0 },
            Contents::Ends { first, last, omitted } => Self { value: json!({ "first": first, "last": last }), omitted_bytes: omitted },
        }
    }
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Execution {
    exit_code: Option<u32>,
    signal: Option<i32>,
    stdout: CapturedStream,
    stderr: CapturedStream,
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
    pub(crate) fn from_captures(ended: Result<Result<ExitStatus, Cancel>, DeploymentError>, stdout: Capture, stderr: Capture) -> ToolOutcome {
        let (exit_code, signal, interruption, failure) = match ended {
            Ok(Ok(ExitStatus::Exited(code))) => (Some(code), None, None, None),
            Ok(Ok(ExitStatus::Signalled(signal))) => (None, Some(signal), None, None),
            Ok(Err(cancel)) => (None, None, Some(cancel.into()), None),
            Err(error) => (None, None, None, Some(error)),
        };
        let execution = Self { exit_code, signal, stdout: stdout.into(), stderr: stderr.into(), interruption };
        let has_output = [&execution.stdout, &execution.stderr].into_iter().any(|stream| stream.value.as_str().is_none_or(|text| !text.is_empty()));
        let value = json!(execution);
        match failure {
            Some(error) => ToolOutcome::Failed { error, partial: has_output.then_some(value) },
            None if exit_code == Some(0) => ToolOutcome::Complete(CallToolResult::structured(value)),
            None => ToolOutcome::Complete(CallToolResult::structured_error(value)),
        }
    }
}

// --- [FAILURE]

#[derive(Serialize, JsonSchema)]
pub(crate) struct Failure {
    message: String,
    #[schemars(with = "String")]
    class: FailureClass,
    #[schemars(description = "The tool to call next, with its arguments")]
    next: Option<SuggestedCall>,
    #[schemars(description = "What the operation answered before it failed")]
    partial: Option<Value>,
    cancelled: bool,
    positions: Vec<Position>,
}

impl Failure {
    pub(crate) fn new(error: &DeploymentError, partial: Option<Value>, directory: Option<&Path>) -> Self {
        let positions = error.positions().into_iter().map(|(position, related)| Position { file: position.0.display().to_string(), line: position.1, related }).collect();
        let next = error.advice().map(|Advice { command, environment, selection }| {
            let selection = selection.map(|selection| match selection {
                Selection::Obsolete { data } => ("delete".to_owned(), json!(data)),
                Selection::Workloads => ("workloads".to_owned(), json!(true)),
            });
            let directory = directory.map(|directory| ("directory".to_owned(), json!(directory)));
            SuggestedCall { name: tool_name(command), arguments: iter::chain([("environment".to_owned(), json!(environment))], selection).chain(directory).collect() }
        });
        Self { message: Report::new(error).to_string(), class: error.class(), next, partial, cancelled: error.is_cancelled(), positions }
    }

    pub(crate) fn into_error_data(self) -> ErrorData {
        let data = json!(self);
        ErrorData::internal_error(self.message, Some(data))
    }
}

#[derive(Serialize, JsonSchema)]
struct SuggestedCall {
    name: String,
    arguments: JsonObject,
}

#[derive(Serialize, JsonSchema)]
struct Position {
    file: String,
    line: NonZero<u32>,
    related: bool,
}

// --- [RESPONSE]

pub(crate) enum ToolOutcome {
    Complete(CallToolResult),
    Failed { error: DeploymentError, partial: Option<Value> },
}

impl ToolOutcome {
    pub(crate) fn is_cancelled_without_result(&self) -> bool { matches!(self, Self::Failed { error, partial: None } if error.is_cancelled()) }

    pub(crate) fn into_result(self, directory: Option<&Path>) -> CallToolResult {
        match self {
            Self::Complete(result) => result,
            Self::Failed { error, partial } => CallToolResult::structured_error(json!(Failure::new(&error, partial, directory))),
        }
    }
}
