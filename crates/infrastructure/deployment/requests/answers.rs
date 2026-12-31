use core::fmt::Display;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zirbana_terminal::capture::{Capture, Contents};
use zirbana_terminal::console::Console;
use zirbana_terminal::process::ExitStatus;

use super::{Call, Open, Operation, Request};
use crate::definition::disclosure::Printable;
use crate::host::{Host, Run};
use crate::releases::reviews::Rendered;
use crate::{Cancel, DeploymentError, Failure, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ANSWERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Single,
    List,
    Watch { overlaps: bool },
    Process,
}

#[diagnostic::on_unimplemented(
    message = "`{Self}` is no answer of an operation",
    note = "answer with a report that is `Serialize`, `JsonSchema` and `Display` and holds no secret, or with `Partial` of one"
)]
pub impl(crate) trait Answer {
    type Report: Serialize + JsonSchema + Display + Printable;

    fn into_partial(self) -> Partial<Self::Report>;
}

impl<Whole: Serialize + JsonSchema + Display + Printable> Answer for Whole {
    type Report = Self;

    fn into_partial(self) -> Partial<Self> { Partial::new(self, []) }
}

impl<Report: Serialize + JsonSchema + Display + Printable> Answer for Partial<Report> {
    type Report = Report;

    fn into_partial(self) -> Self { self }
}

#[derive(Debug)]
pub struct Partial<Report> {
    pub report: Report,
    pub failures: Vec<DeploymentError>,
}

impl<Report> Partial<Report> {
    pub fn new(report: Report, failures: impl IntoIterator<Item = DeploymentError>) -> Self { Self { report, failures: failures.into_iter().collect() } }
}

impl<Report: Serialize + Display + Printable> Partial<Rendered<Report>> {
    pub(super) fn failing<Failures: IntoIterator<Item = DeploymentError>>(report: Report, failures: impl FnOnce(Report) -> Failures) -> Result<Self, DeploymentError> {
        Ok(Self::new(Rendered::new(&report)?, failures(report)))
    }
}

impl<Report, Failures: IntoIterator<Item = DeploymentError>> From<(Report, Failures)> for Partial<Report> {
    fn from((report, failures): (Report, Failures)) -> Self { Self::new(report, failures) }
}

// --- [REPLIES]

pub trait Surface {
    fn report(&mut self, report: &(impl Serialize + Display)) -> Result<(), DeploymentError>;

    fn settle(&mut self) {}

    fn console(&mut self) -> Option<Console<'_>> { None }
}

pub impl(crate) trait Reply<O: Operation> {
    fn send(&mut self, report: &O::Report<'_>) -> Result<(), DeploymentError>;

    fn settled(&mut self);

    fn output(&mut self) -> Option<Console<'_>>;
}

impl<O: Operation, S: Surface> Reply<O> for S {
    fn send(&mut self, report: &O::Report<'_>) -> Result<(), DeploymentError> { self.report(report) }

    fn settled(&mut self) { self.settle(); }

    fn output(&mut self) -> Option<Console<'_>> { self.console() }
}

struct Collected {
    reports: Vec<Value>,
    stdout: Capture,
    stderr: Capture,
}

impl Surface for Collected {
    fn report(&mut self, report: &(impl Serialize + Display)) -> Result<(), DeploymentError> {
        self.reports.push(serde_json::to_value(report)?);
        Ok(())
    }

    fn console(&mut self) -> Option<Console<'_>> { Some(Console::new(&mut self.stdout, &mut self.stderr)) }
}

// --- [RESULTS]

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "camelCase")]
#[schemars(extend("x-result" = stringify!(OperationResult)))]
pub enum OperationResult<T> {
    Completed { result: T },
    Failed { failure: Box<Failure<T>> },
}

#[derive(Debug)]
pub struct Invocation {
    pub result: OperationResult<Value>,
    pub ended: Result<Result<ExitStatus, Cancel>, DeploymentError>,
}

impl Invocation {
    pub const fn is_successful(&self) -> bool { matches!(self.ended, Ok(Ok(ExitStatus::Exited(0)))) }
}

impl From<DeploymentError> for Invocation {
    fn from(error: DeploymentError) -> Self { Self { result: OperationResult::Failed { failure: Box::new(Failure::from_error(&error, None)) }, ended: Err(error) } }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(untagged)]
pub enum CapturedText {
    Whole(String),
    #[display("{first}{last}")]
    Ends {
        first: String,
        last: String,
    },
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("{value}")]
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

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("{stdout}{stderr}")]
pub struct Execution {
    pub exit_code: Option<u32>,
    pub signal: Option<i32>,
    pub stdout: CapturedStream,
    pub stderr: CapturedStream,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<O: Operation> Call<O> {
    pub async fn perform(self, reply: &mut dyn Reply<O>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        let Self { run, host, input } = self;
        let on = input.on();
        Box::pin(on.open(&run, &host, async |at| Box::pin(input.perform(at, reply)).await)).await
    }
}

impl<O: Operation> Request<O> {
    pub async fn invoke(self, run: Run, host: &Host, capture: impl Fn() -> Capture) -> Invocation {
        let call = match self.open(run, host).await {
            Ok(call) => call,
            Err(refused) => return refused.into(),
        };
        let run = call.run.clone();
        let mut collected = Collected { reports: Vec::new(), stdout: capture(), stderr: capture() };
        let ended = call.perform(&mut collected).await;
        let Collected { mut reports, stdout, stderr } = collected;
        let result = match O::KIND {
            Kind::Single | Kind::Watch { .. } => reports.pop(),
            Kind::List => (ended.is_ok() || !reports.is_empty()).then_some(Value::Array(reports)),
            Kind::Process => {
                let has_output = !(stdout.is_empty() && stderr.is_empty());
                (ended.is_ok() || has_output).then(|| json!(Execution::new(ended.as_ref().ok().copied(), stdout, stderr)))
            }
        };
        match (ended, result) {
            (Ok(ended), Some(result)) => Invocation { result: OperationResult::Completed { result }, ended: Ok(ended) },
            (Ok(_), None) => run.failed(DeploymentError::reported(FailureClass::Defect, format!("{} ended before reporting its result", O::NAME)), None),
            (Err(error), partial) => run.failed(error, partial),
        }
    }
}

impl Run {
    pub fn failure(&self, error: &DeploymentError, partial: Option<Value>) -> Box<Failure<Value>> { Box::new(Failure::from_error(error, partial).in_directory(self.directory())) }

    fn failed(&self, error: DeploymentError, partial: Option<Value>) -> Invocation { Invocation { result: OperationResult::Failed { failure: self.failure(&error, partial) }, ended: Err(error) } }

    pub fn answer(&self, outcome: Result<Value, DeploymentError>) -> Invocation {
        match outcome {
            Ok(result) => Invocation { result: OperationResult::Completed { result }, ended: Ok(Ok(ExitStatus::Exited(0))) },
            Err(error) => self.failed(error, None),
        }
    }
}
