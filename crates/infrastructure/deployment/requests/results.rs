use core::fmt;
use std::collections::BTreeSet;
use std::error::Report;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use shlex::Quoter;
use zirbana::diagnostics::Diagnostic;
use zirbana::names::Name;
use zirbana_backup::RepositoryError;
use zirbana_provisioning::errors::{ChangeError, Fault};
use zirbana_state::StateFailure;
use zirbana_terminal::capture::{Capture, Contents};

use super::backups::BackupList;
use super::releases::{self, Destroy};
use super::state::{Inspect, Repair, Revisions};
use super::{Answers, Reply, Request, SuggestedCall};
use crate::definition::EvaluationError;
use crate::host::{Host, Run};
use crate::releases::rollback::RestoreError;
use crate::releases::runs::RunHandle;
use crate::retirement::{RemovalError, Selection};
use crate::{Cancel, DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum OperationResult<T, C = SuggestedCall> {
    Completed { result: T },
    Failed { failure: Box<Failure<T, C>> },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[schemars(extend("x-result" = stringify!(Failure)))]
pub struct Failure<T, C = SuggestedCall> {
    pub message: String,
    pub class: FailureClass,
    pub next: Option<C>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<RunHandle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial: Option<T>,
    pub cancelled: bool,
    #[serde(default)]
    pub diagnostics: Vec<Diagnostic<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display, derive_more::From)]
#[serde(deny_unknown_fields)]
pub struct SuggestedArguments {
    pub environment: Name,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "bool", into = "bool")]
#[schemars(inline, extend("const" = AllWorkloads))]
pub struct AllWorkloads;

impl From<AllWorkloads> for bool {
    fn from(_: AllWorkloads) -> Self { true }
}

impl TryFrom<bool> for AllWorkloads {
    type Error = &'static str;

    fn try_from(selected: bool) -> Result<Self, Self::Error> { selected.then_some(Self).ok_or("expected true") }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
#[schemars(transform = SuggestedRemoval::exclusive)]
pub enum SuggestedRemoval {
    Obsolete { environment: Name, delete: BTreeSet<String> },
    Workloads { environment: Name, workloads: AllWorkloads },
}

impl SuggestedRemoval {
    pub(crate) fn new(environment: Name, selection: &Selection) -> Self {
        match selection {
            Selection::Obsolete { data } => Self::Obsolete { environment, delete: data.clone() },
            Selection::Workloads => Self::Workloads { environment, workloads: AllWorkloads },
        }
    }

    fn exclusive(schema: &mut schemars::Schema) {
        let choices = schema.remove("anyOf");
        schema.ensure_object().extend(choices.map(|choices| ("oneOf".to_owned(), choices)));
    }
}

impl fmt::Display for SuggestedRemoval {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Obsolete { environment, delete } => {
                write!(out, "{environment}")?;
                delete.iter().try_for_each(|named| write!(out, " --delete {}", Quoter::new().allow_nul(true).quote(named).map_err(|_| fmt::Error)?))
            }
            Self::Workloads { environment, .. } => write!(out, "{environment} --workloads"),
        }
    }
}

impl<T, C> Failure<T, C> {
    #[must_use]
    pub const fn diagnostic(class: FailureClass, message: String) -> Self { Self { message, class, next: None, run: None, partial: None, cancelled: false, diagnostics: Vec::new() } }

    #[must_use]
    pub fn map_next<D>(self, map: impl FnOnce(C) -> D) -> Failure<T, D> { Failure { next: self.next.map(map), ..self } }
}

impl DeploymentError {
    #[must_use]
    pub fn diagnostics(&self) -> Vec<Diagnostic<String>> {
        self.leaves(None)
            .flat_map(|(_, leaf)| match leaf {
                Self::Definition(EvaluationError::Failed { stderr, .. }) if !stderr.is_empty() => vec![Diagnostic { message: stderr.trim_end().to_owned(), position: None, related: Vec::new() }],
                Self::Definition(EvaluationError::Malformed { source, position }) => vec![Diagnostic { message: source.to_string(), position: position.clone(), related: Vec::new() }],
                Self::Definition(EvaluationError::Refused(refusals)) => refusals.iter().map(|refusal| Diagnostic { message: refusal.message.to_string(), ..refusal.clone() }).collect(),
                Self::PartialPlan(plan) => plan.failures().flat_map(Self::diagnostics).collect(),
                Self::RunFailed { failure, .. } => failure.diagnostics.clone(),
                _ => Vec::new(),
            })
            .collect()
    }

    #[must_use]
    pub fn advice(&self) -> Option<SuggestedCall> { self.advice_within(None) }

    fn advice_within(&self, outer: Option<&Name>) -> Option<SuggestedCall> {
        let named = |text: &str| text.parse::<Name>().ok();
        self.leaves(outer).find_map(|(target, leaf)| {
            let advised = |advice: fn(Name) -> SuggestedCall| target.cloned().map(advice);
            match leaf {
                Self::RunFailed { failure, .. } => failure.next.clone(),
                Self::PartialPlan(plan) if plan.inventory().is_some() => plan.failures().find_map(|failure| failure.advice_within(Some(&plan.environment))),
                Self::Store(StateFailure::Held { environment, .. }) => named(environment).map(Inspect::suggest),
                Self::Store(StateFailure::Changed { environment, .. }) => named(environment).map(releases::Plan::suggest),
                Self::Stale { environment, .. } => Some(releases::Plan::suggest(environment.clone())),
                Self::Foreign(foreign) if let Some(RestoreError::Changed(environment)) = foreign.downcast_ref() => Some(Revisions::suggest(environment.clone())),
                Self::Change(ChangeError { fault: Fault::Stale, .. }) => advised(releases::Plan::suggest),
                Self::Change(ChangeError { fault: Fault::Open, .. }) => advised(Repair::suggest),
                Self::Change(ChangeError { fault: Fault::Unresolved(_), .. }) | Self::Retirement(RemovalError::Deploying(_)) => advised(Inspect::suggest),
                Self::Retirement(RemovalError::Stale { selection, .. }) => target.cloned().map(|environment| Destroy::suggest(SuggestedRemoval::new(environment, selection))),
                Self::Repository(RepositoryError::Missing { .. } | RepositoryError::Damaged { .. } | RepositoryError::Description { .. })
                | Self::Unread(_)
                | Self::NoArchive(_)
                | Self::IncompleteBackup => advised(BackupList::suggest),
                _ => None,
            }
        })
    }
}

impl<T> Failure<T> {
    #[must_use]
    pub fn new(error: &DeploymentError, partial: Option<T>, directory: Option<&Path>) -> Self {
        let next = error.advice().map(|call| call.in_directory(directory));
        Self { message: Report::new(error).to_string(), class: error.class(), next, run: error.retained_run().cloned(), partial, cancelled: error.is_cancelled(), diagnostics: error.diagnostics() }
    }
}

impl Failure<Value> {
    #[must_use]
    pub fn from_error(error: &DeploymentError, partial: Option<Value>, directory: Option<&Path>) -> Self {
        match error.retained_failure() {
            Some(failure) => {
                let retained = failure.clone().map_next(|call| call.in_directory(directory));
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

enum Replies {
    Each(Vec<Value>),
    Latest(Option<Value>),
}

impl<R: Request> Reply<R> for Replies {
    fn send(&mut self, value: &R::Item<'_>) -> Result<(), DeploymentError> {
        let value = serde_json::to_value(value)?;
        match self {
            Self::Each(values) => values.push(value),
            Self::Latest(latest) => *latest = Some(value),
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn invoke<R: Request>(request: R, run: &Run, host: &Host) -> Result<Value, (Box<DeploymentError>, Option<Value>)> {
    let mut replies = match R::ANSWERS {
        Answers::Each => Replies::Each(Vec::new()),
        Answers::Once | Answers::Held => Replies::Latest(None),
    };
    let outcome = request.answer(run, host, &mut replies).await;
    let value = match replies {
        Replies::Each(values) => (outcome.is_ok() || !values.is_empty()).then_some(Value::Array(values)),
        Replies::Latest(value) => value,
    };
    match outcome {
        Ok(()) => value.ok_or_else(|| (Box::new(DeploymentError::Reported(format!("{} ended before reporting its result", R::NAME))), None)),
        Err(error) => Err((Box::new(error), value)),
    }
}
