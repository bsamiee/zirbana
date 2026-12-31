use core::fmt;
use std::collections::BTreeSet;
use std::error::Report;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zirbana::diagnostics::Diagnostic;
use zirbana::names::Name;
use zirbana::reference::Address;

use super::DeploymentError;
use super::class::FailureClass;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[schemars(extend("x-result" = stringify!(Failure)))]
pub struct Failure<T = ()> {
    pub message: String,
    pub class: FailureClass,
    pub next: Option<Box<SuggestedCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<RunHandle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial: Option<T>,
    pub cancelled: bool,
    #[serde(default)]
    pub diagnostics: Vec<Diagnostic<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("run {id} in {environment}\n")]
pub struct RunHandle {
    pub environment: Name,
    pub id: Uuid,
}

impl<T> Failure<T> {
    pub fn new(error: &DeploymentError, partial: Option<T>) -> Self {
        Self {
            message: Report::new(error).to_string(),
            class: error.class(),
            next: error.advice().map(Box::new),
            run: error.retained_run().cloned(),
            partial,
            cancelled: error.is_cancelled(),
            diagnostics: error.diagnostics(),
        }
    }

    pub const fn diagnostic(class: FailureClass, message: String) -> Self { Self { message, class, next: None, run: None, partial: None, cancelled: false, diagnostics: Vec::new() } }

    pub fn in_directory(self, directory: Option<&Path>) -> Self { Self { next: self.next.map(|call| Box::new(call.in_directory(directory))), ..self } }
}

impl Failure<Value> {
    pub fn from_error(error: &DeploymentError, partial: Option<Value>) -> Self {
        match error.retained_failure().cloned() {
            Some(retained) => Self { partial: partial.or(retained.partial), ..retained },
            None => Self::new(error, partial),
        }
    }
}

impl<T> fmt::Display for Failure<T> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.write_str(&self.message) }
}

impl From<&DeploymentError> for Failure {
    fn from(error: &DeploymentError) -> Self { error.retained_failure().map_or_else(|| Self::new(error, None), |retained| Self { partial: None, ..retained.clone() }) }
}

impl From<DeploymentError> for Failure {
    fn from(error: DeploymentError) -> Self { Self::from(&error) }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
#[schemars(rename = "Evidence_of_{T}")]
pub(crate) enum Evidence<T> {
    Failed { failure: Failure },
    Read(T),
}

impl<T> From<Evidence<T>> for Result<T, Failure> {
    fn from(evidence: Evidence<T>) -> Self {
        match evidence {
            Evidence::Failed { failure } => Err(failure),
            Evidence::Read(value) => Ok(value),
        }
    }
}

// --- [SUGGESTIONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(tag = "name", content = "arguments", rename_all = "kebab-case")]
pub enum SuggestedCall {
    #[display("plan {_0}")]
    Plan(SuggestedArguments),
    #[display("destroy {_0}")]
    Destroy(SuggestedRemoval),
    #[display("state inspect {_0}")]
    StateInspect(SuggestedArguments),
    #[display("state history {_0}")]
    StateHistory(SuggestedArguments),
    #[display("state repair {_0}")]
    StateRepair(SuggestedArguments),
    #[display("backup list {_0}")]
    BackupList(SuggestedArguments),
    #[display("release status {_0}")]
    ReleaseStatus(SuggestedArguments),
    #[display("run resume {_0}")]
    RunResume(SuggestedRun),
    #[display("run cancel {_0}")]
    RunCancel(SuggestedRun),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("{environment}{}", located(place.as_ref()))]
pub struct SuggestedArguments {
    pub environment: Name,
    #[serde(rename = "in", skip_serializing_if = "Option::is_none")]
    pub place: Option<SuggestedPlace>,
}

impl From<Name> for SuggestedArguments {
    fn from(environment: Name) -> Self { Self { environment, place: None } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SuggestedRemoval {
    pub environment: Name,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub workloads: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub delete: BTreeSet<Address>,
    #[serde(rename = "in", skip_serializing_if = "Option::is_none")]
    pub place: Option<SuggestedPlace>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("{id} {environment}{}", located(place.as_ref()))]
pub struct SuggestedRun {
    pub id: Uuid,
    pub environment: Name,
    #[serde(rename = "in", skip_serializing_if = "Option::is_none")]
    pub place: Option<SuggestedPlace>,
}

impl From<RunHandle> for SuggestedRun {
    fn from(RunHandle { environment, id }: RunHandle) -> Self { Self { id, environment, place: None } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SuggestedPlace {
    pub directory: PathBuf,
}

impl fmt::Display for SuggestedRemoval {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, workloads, delete, place } = self;
        write!(out, "{environment}{}{}", if *workloads { " --workloads" } else { "" }, located(place.as_ref()))?;
        delete.iter().try_for_each(|data| write!(out, " --delete {}", shlex::try_quote(&data.to_string()).map_err(|_| fmt::Error)?))
    }
}

impl SuggestedCall {
    pub fn in_directory(mut self, directory: Option<&Path>) -> Self {
        let (Self::Plan(SuggestedArguments { place, .. })
        | Self::StateInspect(SuggestedArguments { place, .. })
        | Self::StateHistory(SuggestedArguments { place, .. })
        | Self::StateRepair(SuggestedArguments { place, .. })
        | Self::BackupList(SuggestedArguments { place, .. })
        | Self::ReleaseStatus(SuggestedArguments { place, .. })
        | Self::Destroy(SuggestedRemoval { place, .. })
        | Self::RunResume(SuggestedRun { place, .. })
        | Self::RunCancel(SuggestedRun { place, .. })) = &mut self;
        *place = directory.map(|directory| SuggestedPlace { directory: directory.to_owned() }).or(place.take());
        self
    }
}

#[derive(Debug, Clone, derive_more::From)]
pub(crate) enum Suggestion {
    Call(SuggestedCall),
    Here(fn(SuggestedArguments) -> SuggestedCall),
}

impl Suggestion {
    pub(super) fn call(&self, environment: Option<&Name>) -> Option<SuggestedCall> {
        match self {
            Self::Call(call) => Some(call.clone()),
            Self::Here(call) => environment.cloned().map(SuggestedArguments::from).map(call),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn located(place: Option<&SuggestedPlace>) -> impl fmt::Display {
    fmt::from_fn(move |out| place.into_iter().try_for_each(|SuggestedPlace { directory }| write!(out, " --directory={}", shlex::try_quote(&directory.display().to_string()).map_err(|_| fmt::Error)?)))
}
