use core::fmt::Display;
use core::marker::PhantomData;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWrite;
use zirbana_terminal::capture::{Capture, Contents};
use zirbana_terminal::process::ExitStatus;

use super::Operation;
use crate::definition::disclosure::Printable;
use crate::host::{Host, Run};
use crate::{Cancel, DeploymentError, Failure, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [KINDS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Single,
    List,
    Watch { overlaps: bool },
    Process,
}

#[diagnostic::on_unimplemented(message = "`{Self}` is no answer of an operation", note = "answer with `Single<Report>`, `Followed<Report>`, `List<Report>`, `Watch<Report>` or `Process`")]
pub impl(crate) trait Answer {
    type Item;
    type Output: Serialize + JsonSchema;

    const KIND: Kind;

    fn deliver(item: &Self::Item, surface: &mut impl Surface) -> Result<(), DeploymentError>;
}

#[derive(Debug)]
pub struct Single<Report>(PhantomData<Report>);

#[derive(Debug)]
pub struct Followed<Report>(PhantomData<Report>);

#[derive(Debug)]
pub struct List<Report>(PhantomData<Report>);

#[derive(Debug)]
pub struct Watch<Report>(PhantomData<Report>);

#[derive(Debug)]
pub struct Process;

impl<Report: Serialize + JsonSchema + Display + Printable> Answer for Single<Report> {
    type Item = Report;
    type Output = Report;

    const KIND: Kind = Kind::Single;

    fn deliver(report: &Report, surface: &mut impl Surface) -> Result<(), DeploymentError> { surface.report(report) }
}

impl<Report: Serialize + JsonSchema + Display + Printable> Answer for Followed<Report> {
    type Item = Report;
    type Output = Report;

    const KIND: Kind = Kind::Single;

    fn deliver(report: &Report, surface: &mut impl Surface) -> Result<(), DeploymentError> { surface.report(report) }
}

impl<Report: Serialize + JsonSchema + Display + Printable> Answer for List<Report> {
    type Item = Report;
    type Output = Vec<Report>;

    const KIND: Kind = Kind::List;

    fn deliver(report: &Report, surface: &mut impl Surface) -> Result<(), DeploymentError> { surface.report(report) }
}

pub trait Watched {
    const OVERLAPS: bool = true;

    fn is_settled(&self) -> bool { true }
}

impl<Report: Serialize + JsonSchema + Display + Printable + Watched> Answer for Watch<Report> {
    type Item = Report;
    type Output = Report;

    const KIND: Kind = Kind::Watch { overlaps: Report::OVERLAPS };

    fn deliver(report: &Report, surface: &mut impl Surface) -> Result<(), DeploymentError> {
        surface.report(report)?;
        if report.is_settled() {
            surface.settled();
        }
        Ok(())
    }
}

impl Answer for Process {
    type Item = Result<ExitStatus, Cancel>;
    type Output = Execution;

    const KIND: Kind = Kind::Process;

    fn deliver(ended: &Self::Item, surface: &mut impl Surface) -> Result<(), DeploymentError> {
        surface.ended(*ended);
        Ok(())
    }
}

#[diagnostic::on_unimplemented(message = "`{Self}` is answered once", note = "reply with `send`, or answer with `Followed<Report>`, `List<Report>` or `Watch<Report>`")]
pub impl(crate) trait Repeated {}

impl<Report> Repeated for Followed<Report> {}

impl<Report> Repeated for List<Report> {}

impl<Report> Repeated for Watch<Report> {}

// --- [REPLIES]

#[derive(derive_more::Debug)]
#[debug("Streams")]
pub struct Streams<'run> {
    pub stdout: &'run mut (dyn AsyncWrite + Unpin),
    pub stderr: &'run mut (dyn AsyncWrite + Unpin),
}

#[derive(derive_more::Debug)]
#[debug("Reply")]
pub struct Reply<'run, O: Operation> {
    send: &'run mut dyn FnMut(&<O::Answer<'_> as Answer>::Item) -> Result<(), DeploymentError>,
    streams: Option<Streams<'run>>,
}

#[derive(Debug)]
#[must_use]
pub struct Answered(());

impl<'run, O: Operation> Reply<'run, O> {
    pub fn new(send: &'run mut dyn FnMut(&<O::Answer<'_> as Answer>::Item) -> Result<(), DeploymentError>) -> Self { Self { send, streams: None } }

    pub fn send(self, item: &<O::Answer<'_> as Answer>::Item) -> Result<Answered, DeploymentError> { (self.send)(item).map(Answered) }

    pub(crate) fn send_partial<'answer, Failures: IntoIterator<Item = DeploymentError>>(
        self,
        item: <O::Answer<'answer> as Answer>::Item,
        failures: impl FnOnce(<O::Answer<'answer> as Answer>::Item) -> Failures,
    ) -> Result<Answered, DeploymentError> {
        let sent = self.send(&item);
        Answered::with(sent, failures(item))
    }
}

impl<O: for<'answer> Operation<Answer<'answer>: Repeated>> Reply<'_, O> {
    pub async fn send_each(
        self,
        work: impl AsyncFnOnce(&mut dyn FnMut(&<O::Answer<'_> as Answer>::Item) -> Result<(), DeploymentError>) -> Result<(), DeploymentError>,
    ) -> Result<Answered, DeploymentError> {
        work(self.send).await.map(Answered)
    }
}

impl<'run, O: for<'answer> Operation<Answer<'answer> = Process>> Reply<'run, O> {
    pub const fn streams(&mut self) -> Option<Streams<'run>> { self.streams.take() }
}

impl Answered {
    pub(crate) fn with(sent: Result<Self, DeploymentError>, failures: impl IntoIterator<Item = DeploymentError>) -> Result<Self, DeploymentError> {
        DeploymentError::all(sent.err().into_iter().chain(failures)).map(|()| Self(()))
    }
}

// --- [SURFACES]

pub trait Surface {
    fn report(&mut self, report: &(impl Serialize + Display)) -> Result<(), DeploymentError>;

    fn settled(&mut self) {}

    fn ended(&mut self, ended: Result<ExitStatus, Cancel>);
}

#[derive(Default)]
struct Collected {
    reports: Vec<Value>,
    ended: Option<Result<ExitStatus, Cancel>>,
}

impl Surface for Collected {
    fn report(&mut self, report: &(impl Serialize + Display)) -> Result<(), DeploymentError> {
        self.reports.push(serde_json::to_value(report)?);
        Ok(())
    }

    fn ended(&mut self, ended: Result<ExitStatus, Cancel>) { self.ended = Some(ended); }
}

// --- [RESULTS]

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum OperationResult<T> {
    Completed { result: T },
    Failed { failure: Box<Failure<T>> },
}

#[derive(Debug)]
pub struct Invocation {
    pub result: Value,
    pub is_successful: bool,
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

pub async fn perform<O: Operation>(operation: O, run: &Run, host: &Host, mut streams: Option<Streams<'_>>, surface: &mut impl Surface) -> Result<(), DeploymentError> {
    let mut send = |item: &<O::Answer<'_> as Answer>::Item| <O::Answer<'_> as Answer>::deliver(item, surface);
    let streams = streams.as_mut().map(|Streams { stdout, stderr }| Streams { stdout: &mut **stdout, stderr: &mut **stderr });
    let Answered(()) = Box::pin(operation.answer(run, host, Reply { send: &mut send, streams })).await?;
    Ok(())
}

pub async fn invoke<O: Operation>(operation: O, run: &Run, host: &Host, capture: impl Fn() -> Capture) -> Result<Invocation, (Box<DeploymentError>, Option<Value>)> {
    let (mut stdout, mut stderr, mut collected) = (capture(), capture(), Collected::default());
    let outcome = perform(operation, run, host, Some(Streams { stdout: &mut stdout, stderr: &mut stderr }), &mut collected).await;
    let Collected { mut reports, ended } = collected;
    let is_successful = ended.is_none_or(|ended| matches!(ended, Ok(ExitStatus::Exited(0))));
    let result = match <O::Answer<'static> as Answer>::KIND {
        Kind::Single | Kind::Watch { .. } => reports.pop(),
        Kind::List => (outcome.is_ok() || !reports.is_empty()).then_some(Value::Array(reports)),
        Kind::Process => {
            let has_output = !(stdout.is_empty() && stderr.is_empty());
            (outcome.is_ok() || has_output).then(|| json!(Execution::new(ended, stdout, stderr)))
        }
    };
    match (outcome, result) {
        (Ok(()), Some(result)) => Ok(Invocation { result, is_successful }),
        (Ok(()), None) => Err((Box::new(DeploymentError::reported(FailureClass::Defect, format!("{} ended before reporting its result", O::NAME))), None)),
        (Err(error), result) => Err((Box::new(error), result)),
    }
}
