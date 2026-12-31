use core::error::Error;
use core::fmt;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zirbana::diagnostics::Diagnostic;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_provisioning::errors::StepError;

use super::class::FailureClass;
use super::{Cause, DeploymentError};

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
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub awaited: bool,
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
        let runs = error.causes().filter_map(Cause::exact::<Failure<Value>>).filter_map(|failure| failure.run.as_ref());
        Self {
            message: error.recorded().map_or_else(|| error.to_string(), |failure| failure.message.clone()),
            class: error.class(),
            next: error.advice().map(Box::new),
            run: runs.exactly_one().ok().cloned(),
            partial,
            cancelled: error.is_cancelled(),
            awaited: error.awaited().is_some(),
            diagnostics: error.diagnostics(),
        }
    }

    pub fn in_directory(self, directory: Option<&Path>) -> Self { Self { next: self.next.map(|call| Box::new(call.in_directory(directory))), ..self } }
}

impl<T> fmt::Display for Failure<T> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.run.iter().try_for_each(|run| write!(out, "run {}: ", run.id))?;
        out.write_str(&self.message)
    }
}

impl<T: fmt::Debug> Error for Failure<T> {}

impl From<DeploymentError> for Failure {
    fn from(error: DeploymentError) -> Self { Self::new(&error, None) }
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
    pub selection: RemovalSelection,
    #[serde(rename = "in", skip_serializing_if = "Option::is_none")]
    pub place: Option<SuggestedPlace>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum RemovalSelection {
    Obsolete { delete: BTreeSet<Address> },
    Workloads,
}

impl Default for RemovalSelection {
    fn default() -> Self { Self::Obsolete { delete: BTreeSet::new() } }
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
        let Self { environment, selection, place } = self;
        write!(out, "{environment}{}", located(place.as_ref()))?;
        match selection {
            RemovalSelection::Obsolete { delete } => delete.iter().try_for_each(|data| write!(out, " --delete {}", shlex::try_quote(&data.to_string()).map_err(|_| fmt::Error)?)),
            RemovalSelection::Workloads => out.write_str(" --workloads"),
        }
    }
}

impl SuggestedCall {
    pub fn in_directory(mut self, directory: Option<&Path>) -> Self {
        let place = match &mut self {
            Self::Plan(on) | Self::StateInspect(on) | Self::StateHistory(on) | Self::StateRepair(on) | Self::BackupList(on) | Self::ReleaseStatus(on) => &mut on.place,
            Self::Destroy(on) => &mut on.place,
            Self::RunResume(on) | Self::RunCancel(on) => &mut on.place,
        };
        *place = directory.map(|directory| SuggestedPlace { directory: directory.to_owned() }).or(place.take());
        self
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn located(place: Option<&SuggestedPlace>) -> impl fmt::Display {
    fmt::from_fn(move |out| place.into_iter().try_for_each(|SuggestedPlace { directory }| write!(out, " --directory={}", shlex::try_quote(&directory.display().to_string()).map_err(|_| fmt::Error)?)))
}
