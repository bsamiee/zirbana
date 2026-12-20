use core::{fmt, iter};
use std::error::Report;
use std::io;
use std::path::PathBuf;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use sysexits::ExitCode;
use zirbana_docker::access::GROUP;
use zirbana_docker::error::DockerError;
use zirbana_document::catalog::Member;
use zirbana_document::category::Category;
use zirbana_document::error::Refusal;
use zirbana_document::identity::{Kind, Owner, reserved};
use zirbana_document::measure::Duration;
use zirbana_document::names::Name;
use zirbana_document::process::Signal;
use zirbana_document::secret::Generated;
use zirbana_image::error::ImageError;
use zirbana_plan::error::PlanError;
use zirbana_shares::error::SharesError;
use zirbana_state::error::StateError;
use zirbana_supervisor::error::SupervisorError;

use crate::application::ApplicationFailure;
use crate::bindings::cargo::Unrooted;
use crate::metrics::MetricsError;
use crate::network::connectivity::ConnectivityError;
use crate::report::Plan;
use crate::{continuity, retirement, rollback};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Exchange {
    #[display("start")]
    Start,
    #[display("hold of the session label")]
    Hold,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
pub enum Operation {
    #[display("start the session process")]
    Start,
    #[display("count this computer's processors")]
    Count,
    #[display("reach the session process at `{}`", _0.display())]
    Connect(PathBuf),
    #[display("relay the command's output to the caller")]
    Output,
    #[display("listen for signals")]
    Signal,
    #[display("open a pseudo-terminal")]
    Terminal,
    #[display("run the command")]
    Run,
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Cancel {
    #[display("was cancelled by the caller")]
    Requested,
    #[display("passed the backend's `timeout` of {_0}")]
    Timeout(Duration),
    #[display("took `{_0}`")]
    Signal(Signal),
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    #[error("{owner} requests a {category} without a provisioning driver")]
    Unshared { owner: Owner, category: Category },
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error(transparent)]
    Supervisor(#[from] SupervisorError),
    #[error(transparent)]
    Machine(#[from] zirbana_machine::error::MachineError),
    #[error(transparent)]
    Shares(#[from] SharesError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Plan(Box<PlanError>),
}

impl From<bollard::errors::Error> for DriverError {
    fn from(value: bollard::errors::Error) -> Self { Self::Docker(value.into()) }
}

impl From<PlanError> for DriverError {
    fn from(value: PlanError) -> Self { Self::Plan(Box::new(value)) }
}

impl From<DriverError> for NEVec<DriverError> {
    fn from(value: DriverError) -> Self { Self::new(value) }
}

#[derive(Debug, thiserror::Error)]
pub enum DeploymentError {
    #[error("restart the process under group `{GROUP}` to use Docker")]
    Regroup(Box<std::process::Command>),
    #[error("could not {operation}")]
    Io { operation: Operation, source: io::Error },
    #[error(transparent)]
    File(#[from] io::Error),
    #[error("{}", refusals.iter().format("\n"))]
    Refused { refusals: NEVec<Refusal>, environment: Option<Name> },
    #[error("the definition holds no environment `{environment}`, where it holds {}",
        iter::chain(reserved(Kind::Environment), held.iter().map(AsRef::<str>::as_ref)).format_with(", ", |name, out| out(&format_args!("`{name}`"))))]
    Absent { environment: Name, held: Vec<Name> },
    #[error("cannot resolve a deployment machine for `{environment}`")]
    Unplaced { environment: Name },
    #[error("cannot select `{name}`: {reason}")]
    Destination { name: String, reason: String },
    #[error("Docker is unavailable for project `{backend}`")]
    NoDocker { backend: Name },
    #[error(transparent)]
    Metrics(#[from] MetricsError),
    #[error("one or more machines or containers could not be sampled")]
    PartialMetrics,
    #[error("the plan contains unresolved observations or unsatisfied placement constraints")]
    PartialPlan(Box<Plan>),
    #[error("the session process failed during {exchange}")]
    Session { exchange: Exchange, source: zirbana_session::error::LeaseError },
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Driver(NEVec<DriverError>),
    #[error("could not write a value as JSON")]
    Encode(#[from] serde_json::Error),
    #[error("app `{app}` {reason}")]
    AppOption { app: Name, reason: String },
    #[error("{target}: {reason}")]
    Unsupported { target: Name, reason: String },
    #[error("{}", .0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Applications(NEVec<ApplicationFailure>),
    #[error("{}", _0.iter().format_with("\n", |(machine, error), line| line(&format_args!("machine {machine}: {}", Report::new(error)))))]
    Machines(NEVec<(Name, Self)>),
    #[error("{}", _0.iter().format_with("\n", |(network, error), line| line(&format_args!("network {network}: {}", Report::new(error)))))]
    Networks(NEVec<(Name, Self)>),
    #[error("could not write the file app `{app}` reads its resources through")]
    Resources { app: Name, source: zirbana_codegen::error::CodegenError },
    #[error("could not place the module app `{app}` reads its resources through")]
    Module { app: Name, source: Unrooted },
    #[error(transparent)]
    Store(#[from] StateError),
    #[error(transparent)]
    Ssh(#[from] zirbana_ssh::error::SshError),
    #[error(transparent)]
    Vendors(#[from] zirbana_vendors::error::VendorsError),
    #[error(transparent)]
    Network(#[from] zirbana_vendors::network::Error),
    #[error(transparent)]
    Private(#[from] std::sync::Arc<ConnectivityError>),
    #[error(transparent)]
    Backup(#[from] continuity::BackupError),
    #[error("could not release the state claim after the operation failed: {release}")]
    StateClaim { source: Box<Self>, release: Box<StateError> },
    #[error(transparent)]
    Retirement(Box<retirement::RetirementError>),
    #[error(transparent)]
    Rollback(Box<rollback::RollbackError>),
    #[error("backend `{backend}` has no remote state bucket")]
    FileState { backend: Name },
    #[error("this engine makes no fixture of a {category} yet")]
    Unfixed { category: Category },
    #[error("fixture cleanup failed: {cleanup}")]
    FixtureCleanup { source: Box<Self>, cleanup: Box<Self> },
    #[error(fmt = stranger)]
    Stranger { app: Name, held: Option<NEVec<Name>> },
    #[error("{}", _0.iter().format("\n"))]
    Unset(NEVec<Refusal>),
    #[error("the catalog holds no form of member `{member}` on a machine for a {category}")]
    Formless { category: Category, member: Member },
    #[error("the store's record of `{instance}` holds no {}, which its form draws", secrets.iter().format(", "))]
    Undrawn { instance: Name, secrets: NEVec<Generated> },
    #[error("no running container of `{instance}` holds its {secret}")]
    Unexposed { instance: Name, secret: Generated },
    #[error("`{command}` {cancel}, so it stopped waiting on each call it held and started no other")]
    Ended { command: &'static str, cancel: Cancel },
}

impl DeploymentError {
    pub(crate) fn absent(document: &zirbana_document::definition::Document, name: &Name) -> Self {
        Self::Absent { environment: name.clone(), held: document.environments.iter().map(|item| item.id.name().clone()).collect() }
    }
}

impl From<DriverError> for DeploymentError {
    fn from(value: DriverError) -> Self { Self::Driver(NEVec::new(value)) }
}

impl From<PlanError> for DeploymentError {
    fn from(value: PlanError) -> Self { DriverError::from(value).into() }
}

impl From<DockerError> for DeploymentError {
    fn from(value: DockerError) -> Self { DriverError::from(value).into() }
}

impl From<ImageError> for DeploymentError {
    fn from(value: ImageError) -> Self { DriverError::from(value).into() }
}

impl From<SupervisorError> for DeploymentError {
    fn from(value: SupervisorError) -> Self { DriverError::from(value).into() }
}

impl From<SharesError> for DeploymentError {
    fn from(value: SharesError) -> Self { DriverError::from(value).into() }
}

impl<E> From<NEVec<E>> for DeploymentError
where DriverError: From<E>
{
    fn from(value: NEVec<E>) -> Self { Self::Driver(value.into_nonempty_iter().map(DriverError::from).collect()) }
}

impl From<DeploymentError> for ExitCode {
    fn from(value: DeploymentError) -> Self {
        let driver = |error: &DriverError| match error {
            DriverError::Unshared { .. } => Self::Unavailable,
            DriverError::Plan(_) => Self::DataErr,
            DriverError::Docker(source) => source.into(),
            DriverError::Image(source) => source.into(),
            DriverError::Supervisor(source) => source.into(),
            DriverError::Machine(error) => error.into(),
            DriverError::Shares(source) => source.into(),
            DriverError::Io(source) => source.kind().into(),
        };
        match value {
            DeploymentError::Io { operation: Operation::Connect(_) | Operation::Output | Operation::Signal | Operation::Terminal | Operation::Run, source }
            | DeploymentError::File(source) => source.into(),
            DeploymentError::Regroup(_)
            | DeploymentError::Io { operation: Operation::Start, source: _ }
            | DeploymentError::NoDocker { .. }
            | DeploymentError::Metrics(_)
            | DeploymentError::PartialMetrics
            | DeploymentError::PartialPlan(_)
            | DeploymentError::Retirement(_)
            | DeploymentError::Backup(_)
            | DeploymentError::Network(_)
            | DeploymentError::Private(_)
            | DeploymentError::Unplaced { .. }
            | DeploymentError::Unfixed { .. }
            | DeploymentError::Applications(_)
            | DeploymentError::Formless { .. } => Self::Unavailable,
            DeploymentError::Io { operation: Operation::Count, source: _ } => Self::OsErr,
            DeploymentError::Resources { app: _, source } => match source {
                zirbana_codegen::error::CodegenError::Format { .. } => Self::Software,
                _ => Self::DataErr,
            },
            DeploymentError::Encode(_) | DeploymentError::Undrawn { .. } => Self::Software,
            DeploymentError::Destination { .. } | DeploymentError::Absent { .. } | DeploymentError::Stranger { .. } | DeploymentError::FileState { .. } => Self::Usage,
            DeploymentError::Unset(_) => Self::Config,
            DeploymentError::Rollback(_) | DeploymentError::AppOption { .. } | DeploymentError::Unsupported { .. } | DeploymentError::Refused { .. } | DeploymentError::Unexposed { .. } =>
                Self::DataErr,
            DeploymentError::Session { .. } => Self::Protocol,
            DeploymentError::Driver(errors) => driver(errors.first()),
            DeploymentError::StateClaim { source, .. } | DeploymentError::FixtureCleanup { source, .. } => (*source).into(),
            DeploymentError::Networks(errors) | DeploymentError::Machines(errors) => {
                let ((_, first), _) = errors.into_nonempty_iter().next();
                Self::from(first)
            }
            DeploymentError::Vendors(source) => Self::from(&source),
            DeploymentError::Store(error) => Self::from(&error),
            DeploymentError::Ssh(error) => Self::from(&error),

            DeploymentError::Ended { .. } => Self::TempFail,
            DeploymentError::Module { app: _, source } => match source {
                Unrooted::Metadata { manifest: _, source: cargo_metadata::Error::Io(source) } | Unrooted::File(source) => source.into(),
                Unrooted::Metadata { manifest: _, source: cargo_metadata::Error::CargoMetadata { stderr: _ } }
                | Unrooted::Unpackaged { manifest: _ }
                | Unrooted::Backend { holder: _ }
                | Unrooted::Rootless
                | Unrooted::Binless { bin: _ } => Self::DataErr,
                Unrooted::Metadata { manifest: _, source: cargo_metadata::Error::Utf8(_) | cargo_metadata::Error::ErrUtf8(_) | cargo_metadata::Error::Json(_) | cargo_metadata::Error::NoJson } =>
                    Self::Protocol,
            },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::ref_option, reason = "`thiserror` hands each field of a variant to its `fmt` function by reference")]
fn stranger(app: &Name, held: &Option<NEVec<Name>>, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    match held {
        Some(names) => write!(out, "the definition holds no app `{app}`, where it holds {}", names.iter().format_with(", ", |name, to| to(&format_args!("`{name}`")))),
        None => write!(out, "the definition holds no app, so none named `{app}`"),
    }
}
