use core::{fmt, num::NonZero};
use std::collections::BTreeSet;
use std::error::Report;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use shlex::Quoter;
use zirbana::diagnostics::SourcePosition;
use zirbana::names::Name;
use zirbana_terminal::capture::{Capture, Contents};
use zirbana_terminal::process::ExitStatus;

use super::{Answers, Operation, Progress, Reply, Request};
use crate::host::{Host, Run};
use crate::retirement::Selection;
use crate::runs::RunHandle;
use crate::{Cancel, DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum OperationResult<T> {
    Completed { result: T },
    Failed { failure: Box<Failure<T>> },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Failure<T> {
    pub message: String,
    pub class: FailureClass,
    pub next: Option<SuggestedCall>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<RunHandle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial: Option<T>,
    pub cancelled: bool,
    #[serde(default)]
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SuggestedCall {
    pub name: String,
    pub arguments: SuggestedArguments,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SuggestedArguments {
    pub environment: Name,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delete: Option<BTreeSet<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workloads: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory: Option<PathBuf>,
}

impl SuggestedCall {
    pub(crate) fn of<O: Operation>(environment: Name) -> Self {
        let arguments = SuggestedArguments { environment, delete: None, workloads: None, directory: None };
        Self { name: O::NAME.to_owned(), arguments, directory: None }
    }

    pub(crate) fn selecting(self, selection: &Selection) -> Self {
        let arguments = match selection {
            Selection::Obsolete { data } => SuggestedArguments { delete: Some(data.clone()), ..self.arguments },
            Selection::Workloads => SuggestedArguments { workloads: Some(true), ..self.arguments },
        };
        Self { arguments, ..self }
    }
}

impl fmt::Display for SuggestedCall {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} {}", self.name, self.arguments.environment)?;
        self.arguments.workloads.unwrap_or_default().then(|| out.write_str(" --workloads")).transpose()?;
        self.arguments.delete.iter().flatten().try_for_each(|named| write!(out, " --delete {}", Quoter::new().allow_nul(true).quote(named).map_err(|_| fmt::Error)?))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Position {
    pub file: String,
    pub line: NonZero<u32>,
}

impl From<&SourcePosition> for Position {
    fn from(position: &SourcePosition) -> Self { Self { file: position.0.display().to_string(), line: position.1 } }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Diagnostic {
    pub message: String,
    pub position: Option<Position>,
    pub related: Vec<Position>,
}

impl From<&zirbana::diagnostics::Diagnostic> for Diagnostic {
    fn from(diagnostic: &zirbana::diagnostics::Diagnostic) -> Self {
        Self { message: diagnostic.refusal.to_string(), position: diagnostic.position.as_ref().map(Position::from), related: diagnostic.related.iter().map(Position::from).collect() }
    }
}

impl<T> Failure<T> {
    #[must_use]
    pub fn new(error: &DeploymentError, partial: Option<T>, directory: Option<&Path>) -> Self {
        let next = error.advice().map(|call| SuggestedCall { directory: directory.map(Path::to_owned), ..call });
        Self { message: Report::new(error).to_string(), class: error.class(), next, run: None, partial, cancelled: error.is_cancelled(), diagnostics: error.diagnostics() }
    }

    #[must_use]
    pub const fn diagnostic(class: FailureClass, message: String) -> Self { Self { message, class, next: None, run: None, partial: None, cancelled: false, diagnostics: Vec::new() } }
}

impl Failure<Value> {
    #[must_use]
    pub fn from_error(error: &DeploymentError, partial: Option<Value>, directory: Option<&Path>) -> Self {
        match error.retained_failure() {
            Some(failure) => {
                let mut retained = failure.clone();
                retained.next.iter_mut().for_each(|call| call.directory = directory.map(Path::to_owned));
                Self { partial: partial.or(retained.partial), ..retained }
            }
            None => Self::new(error, partial, directory),
        }
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum CapturedText {
    Whole(String),
    Ends { first: String, last: String },
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CapturedStream {
    pub value: CapturedText,
    pub omitted_bytes: usize,
}

impl From<Capture> for CapturedStream {
    fn from(capture: Capture) -> Self {
        match capture.finish() {
            Contents::Whole(bytes) => Self { value: CapturedText::Whole(String::from_utf8_lossy_owned(bytes)), omitted_bytes: 0 },
            Contents::Ends { first, last, omitted } => Self { value: CapturedText::Ends { first, last }, omitted_bytes: omitted },
        }
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Execution {
    pub exit_code: Option<u32>,
    pub signal: Option<i32>,
    pub stdout: CapturedStream,
    pub stderr: CapturedStream,
    pub interruption: Option<Interruption>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Interruption {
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
    #[must_use]
    pub fn collect(ended: Result<Result<ExitStatus, Cancel>, DeploymentError>, stdout: Capture, stderr: Capture) -> (Self, Option<DeploymentError>) {
        let (exit_code, signal, interruption, failure) = match ended {
            Ok(Ok(ExitStatus::Exited(code))) => (Some(code), None, None, None),
            Ok(Ok(ExitStatus::Signalled(signal))) => (None, Some(signal), None, None),
            Ok(Err(cancel)) => (None, None, Some(cancel.into()), None),
            Err(error) => (None, None, None, Some(error)),
        };
        (Self { exit_code, signal, stdout: stdout.into(), stderr: stderr.into(), interruption }, failure)
    }

    #[must_use]
    pub fn has_output(&self) -> bool { [&self.stdout, &self.stderr].into_iter().any(|stream| !matches!(&stream.value, CapturedText::Whole(text) if text.is_empty())) }
}

struct Replies<'run> {
    run: &'run Run,
    values: Vec<Value>,
}

impl<R: Request> Reply<R> for Replies<'_> {
    fn send(&mut self, value: &R::Item<'_>) -> Result<(), DeploymentError> {
        let value = serde_json::to_value(value)?;
        match R::ANSWERS {
            Answers::Each | Answers::Once => self.values.push(value),
            Answers::Held => {
                self.run.progressed(Progress::Session { value: value.clone() });
                self.values.clear();
                self.values.push(value);
            }
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn invoke<R: Request>(request: R, run: &Run, host: &Host) -> Result<Value, (Box<DeploymentError>, Option<Value>)> {
    let mut replies = Replies { run, values: Vec::new() };
    let outcome = request.answer(run, host, &mut replies).await;
    let value = match R::ANSWERS {
        Answers::Each => (outcome.is_ok() || !replies.values.is_empty()).then_some(Value::Array(replies.values)),
        Answers::Once | Answers::Held => replies.values.pop(),
    };
    match outcome {
        Ok(()) => value.ok_or_else(|| (Box::new(DeploymentError::Reported(format!("{} ended before reporting its result", R::NAME))), None)),
        Err(error) => Err((Box::new(error), value)),
    }
}
