use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zirbana_terminal::capture::{Capture, Contents};
use zirbana_terminal::console::Console;
use zirbana_terminal::process::ExitStatus;

use super::{Call, Folder, Operation, Request};
use crate::errors::Interruption;
use crate::errors::failure::report;
use crate::host::{Host, Run};
use crate::{Cancel, DeploymentError, Failure, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPLIES]

pub trait Reply<O: Operation> {
    fn send(&mut self, report: &O::Report<'_>) -> Result<(), DeploymentError>;

    fn settle(&mut self) {}

    fn console(&mut self) -> Option<Console<'_>> { None }
}

impl<O: Operation> dyn Reply<O> + '_ {
    pub(super) fn output<'run>(&'run mut self, stdin: Option<&'run str>) -> Option<Console<'run>> {
        self.console().map(|console| stdin.map(str::as_bytes).into_iter().fold(console, Console::with_input))
    }
}

impl<O: Operation, F: FnMut(&O::Report<'_>) -> Result<(), DeploymentError>> Reply<O> for F {
    fn send(&mut self, report: &O::Report<'_>) -> Result<(), DeploymentError> { self(report) }
}

pub(crate) struct Answer<Report> {
    pub report: Report,
    pub failures: Vec<DeploymentError>,
}

impl<Report> From<Report> for Answer<Report> {
    fn from(report: Report) -> Self { Self { report, failures: Vec::new() } }
}

impl<Report, Failures: IntoIterator<Item = DeploymentError>> From<(Report, Failures)> for Answer<Report> {
    fn from((report, failures): (Report, Failures)) -> Self { Self { report, failures: failures.into_iter().collect() } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Single,
    List,
    Watch { overlaps: bool },
    Process,
}

struct Collected {
    reports: Vec<Value>,
    stdout: Capture,
    stderr: Capture,
}

impl<O: Operation> Reply<O> for Collected {
    fn send(&mut self, report: &O::Report<'_>) -> Result<(), DeploymentError> {
        self.reports.push(serde_json::to_value(report)?);
        Ok(())
    }

    fn console(&mut self) -> Option<Console<'_>> { Some(Console::new(&mut self.stdout, &mut self.stderr)) }
}

// --- [RESULTS]

#[report(Clone)]
#[serde(tag = "status")]
#[schemars(extend("x-result" = stringify!(OperationResult)))]
pub enum OperationResult<T> {
    Completed { result: T },
    Failed { failure: Box<Failure<T>> },
}

impl<T> OperationResult<T> {
    pub fn into_result(self) -> Result<T, Box<Failure<T>>> {
        match self {
            Self::Completed { result } => Ok(result),
            Self::Failed { failure } => Err(failure),
        }
    }
}

#[derive(Debug)]
pub struct Invocation {
    pub report: Option<Value> = None,
    pub ended: Result<Result<ExitStatus, Cancel>, DeploymentError>,
    pub directory: Option<PathBuf> = None,
}

impl Invocation {
    pub const fn is_successful(&self) -> bool { matches!(self.ended, Ok(Ok(ExitStatus::Exited(0)))) }

    pub fn is_cancelled(&self) -> bool {
        let is_unrecorded = |error: &DeploymentError| error.is_cancelled() && Failure::<()>::new(error, None).run.is_none();
        self.report.is_none() && self.ended.as_ref().is_err_and(is_unrecorded)
    }

    pub fn into_result(self) -> OperationResult<Value> {
        match self.ended {
            Ok(_) => OperationResult::Completed { result: self.report.unwrap_or_default() },
            Err(error) => OperationResult::Failed { failure: Box::new(Failure::new(&error, self.report).in_directory(self.directory.as_deref())) },
        }
    }
}

impl From<DeploymentError> for Invocation {
    fn from(error: DeploymentError) -> Self { Self { ended: Err(error), .. } }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub enum CapturedText {
    Whole(String),
    #[display("{first}{last}")]
    Ends {
        first: String,
        last: String,
        omitted_bytes: usize,
    },
}

impl From<Capture> for CapturedText {
    fn from(capture: Capture) -> Self {
        match capture.finish() {
            Contents::Whole(bytes) => Self::Whole(String::from_utf8_lossy_owned(bytes)),
            Contents::Ends { first, last, omitted } => Self::Ends { first, last, omitted_bytes: omitted },
        }
    }
}

#[report(derive_more::Display)]
#[display("{stdout}{stderr}")]
pub struct Execution {
    pub exit_code: Option<u32>,
    pub signal: Option<i32>,
    pub stdout: CapturedText,
    pub stderr: CapturedText,
    pub interruption: Option<Interruption>,
}

impl Execution {
    fn new(ended: Option<Result<ExitStatus, Cancel>>, stdout: Capture, stderr: Capture) -> Self {
        let running = Self { exit_code: None, signal: None, stdout: stdout.into(), stderr: stderr.into(), interruption: None };
        match ended {
            Some(Ok(ExitStatus::Exited(code))) => Self { exit_code: Some(code), ..running },
            Some(Ok(ExitStatus::Signalled(signal))) => Self { signal: Some(signal), ..running },
            Some(Err(cancel)) => Self { interruption: Some(cancel.into()), ..running },
            None => running,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<O: Operation> Call<O> {
    pub async fn perform(self, reply: &mut dyn Reply<O>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        let Self { run, host, input } = self;
        Box::pin(input.perform(Folder { run: &run, host: &host }, reply)).await
    }
}

impl<O: Operation> Request<O> {
    pub async fn invoke(self, run: Run, host: &Host, capture: impl Fn() -> Capture) -> Invocation {
        let call = match self.open(run, host).await {
            Ok(call) => call,
            Err(refused) => return refused.into(),
        };
        let directory = call.run.directory.clone();
        let mut collected = Collected { reports: Vec::new(), stdout: capture(), stderr: capture() };
        let ended = call.perform(&mut collected).await;
        let Collected { mut reports, stdout, stderr } = collected;
        let report = match O::KIND {
            Kind::Single | Kind::Watch { .. } => reports.pop(),
            Kind::List => (ended.is_ok() || !reports.is_empty()).then_some(Value::Array(reports)),
            Kind::Process => {
                let has_output = !(stdout.is_empty() && stderr.is_empty());
                (ended.is_ok() || has_output).then(|| json!(Execution::new(ended.as_ref().ok().copied(), stdout, stderr)))
            }
        };
        let unreported = || DeploymentError::reported(FailureClass::Defect, format!("{} ended before reporting its result", O::NAME));
        let ended = ended.and_then(|ended| report.is_some().then_some(ended).ok_or_else(unreported));
        Invocation { report, ended, directory }
    }
}

impl Run {
    pub fn failure<T>(&self, error: &DeploymentError, partial: Option<T>) -> Failure<T> { Failure::new(error, partial).in_directory(self.directory.as_deref()) }

    pub fn answer(&self, outcome: Result<Value, DeploymentError>) -> Invocation {
        let (report, ended) = match outcome {
            Ok(report) => (Some(report), Ok(Ok(ExitStatus::Exited(0)))),
            Err(error) => (None, Err(error)),
        };
        Invocation { report, ended, directory: self.directory.clone() }
    }
}
