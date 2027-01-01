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
use zirbana::errors::prefixed;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_provisioning::errors::StepError;

use super::class::FailureClass;
use super::{Cause, DeploymentError};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

macro_rules! report {
    attr($($derive:path),*) { $(#[$attr:meta])* $vis:vis struct $name:ident $(<$param:ident $(= $argument:ty)?>)? {
        $($(#[$rule:meta])* $seen:vis $field:ident: $type:ty $(= $default:expr)?),* $(,)?
    } } => {
        #[derive(Debug, serde::Serialize, serde::Deserialize, schemars::JsonSchema $(, $derive)*)]
        #[serde(rename_all = "camelCase")]
        $(#[$attr])*
        $vis struct $name $(<$param $(= $argument)?>)? {
            $($(#[$rule])* $(#[serde(default, skip_serializing_if = "crate::errors::failure::is_empty")] ${ignore($default)})? $seen $field: $type $(= $default)?),*
        }
    };
    attr($($derive:path),*) { $(#[$attr:meta])* $vis:vis enum $($shape:tt)* } => {
        #[derive(Debug, serde::Serialize, serde::Deserialize, schemars::JsonSchema $(, $derive)*)]
        #[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
        $(#[$attr])*
        $vis enum $($shape)*
    };
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[schemars(extend("x-result" = stringify!(Failure)))]
#[display("{}{message}", run.as_ref().map_or_else(String::new, |run| format!("run {}: ", run.id)))]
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

impl<T: fmt::Debug> Error for Failure<T> {}

impl From<DeploymentError> for Failure {
    fn from(error: DeploymentError) -> Self { Self::new(&error, None) }
}

#[report(Clone, derive_more::Display)]
#[display("run {id} in {environment}\n")]
pub struct RunHandle {
    pub environment: Name,
    pub id: Uuid,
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

#[report(Clone, PartialEq, Eq, derive_more::Display)]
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

#[report(Clone, PartialEq, Eq, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("{environment}{}{selection}", located(place.as_ref()))]
pub struct SuggestedRemoval {
    pub environment: Name,
    pub selection: RemovalSelection,
    #[serde(rename = "in", skip_serializing_if = "Option::is_none")]
    pub place: Option<SuggestedPlace>,
}

#[report(Clone, PartialEq, Eq, derive_more::Display)]
#[serde(deny_unknown_fields)]
pub enum RemovalSelection {
    #[display("{}", delete.iter().format_with("", |data, out| out(&argument("delete", data))))]
    Obsolete { delete: BTreeSet<Address> },
    #[display(" --workloads")]
    Workloads,
}

impl Default for RemovalSelection {
    fn default() -> Self { Self::Obsolete { delete: BTreeSet::new() } }
}

#[report(Clone, PartialEq, Eq, derive_more::Display)]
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

#[report(Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SuggestedPlace {
    pub directory: PathBuf,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn located(place: Option<&SuggestedPlace>) -> impl fmt::Display { prefixed("", place.map(|place| argument("directory", place.directory.display()))) }

fn argument(option: &str, value: impl fmt::Display) -> impl fmt::Display { fmt::from_fn(move |out| write!(out, " --{option}={}", shlex::try_quote(&value.to_string()).map_err(|_| fmt::Error)?)) }

pub(crate) fn is_empty<'field, Field>(field: &'field Field) -> bool
where &'field Field: IntoIterator {
    field.into_iter().next().is_none()
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use report;
