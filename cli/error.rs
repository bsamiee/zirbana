use core::fmt;
use core::num::NonZero;
use std::error::Report;
use std::io;
use std::process::{ExitStatus, ExitStatusError};

use itertools::Itertools;
use nonempty_collections::NEVec;
use sysexits::ExitCode;
use tracing_subscriber::filter::ParseError;
use zirbana_deployment::delivery::{GitHubError, PreviewError};
use zirbana_deployment::{Cancel, DeploymentError, Recovery};
use zirbana_document::names::Name;
use zirbana_document::source::{Located, Site};
use zirbana_state::error::StateFailure;

use crate::definition::{Language, Output};

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub(crate) enum Found {
    #[display("this directory holds no definition, `{}` or `{}`", Language::TypeScript.file(), Language::Python.file())]
    Neither,
    #[display("this directory holds both `{}` and `{}`, where a definition is one file", Language::TypeScript.file(), Language::Python.file())]
    Both,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub(crate) enum Operation {
    #[display("start a runtime")]
    Runtime,
    #[display("resolve the project directory")]
    Directory,
    #[display("locate the engine executable")]
    Engine,
    #[display("create the temporary workspace")]
    Scratch,
    #[display("prepare declaration dependencies")]
    DeclarationDependencies,
    #[display("read the delivery event")]
    Event,
    #[display("open session input and output")]
    SessionStreams,
    #[display("listen for signals")]
    Signal,
    #[display("bind the observation listener")]
    ObserveBind,
    #[display("report the observation listener")]
    ObserveStatus,
    #[display("serve the observation receiver")]
    ObserveServe,
    #[display("read the definition")]
    Read,
    #[display("print the document")]
    PrintDocument,
    #[display("start the scheduled backup")]
    ScheduledBackup,
    #[display("restart under the Docker group")]
    Regroup,
    #[display("start captured command execution")]
    Capture,
    #[display("print the report")]
    Report,
    #[display("start {}", _0.program())]
    Start(Language),
}

impl Operation {
    pub(crate) const fn failure(self, source: io::Error) -> CliError { CliError::Io { operation: self, source } }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum CliError {
    #[error("could not {operation}")]
    Io { operation: Operation, source: io::Error },
    #[error("`ZIRBANA_LOG` holds no filter of events")]
    Log(#[from] ParseError),
    #[error(transparent)]
    Definition(#[from] DefinitionError),
    #[error(transparent)]
    Deployment(#[from] DeploymentError),
    #[error(transparent)]
    Session(#[from] zirbana_deployment::session::Failure),
    #[error(transparent)]
    SessionEndpoint(#[from] zirbana_session::SessionError),
    #[error(transparent)]
    Mcp(#[from] McpError),
    #[error(transparent)]
    Delivery(Box<DeliveryFailure>),
    #[error(transparent)]
    Observation(#[from] zirbana_deployment::observation::Failure),
    #[error("no retained archive for {0}")]
    ArchiveMissing(zirbana_deployment::continuity::Database),
    #[error("some {0} remain unresolved")]
    Partial(&'static str),
    #[error("select an environment or use a saved retirement plan")]
    RetirementSelection,
    #[error("select an environment or use a saved rollback plan")]
    RollbackSelection,
    #[error("a home directory is required through `HOME` or `--home`")]
    MissingHome,
    #[error("{}", _0.iter().format_with("\n", |error, line| line(&Report::new(error))))]
    Multiple(Box<NEVec<Self>>),
    #[error("cleanup also failed: {}", Report::new(cleanup.as_ref()))]
    Cleanup { source: Box<Self>, cleanup: Box<Self> },
    #[error(transparent)]
    Supervisor(#[from] zirbana_supervisor::SupervisorError),
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum DeliveryFailure {
    #[error(transparent)]
    GitHub(#[from] GitHubError),
    #[error(transparent)]
    Preview(#[from] PreviewError),
    #[error("could not identify a GitHub repository; supply --repository owner/name")]
    DeliveryRepository,
    #[error("select an environment or declare GitHub delivery")]
    DeliveryEnvironment,
    #[error("declare a GitHub Actions runner or pass its label to --runner")]
    WorkflowRunner,
    #[error("GitHub event {0} does not select a delivery operation")]
    DeliveryEvent(String),
    #[error(transparent)]
    EventPayload(serde_path_to_error::Error<serde_json::Error>),
    #[error("the selected GitHub revision changed while delivery prepared it")]
    RevisionAdvanced,
    #[error("the applied release has no GitHub source receipt")]
    UnrecordedRelease,
    #[error("the checkout read backend {actual}, expected {expected}")]
    CheckoutBackend { expected: Name, actual: Name },
    #[error("{program} could not prepare the declaration dependencies: {status}")]
    DeclarationDependencies { program: &'static str, status: ExitStatus },
    #[error("the declaration environment could not be added to PATH")]
    DeclarationPath(#[from] std::env::JoinPathsError),
    #[error("declaration dependency inputs select multiple package managers: {}", .0.iter().format(", "))]
    PackageManagers(Vec<&'static str>),
    #[error("a preview template and lifetime must be provided together")]
    PreviewSettings,
}

impl From<DeliveryFailure> for CliError {
    fn from(error: DeliveryFailure) -> Self {
        match error {
            DeliveryFailure::Preview(PreviewError::Deployment(source)) => Self::Deployment(source),
            failure => Self::Delivery(Box::new(failure)),
        }
    }
}

impl From<GitHubError> for CliError {
    fn from(error: GitHubError) -> Self { DeliveryFailure::GitHub(error).into() }
}

impl From<PreviewError> for CliError {
    fn from(error: PreviewError) -> Self { DeliveryFailure::Preview(error).into() }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum DefinitionError {
    #[error("{found}")]
    Definitions { found: Found },
    #[error("definition `{}` failed", language.file())]
    Failed { language: Language, source: ExitStatusError },
    #[error("definition `{}` ended before {output} was written", language.file())]
    Unwritten { language: Language, output: Output },
    #[error("definition `{}` wrote a map of its records' sites this engine cannot read", language.file())]
    Unmapped { language: Language, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{}", fmt::from_fn(|out| site(written.as_ref(), out)))]
    Shaped { source: serde_path_to_error::Error<serde_json::Error>, written: Option<Site> },
    #[error("{}", _0.iter().format_with("\n", |located, line| line(&diagnostic(located))))]
    Refused(NEVec<Located>),
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum McpError {
    #[error("could not open the MCP transport")]
    Initialize(#[source] Box<rmcp::service::ServerInitializeError>),
    #[error("the MCP transport task ended")]
    Serve(#[from] tokio::task::JoinError),
    #[error("the MCP transport stopped unexpectedly")]
    Stopped,
}

impl From<octocrab::Error> for CliError {
    fn from(error: octocrab::Error) -> Self { Self::from(GitHubError::from(error)) }
}

impl From<CliError> for ExitCode {
    fn from(value: CliError) -> Self {
        match value {
            CliError::Io { operation: Operation::Start(_), .. } | CliError::Mcp(_) | CliError::Partial(_) => Self::Unavailable,
            CliError::Io { source, .. } => source.into(),
            CliError::Log(_) | CliError::MissingHome | CliError::RetirementSelection | CliError::RollbackSelection => Self::Usage,
            CliError::Definition(DefinitionError::Definitions { found: Found::Neither }) => Self::NoInput,
            CliError::Definition(DefinitionError::Definitions { found: Found::Both } | DefinitionError::Failed { .. } | DefinitionError::Unwritten { .. } | DefinitionError::Unmapped { .. }) =>
                Self::Config,
            CliError::Definition(DefinitionError::Shaped { .. } | DefinitionError::Refused(_)) => Self::DataErr,
            CliError::Deployment(error) => error.into(),
            CliError::Session(error) => error.into(),
            CliError::SessionEndpoint(error) => match error {
                zirbana_session::SessionError::Detach(source) | zirbana_session::SessionError::FileLimit(source) => source.into(),
                _ => Self::Unavailable,
            },
            CliError::Multiple(errors) => (*errors).into_iter().map(Self::from).max_by_key(|code| (severity(*code), u8::from(*code))).unwrap_or(Self::Unavailable),
            CliError::Cleanup { source, .. } => (*source).into(),
            CliError::ArchiveMissing(_) => Self::NoInput,
            CliError::Delivery(error) => (*error).into(),
            CliError::Observation(error) => error.exit_code(),
            CliError::Supervisor(error) => Self::from(&error),
        }
    }
}

impl From<DeliveryFailure> for ExitCode {
    fn from(error: DeliveryFailure) -> Self {
        match error {
            DeliveryFailure::GitHub(GitHubError::Origin)
            | DeliveryFailure::DeliveryRepository
            | DeliveryFailure::DeliveryEnvironment
            | DeliveryFailure::WorkflowRunner
            | DeliveryFailure::PreviewSettings => Self::Usage,
            DeliveryFailure::UnrecordedRelease => Self::NoInput,
            DeliveryFailure::RevisionAdvanced | DeliveryFailure::Preview(PreviewError::Expired(_) | PreviewError::Changed(_)) => Self::TempFail,
            DeliveryFailure::DeliveryEvent(_) | DeliveryFailure::EventPayload(_) => Self::Protocol,
            DeliveryFailure::CheckoutBackend { .. } => Self::DataErr,
            DeliveryFailure::Preview(PreviewError::Store(error)) => Self::from(&error),
            DeliveryFailure::Preview(PreviewError::Deployment(error)) => error.into(),
            DeliveryFailure::GitHub(_) | DeliveryFailure::Preview(_) | DeliveryFailure::DeclarationDependencies { .. } => Self::Unavailable,
            DeliveryFailure::DeclarationPath(_) | DeliveryFailure::PackageManagers(_) => Self::Config,
        }
    }
}

const fn severity(code: ExitCode) -> u8 {
    match code {
        ExitCode::Software => 5,
        ExitCode::Usage | ExitCode::Config | ExitCode::DataErr | ExitCode::NoPerm => 4,
        ExitCode::TempFail | ExitCode::IoErr | ExitCode::OsErr => 3,
        ExitCode::Ok => 0,
        _ => 2,
    }
}

fn diagnostic(located: &Located) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        site(located.site.as_ref(), out)?;
        write!(out, ": {}", located.refusal)?;
        located.related.iter().try_for_each(|Site(file, line)| write!(out, "\n  related: {}:{line}", file.display()))
    })
}

impl CliError {
    pub(crate) fn cancelled(&self) -> bool {
        match self {
            Self::Deployment(DeploymentError::Ended { cancel: Cancel::Requested, .. }) => true,
            Self::Multiple(errors) => errors.iter().all(Self::cancelled),
            _ => false,
        }
    }

    pub(crate) fn sites(&self) -> Vec<(&Site, bool)> {
        match self {
            Self::Definition(DefinitionError::Shaped { written, .. }) => written.iter().map(|site| (site, false)).collect(),
            Self::Definition(DefinitionError::Refused(diagnostics)) =>
                diagnostics.iter().flat_map(|diagnostic| diagnostic.site.iter().map(|site| (site, false)).chain(diagnostic.related.iter().map(|site| (site, true)))).collect(),
            Self::Multiple(errors) => errors.iter().flat_map(Self::sites).collect(),
            Self::Cleanup { source, cleanup } => source.sites().into_iter().chain(cleanup.sites()).collect(),
            _ => Vec::new(),
        }
    }

    pub(crate) fn multiple(errors: impl IntoIterator<Item = Self>) -> Result<(), Self> {
        match NEVec::try_from_vec(errors.into_iter().collect()) {
            Some(errors) if errors.len() == NonZero::<usize>::MIN => errors.into_iter().next().map_or(Ok(()), Err),
            Some(errors) => Err(Self::Multiple(Box::new(errors))),
            None => Ok(()),
        }
    }

    pub(crate) fn recovery(&self) -> Option<impl fmt::Display + '_> { self.next().map(|action| fmt::from_fn(move |out| write!(out, "{} {action}", env!("CARGO_BIN_NAME")))) }

    fn next(&self) -> Option<RecoveryCommand<'_>> {
        match self {
            Self::Deployment(error) => recovery(error),
            Self::Multiple(errors) => errors.iter().find_map(Self::next),
            Self::Cleanup { source, cleanup } => source.next().or_else(|| cleanup.next()),
            Self::ArchiveMissing(_) => Some(RecoveryCommand::Archives),
            _ => None,
        }
    }
}

enum RecoveryCommand<'error> {
    Unlock(&'error zirbana_state::unit::Scope),
    Apply(&'error Name),
    Inspect,
    Import,
    Repair,
    Replan,
    Retire,
    Archives,
}

impl fmt::Display for RecoveryCommand<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unlock(unit) => write!(out, "unlock {unit}"),
            Self::Apply(environment) => write!(out, "apply {environment}"),
            Self::Inspect => out.write_str("state inspect <environment>"),
            Self::Import => out.write_str("state import <environment>"),
            Self::Repair => out.write_str("state repair <environment>"),
            Self::Replan => out.write_str("plan <environment>"),
            Self::Retire => out.write_str("retire <environment>"),
            Self::Archives => out.write_str("backup list <environment>"),
        }
    }
}

fn recovery(error: &DeploymentError) -> Option<RecoveryCommand<'_>> {
    match error {
        DeploymentError::Store(StateFailure::Occupied { .. }) => Some(RecoveryCommand::Import),
        DeploymentError::Store(StateFailure::Operation { .. }) => Some(RecoveryCommand::Repair),
        DeploymentError::Backup(zirbana_deployment::continuity::BackupError::ScheduleChanged(environment)) => Some(RecoveryCommand::Apply(environment)),
        _ => error.recovery().map(|action| match action {
            Recovery::Unlock(unit) => RecoveryCommand::Unlock(unit),
            Recovery::Replan => RecoveryCommand::Replan,
            Recovery::ResumeRetirement => RecoveryCommand::Retire,
            Recovery::VerifyBackup => RecoveryCommand::Archives,
            Recovery::InspectState => RecoveryCommand::Inspect,
        }),
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn site(written: Option<&Site>, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    match written {
        Some(Site(file, line)) => write!(out, "the definition printed a document this engine refuses, written at {}:{line}", file.display()),
        None => out.write_str("the definition printed a document this engine refuses"),
    }
}
