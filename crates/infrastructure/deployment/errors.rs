use core::{fmt, iter};
use std::error::Report;
use std::io;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use zirbana::app::process::Signal;
use zirbana::diagnostics::SourcePosition;
use zirbana::errors::Refusal;
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana::reference::{Kind, Owner, reserved};
use zirbana_accounts::ProviderError;
use zirbana_backup::RepositoryError;
use zirbana_build::{BuildError, EcosystemError, SourceError};
use zirbana_dns::DnsError;
use zirbana_docker::DockerError;
use zirbana_jobs::JobsError;
use zirbana_lima::LimaError;
use zirbana_machine::docker::GROUP;
use zirbana_object_storage::StorageError;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_postgres::PostgresError;
use zirbana_provisioning::claim;
use zirbana_provisioning::journal::Fault;
use zirbana_provisioning::reconciler::Rejection;
use zirbana_registry::RegistryError;
use zirbana_reverse_proxy::RouteError;
use zirbana_service_manager::ServiceError;
use zirbana_state::errors::StateFailure;
use zirbana_state::journal::OperationTarget;
use zirbana_valkey::ValkeyError;

use crate::accounts::AccountError;
use crate::application::LaunchFailure;
use crate::definition::DefinitionError;
use crate::definition::packages::PackageError;
use crate::delivery::errors::DeliveryError;
use crate::delivery::github::GitHubError;
use crate::delivery::preview::PreviewError;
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
    #[display("serving")]
    Serve,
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
    #[display("print the result")]
    Print,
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
pub enum RecordError {
    #[error("{engine} has no supported client for this account")]
    UnsupportedClient { engine: ServiceEngine },
    #[error("the store's record of `{instance}` holds no {field}")]
    Missing { instance: Name, field: String },
    #[error("cannot transfer data implicitly. {}", _0.iter().format("\n"))]
    Retained(NEVec<String>),
}

impl RecordError {
    pub(crate) fn retained(reasons: impl IntoIterator<Item = String>) -> Result<(), Self> { NEVec::try_from_vec(reasons.into_iter().collect()).map_or(Ok(()), |reasons| Err(Self::Retained(reasons))) }
}

#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    #[error(transparent)]
    Checkout(#[from] crate::ownership::CheckoutError),
    #[error("{queue} has no receiving database on the same machine as {database}")]
    MissingReceiver { queue: Owner, database: String },
    #[error("{owner} requests a {category} without a provisioning driver")]
    Unshared { owner: Owner, category: ServiceKind },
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
    Image(#[from] BuildError),
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[error(transparent)]
    Lima(#[from] LimaError),
    #[error(transparent)]
    Service(#[from] ServiceError),
    #[error(transparent)]
    Machine(#[from] zirbana_machine::MachineError),
    #[error(transparent)]
    DockerPreparation(#[from] zirbana_machine::docker::PreparationError),
    #[error(transparent)]
    Device(#[from] zirbana_docker::devices::DeviceError),
    #[error(transparent)]
    Postgres(#[from] PostgresError),
    #[error("could not reconcile the queues of database `{database}`")]
    Queues { database: String, source: JobsError },
    #[error(transparent)]
    Valkey(#[from] ValkeyError),
    #[error(transparent)]
    ObjectStorage(#[from] StorageError),
    #[error(transparent)]
    ReverseProxy(#[from] RouteError),
    #[error(transparent)]
    Record(#[from] RecordError),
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
    Regroup,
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
    #[error(transparent)]
    Daemon(Box<crate::requests::DaemonError>),
    #[error("Docker is unavailable for project `{backend}`")]
    NoDocker { backend: Name },
    #[error(transparent)]
    Definition(Box<DefinitionError>),
    #[error(transparent)]
    Packages(#[from] PackageError),
    #[error(transparent)]
    Delivery(Box<DeliveryError>),
    #[error(transparent)]
    Observation(#[from] crate::observation::Failure),
    #[error("some {0} remain unresolved")]
    Unresolved(&'static str),
    #[error(transparent)]
    Metrics(Box<CollectionError>),
    #[error("one or more machines, containers or endpoints could not be sampled")]
    PartialMetrics,
    #[error("the plan contains unresolved observations or unsatisfied placement constraints")]
    PartialPlan(Box<Plan>),
    #[error("the session process failed during {exchange}")]
    Session { exchange: Exchange, source: zirbana_leases::LeaseError },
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
    #[error("{target} {reason}")]
    Resource { target: Box<OperationTarget>, reason: String },
    #[error(transparent)]
    Request(Box<zirbana_provisioning::journal::Refusal<OperationTarget>>),
    #[error("{}", .0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Applications(NEVec<LaunchFailure>),
    #[error("{}", .0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Observations(NEVec<Self>),
    #[error("{}", _0.iter().format_with("\n", |(machine, error), line| line(&format_args!("machine {machine}: {}", Report::new(error)))))]
    Machines(NEVec<(Name, Self)>),
    #[error("{}", _0.iter().format_with("\n", |(resource, error), line| line(&format_args!("{resource}: {}", Report::new(error)))))]
    Provisioning(NEVec<(OperationTarget, Self)>),
    #[error("{}", _0.iter().format_with("\n", |(app, failure), line| line(&format_args!("app `{app}`: {}", Report::new(failure)))))]
    Resources(NEVec<(Name, zirbana_configuration::ProjectError)>),
    #[error(transparent)]
    Store(#[from] StateFailure),
    #[error(transparent)]
    Ssh(#[from] zirbana_ssh::SshError),
    #[error(transparent)]
    Account(#[from] AccountError),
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
    Unfixed { category: ServiceKind },
    #[error("cannot generate SQL for app `{app}`")]
    Queries { app: Name, source: Box<zirbana_configuration::queries::QueryError> },
    #[error("cannot describe queries for `{app}.{resource}` in `{}`", .directory.display())]
    QueryFiles { app: Name, resource: zirbana::names::Key, directory: std::path::PathBuf, source: Box<Self> },
    #[error("the PostgreSQL fixture returned no direct application connection")]
    FixtureConnection,
    #[error(transparent)]
    DescribeStatement(#[from] zirbana_postgres::statements::DescribeError),
    #[error("cleanup also failed: {}", Report::new(cleanup.as_ref()))]
    Cleanup { source: Box<Self>, cleanup: Box<Self> },
    #[error(fmt = stranger)]
    Stranger { app: Name, held: Option<NEVec<Name>> },
    #[error("{}", _0.iter().format("\n"))]
    Unset(NEVec<Refusal>),
    #[error("cannot run {engine} on a machine for {category}")]
    UnsupportedEngine { category: ServiceKind, engine: ServiceEngine },
    #[error("the record for `{instance}` lacks the required credentials {}", secrets.iter().format(", "))]
    Undrawn { instance: Name, secrets: NEVec<Generated> },
    #[error("no running container of `{instance}` holds its {secret}")]
    Unexposed { instance: Name, secret: Generated },
    #[error("`{command}` {cancel}, so it stopped waiting on each call it held and started no other")]
    Ended { command: &'static str, cancel: Cancel },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery<'error> {
    Unlock(&'error Name),
    Replan,
    ResumeRetirement,
    VerifyBackup,
    InspectState,
    RepairState,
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
                StateFailure::Held { environment, .. } => Some(Recovery::Unlock(environment)),
                StateFailure::Changed { .. } => Some(Recovery::Replan),
                StateFailure::Operation { .. } => Some(Recovery::RepairState),
                StateFailure::Independent(errors) => errors.iter().find_map(store),
                _ => None,
            }
        }
        match self {
            Self::Store(error) => store(error),
            Self::Request(refusal) => match refusal.fault {
                Fault::Drifted { .. } | Fault::Superseded { .. } => Some(Recovery::Replan),
                Fault::Open { .. } | Fault::Predecessor { .. } | Fault::Unfinished { .. } | Fault::Unresolved { .. } => Some(Recovery::RepairState),
                _ => None,
            },
            Self::Retirement(error) => match error.as_ref() {
                retirement::RemovalError::ProviderPending => Some(Recovery::ResumeRetirement),
                retirement::RemovalError::Drift | retirement::RemovalError::DifferentEngine { .. } => Some(Recovery::Replan),
                retirement::RemovalError::Deploying(_) => Some(Recovery::InspectState),
                _ => None,
            },
            Self::Backup(continuity::BackupError::Repository(RepositoryError::Missing { .. }) | continuity::BackupError::NoArchive(_) | continuity::BackupError::Independent(_)) =>
                Some(Recovery::VerifyBackup),
            Self::Applications(errors) => errors.iter().find_map(|error| error.source.recovery()),
            Self::Machines(errors) => errors.iter().find_map(|(_, error)| error.recovery()),
            Self::Provisioning(errors) => errors.iter().find_map(|(_, error)| error.recovery()),
            Self::Observations(errors) => errors.iter().find_map(Self::recovery),
            Self::Cleanup { source, cleanup } => source.recovery().or_else(|| cleanup.recovery()),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        match self {
            Self::Ended { cancel: Cancel::Requested, .. } => true,
            Self::Observations(errors) => errors.iter().all(Self::is_cancelled),
            _ => false,
        }
    }

    #[must_use]
    pub fn positions(&self) -> Vec<(&SourcePosition, bool)> {
        match self {
            Self::Definition(error) => error.positions(),
            Self::Observations(errors) => errors.iter().flat_map(Self::positions).collect(),
            Self::Cleanup { source, cleanup } => source.positions().into_iter().chain(cleanup.positions()).collect(),
            _ => Vec::new(),
        }
    }

    pub fn all(errors: impl IntoIterator<Item = Self>) -> Result<(), Self> { NEVec::try_from_vec(errors.into_iter().collect()).map_or(Ok(()), |errors| Err(Self::observations(errors))) }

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

    pub(crate) fn absent(document: &zirbana::project::Document, name: &Name) -> Self {
        Self::Absent { environment: name.clone(), held: document.environments.iter().map(|item| item.id.name().clone()).collect() }
    }
}

impl From<crate::development::sessions::Failure> for DeploymentError {
    fn from(value: crate::development::sessions::Failure) -> Self {
        match value {
            crate::development::sessions::Failure::Deployment(source) => source,
            crate::development::sessions::Failure::Endpoint(source) => Self::Session { exchange: Exchange::Serve, source },
            crate::development::sessions::Failure::Operations { preceding: None, failures } => Self::observations(failures),
            crate::development::sessions::Failure::Operations { preceding: Some(first), failures } => {
                let mut all = NEVec::new(Self::from(*first));
                all.extend(failures);
                Self::Observations(all)
            }
        }
    }
}

impl From<GitHubError> for DeploymentError {
    fn from(value: GitHubError) -> Self { DeliveryError::GitHub(value).into() }
}

impl From<PreviewError> for DeploymentError {
    fn from(value: PreviewError) -> Self {
        match value {
            PreviewError::Deployment(source) => source,
            failure => DeliveryError::Preview(failure).into(),
        }
    }
}

impl From<DriverError> for DeploymentError {
    fn from(value: DriverError) -> Self { Self::Driver(NEVec::new(value)) }
}

impl From<SourceError> for DeploymentError {
    fn from(value: SourceError) -> Self { BuildError::from(value).into() }
}

impl From<EcosystemError> for DeploymentError {
    fn from(value: EcosystemError) -> Self { BuildError::from(value).into() }
}

impl From<RepositoryError> for DeploymentError {
    fn from(value: RepositoryError) -> Self { Self::Backup(value.into()) }
}

impl From<DnsError> for DeploymentError {
    fn from(value: DnsError) -> Self { Self::Account(value.into()) }
}

impl Rejection for DeploymentError {
    fn rejected(&self) -> bool {
        match self {
            Self::Account(source) => source.rejected(),
            Self::Resource { .. } | Self::Retirement(_) | Self::Unsupported { .. } => true,
            _ => false,
        }
    }
}

impl From<claim::Failure> for DeploymentError {
    fn from(value: claim::Failure) -> Self {
        match value {
            claim::Failure::State(source) => Self::Store(source),
            claim::Failure::Record(source) => Self::Decode(source),
        }
    }
}

impl From<ProviderError> for DeploymentError {
    fn from(value: ProviderError) -> Self { Self::Account(value.into()) }
}

macro_rules! converted {
    ($($source:ty => |$value:ident| $error:expr),+ $(,)?) => {$(
        impl From<$source> for DeploymentError {
            fn from($value: $source) -> Self { $error }
        }
    )+};
}

converted! {
    zirbana_provisioning::journal::Refusal<OperationTarget> => |value| Self::Request(Box::new(value)),
    CollectionError => |value| Self::Metrics(Box::new(value)),
    crate::ownership::CheckoutError => |value| DriverError::from(value).into(),
    crate::requests::DaemonError => |value| Self::Daemon(Box::new(value)),
    DefinitionError => |value| Self::Definition(Box::new(value)),
    DeliveryError => |value| Self::Delivery(Box::new(value)),
    PlanError => |value| DriverError::from(value).into(),
    DockerError => |value| DriverError::from(value).into(),
    BuildError => |value| DriverError::from(value).into(),
    RegistryError => |value| DriverError::from(value).into(),
    LimaError => |value| DriverError::from(value).into(),
    ServiceError => |value| DriverError::from(value).into(),
    zirbana_machine::MachineError => |value| DriverError::from(value).into(),
    PostgresError => |value| DriverError::from(value).into(),
    StorageError => |value| DriverError::from(value).into(),
    RouteError => |value| DriverError::from(value).into(),
    RecordError => |value| DriverError::from(value).into(),
}

impl<E> From<NEVec<E>> for DeploymentError
where DriverError: From<E>
{
    fn from(value: NEVec<E>) -> Self { Self::Driver(value.into_nonempty_iter().map(DriverError::from).collect()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn refused(target: &OperationTarget, reason: impl Into<String>) -> DeploymentError { DeploymentError::Resource { target: Box::new(target.clone()), reason: reason.into() } }

#[expect(clippy::ref_option, reason = "`thiserror` hands each field of a variant to its `fmt` function by reference")]
fn stranger(app: &Name, held: &Option<NEVec<Name>>, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    match held {
        Some(names) => write!(out, "the definition holds no app `{app}`, where it holds {}", names.iter().format_with(", ", |name, to| to(&format_args!("`{name}`")))),
        None => write!(out, "the definition holds no app, so none named `{app}`"),
    }
}
