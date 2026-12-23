use core::{fmt, iter};
use std::error::Report;
use std::io;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use sysexits::ExitCode;
use zirbana::catalog::Member;
use zirbana::category::Category;
use zirbana::errors::Refusal;
use zirbana::identity::{Kind, Owner, reserved};
use zirbana::measure::Duration;
use zirbana::names::Name;
use zirbana::process::Signal;
use zirbana::secret::Generated;
use zirbana_build::ImageError;
use zirbana_docker::DockerError;
use zirbana_docker::access::GROUP;
use zirbana_placement::PlanError;
use zirbana_service_manager::SupervisorError;
use zirbana_shares::errors::ShareFailure;
use zirbana_state::errors::StateFailure;
use zirbana_state::unit::Scope;

use crate::application::LaunchFailure;
use crate::metrics::CollectionError;
use crate::network::connectivity::PathError;
use crate::report::Plan;
use crate::{continuity, retirement, rollback};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Exchange {
    #[display("start")]
    Start,
    #[display("hold of the session label")]
    Hold,
    #[display("fixture exchange")]
    Fixture,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
pub enum Operation {
    #[display("count this computer's processors")]
    Count,
    #[display("listen for signals")]
    Signal,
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
    #[error("could not apply schema {schema} in database {database}{}", match completed.as_slice() {
        [] => String::new(),
        names => format!(" after applying {}", names.iter().format(", ")),
    })]
    SchemaApply {
        database: String,
        schema: String,
        completed: Vec<String>,
        #[source]
        source: Box<Self>,
    },
    #[error("the PostgreSQL helper also failed to close: {}", Report::new(cleanup.as_ref()))]
    HelperCleanup {
        #[source]
        source: Box<Self>,
        cleanup: Box<DockerError>,
    },
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error(transparent)]
    Supervisor(#[from] SupervisorError),
    #[error(transparent)]
    Machine(#[from] zirbana_machine::MachineError),
    #[error(transparent)]
    Shares(#[from] ShareFailure),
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
    #[error(transparent)]
    Terminal(#[from] zirbana_terminal::TerminalError),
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
    Metrics(#[from] CollectionError),
    #[error("one or more machines, containers or endpoints could not be sampled")]
    PartialMetrics,
    #[error("the plan contains unresolved observations or unsatisfied placement constraints")]
    PartialPlan(Box<Plan>),
    #[error("the session process failed during {exchange}")]
    Session { exchange: Exchange, source: zirbana_leases::SessionError },
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Driver(NEVec<DriverError>),
    #[error("could not write a value as JSON")]
    Encode(#[from] serde_json::Error),
    #[error("could not read the recorded JSON value")]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("app `{app}` {reason}")]
    AppOption { app: Name, reason: String },
    #[error("{target}: {reason}")]
    Unsupported { target: Name, reason: String },
    #[error("{}", .0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Applications(NEVec<LaunchFailure>),
    #[error("{}", .0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Observations(NEVec<Self>),
    #[error("{}", _0.iter().format_with("\n", |(machine, error), line| line(&format_args!("machine {machine}: {}", Report::new(error)))))]
    Machines(NEVec<(Name, Self)>),
    #[error("{}", _0.iter().format_with("\n", |(network, error), line| line(&format_args!("network {network}: {}", Report::new(error)))))]
    Networks(NEVec<(Name, Self)>),
    #[error("{}", _0.iter().format_with("\n", |(asset, error), line| line(&format_args!("{asset}: {}", Report::new(error)))))]
    Assets(NEVec<(zirbana::machine::assets::AssetKey, Self)>),
    #[error("{}", _0.iter().format_with("\n", |(app, failure), line| line(&format_args!("app `{app}`: {}", Report::new(failure)))))]
    Resources(NEVec<(Name, zirbana_bindings::application::ProjectError)>),
    #[error(transparent)]
    Store(#[from] StateFailure),
    #[error(transparent)]
    Ssh(#[from] zirbana_ssh::SshError),
    #[error(transparent)]
    Vendors(#[from] zirbana_vendors::VendorsError),
    #[error(transparent)]
    Private(#[from] std::sync::Arc<PathError>),
    #[error(transparent)]
    Backup(#[from] continuity::BackupError),
    #[error(transparent)]
    Retirement(Box<retirement::RemovalError>),
    #[error(transparent)]
    Rollback(Box<rollback::RestoreError>),
    #[error("backend `{backend}` has no remote state bucket")]
    FileState { backend: Name },
    #[error("this engine makes no fixture of a {category} yet")]
    Unfixed { category: Category },
    #[error("cleanup also failed: {}", Report::new(cleanup.as_ref()))]
    Cleanup { source: Box<Self>, cleanup: Box<Self> },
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery<'error> {
    Unlock(&'error Scope),
    Replan,
    ResumeRetirement,
    VerifyBackup,
    InspectState,
}

impl DeploymentError {
    pub fn into_refusals(self) -> Result<(Option<Name>, NEVec<Refusal>), Self> {
        match self {
            Self::Refused { environment, refusals } => Ok((environment, refusals)),
            Self::Driver(errors) => {
                let mut refusals = Vec::new();
                for error in &errors {
                    let DriverError::Plan(plan) = error else { return Err(Self::Driver(errors)) };
                    let PlanError::Refused(found) = plan.as_ref() else { return Err(Self::Driver(errors)) };
                    refusals.extend(found.iter().cloned());
                }
                NEVec::try_from_vec(refusals).map(|found| (None, found)).ok_or(Self::Driver(errors))
            }
            other => Err(other),
        }
    }

    #[must_use]
    pub fn recovery(&self) -> Option<Recovery<'_>> {
        fn store(error: &StateFailure) -> Option<Recovery<'_>> {
            match error {
                StateFailure::Held { unit, .. } => Some(Recovery::Unlock(unit)),
                StateFailure::Changed { .. } | StateFailure::Stale { .. } => Some(Recovery::Replan),
                StateFailure::Occupied { .. } | StateFailure::Operation { .. } | StateFailure::ImportUnconfirmed { .. } => Some(Recovery::InspectState),
                StateFailure::Independent(errors) => errors.iter().find_map(store),
                StateFailure::Unreleased { source, release } => store(source).or_else(|| store(release)),
                _ => None,
            }
        }
        match self {
            Self::Store(error) => store(error),
            Self::Retirement(error) => match error.as_ref() {
                retirement::RemovalError::ProviderPending => Some(Recovery::ResumeRetirement),
                retirement::RemovalError::Drift | retirement::RemovalError::DifferentEngine { .. } => Some(Recovery::Replan),
                retirement::RemovalError::Deploying(_) => Some(Recovery::InspectState),
                _ => None,
            },
            Self::Backup(continuity::BackupError::Missing { .. } | continuity::BackupError::Independent(_)) => Some(Recovery::VerifyBackup),
            Self::Applications(errors) => errors.iter().find_map(|error| error.source.recovery()),
            Self::Machines(errors) | Self::Networks(errors) => errors.iter().find_map(|(_, error)| error.recovery()),
            Self::Assets(errors) => errors.iter().find_map(|(_, error)| error.recovery()),
            Self::Observations(errors) => errors.iter().find_map(Self::recovery),
            Self::Cleanup { source, cleanup } => source.recovery().or_else(|| cleanup.recovery()),
            _ => None,
        }
    }

    pub(crate) fn observations(errors: NEVec<Self>) -> Self {
        match errors.len() {
            core::num::NonZero::<usize>::MIN => errors.into_nonempty_iter().next().0,
            _ => Self::Observations(errors),
        }
    }

    pub(crate) fn cleanup(self, cleanup: impl Into<Self>) -> Self { Self::Cleanup { source: Box::new(self), cleanup: Box::new(cleanup.into()) } }

    pub(crate) fn cleaned<T>(result: Result<T, Self>, cleanup: Result<(), Self>) -> Result<T, Self> {
        match (result, cleanup) {
            (Err(source), Err(failure)) => Err(source.cleanup(failure)),
            (result, Ok(())) => result,
            (Ok(_), Err(failure)) => Err(failure),
        }
    }

    pub(crate) fn absent(document: &zirbana::definition::Document, name: &Name) -> Self {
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

impl From<ShareFailure> for DeploymentError {
    fn from(value: ShareFailure) -> Self { DriverError::from(value).into() }
}

impl<E> From<NEVec<E>> for DeploymentError
where DriverError: From<E>
{
    fn from(value: NEVec<E>) -> Self { Self::Driver(value.into_nonempty_iter().map(DriverError::from).collect()) }
}

impl From<&DriverError> for ExitCode {
    fn from(error: &DriverError) -> Self {
        match error {
            DriverError::SchemaApply { source, .. } | DriverError::HelperCleanup { source, .. } => source.as_ref().into(),
            DriverError::Unshared { .. } => Self::Unavailable,
            DriverError::Plan(_) => Self::DataErr,
            DriverError::Docker(source) => source.into(),
            DriverError::Image(source) => source.into(),
            DriverError::Supervisor(source) => source.into(),
            DriverError::Machine(error) => error.into(),
            DriverError::Shares(source) => source.into(),
            DriverError::Io(source) => source.kind().into(),
        }
    }
}

impl From<DeploymentError> for ExitCode {
    fn from(value: DeploymentError) -> Self {
        match value {
            DeploymentError::Io { operation: Operation::Signal | Operation::Run, source } | DeploymentError::File(source) => source.into(),
            DeploymentError::Regroup(_)
            | DeploymentError::NoDocker { .. }
            | DeploymentError::Metrics(_)
            | DeploymentError::PartialMetrics
            | DeploymentError::PartialPlan(_)
            | DeploymentError::Retirement(_)
            | DeploymentError::Backup(_)
            | DeploymentError::Private(_)
            | DeploymentError::Unplaced { .. }
            | DeploymentError::Unfixed { .. }
            | DeploymentError::Applications(_)
            | DeploymentError::Formless { .. } => Self::Unavailable,
            DeploymentError::Io { operation: Operation::Count, source: _ } => Self::OsErr,
            DeploymentError::Resources(errors) => Self::from(&errors.first().1),
            DeploymentError::Encode(_) | DeploymentError::Undrawn { .. } => Self::Software,
            DeploymentError::Destination { .. } | DeploymentError::Absent { .. } | DeploymentError::Stranger { .. } | DeploymentError::FileState { .. } => Self::Usage,
            DeploymentError::Unset(_) => Self::Config,
            DeploymentError::Decode(_)
            | DeploymentError::Rollback(_)
            | DeploymentError::AppOption { .. }
            | DeploymentError::Unsupported { .. }
            | DeploymentError::Refused { .. }
            | DeploymentError::Unexposed { .. } => Self::DataErr,
            DeploymentError::Session { .. } => Self::Protocol,
            DeploymentError::Driver(errors) => errors.first().into(),
            DeploymentError::Observations(errors) => Self::from(errors.into_nonempty_iter().next().0),
            DeploymentError::Cleanup { source, .. } => (*source).into(),
            DeploymentError::Networks(errors) | DeploymentError::Machines(errors) => {
                let ((_, first), _) = errors.into_nonempty_iter().next();
                Self::from(first)
            }
            DeploymentError::Assets(errors) => {
                let ((_, first), _) = errors.into_nonempty_iter().next();
                Self::from(first)
            }
            DeploymentError::Vendors(source) => Self::from(&source),
            DeploymentError::Store(error) => Self::from(&error),
            DeploymentError::Ssh(error) => Self::from(&error),
            DeploymentError::Terminal(source) => source.kind().into(),

            DeploymentError::Ended { .. } => Self::TempFail,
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
