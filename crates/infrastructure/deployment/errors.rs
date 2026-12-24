use core::num::NonZero;
use core::{fmt, iter};
use std::collections::BTreeSet;
use std::error::Report;
use std::io;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use tokio::time::error::Elapsed;
use validated::Validated;
use zirbana::app::process::Signal;
use zirbana::diagnostics::SourcePosition;
use zirbana::errors::{InvalidValue, Refusal, Subject};
use zirbana::names::Name;
use zirbana::project::DocumentError;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, Kind, Segment, reserved};
use zirbana_accounts::ProviderError;
use zirbana_backup::RepositoryError;
use zirbana_build::{BuildError, EcosystemError, SourceError};
use zirbana_configuration::ProjectError;
use zirbana_dns::DnsError;
use zirbana_docker::DockerError;
use zirbana_jobs::JobsError;
use zirbana_leases::LeaseError;
use zirbana_lima::LimaError;
use zirbana_machine::docker::GROUP;
use zirbana_monitoring::alerts::AlertIdentity;
use zirbana_monitoring::storage::WebhookError;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::Generated;
use zirbana_postgres::PostgresError;
use zirbana_provisioning::execution::{ChangeError, Failure, Fault};
use zirbana_registry::RegistryError;
use zirbana_reverse_proxy::RouteError;
use zirbana_service_manager::ServiceError;
use zirbana_state::StateFailure;
use zirbana_telemetry::storage::RefusedBatch;
use zirbana_valkey::ValkeyError;

use crate::accounts::AccountError;
use crate::continuity::Database;
use crate::definition::DefinitionError;
use crate::definition::packages::PackageError;
use crate::delivery::errors::DeliveryError;
use crate::delivery::github::GitHubError;
use crate::delivery::preview::PreviewError;
use crate::development::checkouts::CheckoutError;
use crate::network::connectivity::PathError;
use crate::report::Plan;
use crate::{retirement, rollback};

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
    #[error("the store's record of `{instance}` holds no {field}")]
    Missing { instance: Name, field: String },
    #[error("cannot transfer data implicitly. {}", _0.iter().format("\n"))]
    Retained(NEVec<String>),
}

impl RecordError {
    pub(crate) fn retained(reasons: impl IntoIterator<Item = String>) -> Result<(), Self> { NEVec::try_from_vec(reasons.into_iter().collect()).map_or(Ok(()), |reasons| Err(Self::Retained(reasons))) }
}

#[derive(Debug, thiserror::Error)]
pub enum DeploymentError {
    #[error("{subject}")]
    At { subject: Subject, source: Box<Self> },
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Failed(NEVec<Self>),
    #[error("cleanup also failed: {}", Report::new(cleanup.as_ref()))]
    Cleanup { source: Box<Self>, cleanup: Box<Self> },
    #[error("{}", refusals.iter().format("\n"))]
    Refused { refusals: NEVec<Refusal>, environment: Option<Name> },
    #[error("the definition holds no {kind} `{name}`{}", listed(*kind, held))]
    Undeclared { kind: Kind, name: Name, held: Vec<Name> },
    #[error("`{command}` {cancel}, so it stopped waiting on each call it held and started no other")]
    Ended { command: &'static str, cancel: Cancel },
    #[error("restart the process under group `{GROUP}` to use Docker")]
    Regroup,
    #[error("could not {operation}")]
    Io { operation: Operation, source: io::Error },
    #[error(transparent)]
    File(#[from] io::Error),
    #[error("could not write a value as JSON")]
    Encode(#[from] serde_json::Error),
    #[error("could not read the recorded JSON value")]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("cannot resolve a deployment machine for `{environment}`")]
    Unplaced { environment: Name },
    #[error("cannot select `{name}`: {reason}")]
    Destination { name: String, reason: String },
    #[error("{target}: {reason}")]
    Unsupported { target: Name, reason: String },
    #[error("{address} {reason}")]
    Resource { address: Box<Address>, reason: String },
    #[error("{0}")]
    Reported(String),
    #[error("app {app} was not released, as {} did not finish", needs.iter().format(", "))]
    Unreleased { app: Name, needs: BTreeSet<Address> },
    #[error(transparent)]
    Change(#[from] ChangeError<Address>),
    #[error("some {0} remain unresolved")]
    Unresolved(&'static str),
    #[error("the saved plan for `{environment}` no longer applies because {reason}")]
    Stale { environment: Name, reason: String },
    #[error("the plan contains unresolved observations or unsatisfied placement constraints")]
    PartialPlan(Box<Plan>),
    #[error("the session process failed during {exchange}")]
    Session { exchange: Exchange, source: LeaseError },
    #[error("cannot generate SQL for app `{app}`")]
    Queries { app: Name, source: Box<zirbana_configuration::queries::QueryError> },
    #[error("cannot describe queries for `{app}.{resource}` in `{}`", .directory.display())]
    QueryFiles { app: Name, resource: zirbana::names::Key, directory: std::path::PathBuf, source: Box<Self> },
    #[error("the record for `{instance}` lacks the required credentials {}", secrets.iter().format(", "))]
    Undrawn { instance: Name, secrets: NEVec<Generated> },
    #[error("no running container of `{instance}` holds its {secret}")]
    Unexposed { instance: Name, secret: Generated },
    #[error("{queue} has no receiving database on the same machine as {database}")]
    MissingReceiver { queue: Address, database: String },
    #[error("could not reconcile the queues of database `{database}`")]
    Queues { database: String, source: JobsError },
    #[error(transparent)]
    Terminal(#[from] zirbana_terminal::TerminalError),
    #[error(transparent)]
    Daemon(Box<crate::requests::DaemonError>),
    #[error(transparent)]
    Definition(Box<DefinitionError>),
    #[error(transparent)]
    Packages(#[from] PackageError),
    #[error(transparent)]
    Configuration(#[from] ProjectError),
    #[error(transparent)]
    Delivery(Box<DeliveryError>),
    #[error(transparent)]
    Telemetry(#[from] zirbana_telemetry::storage::StoreError),
    #[error(transparent)]
    MonitoringSetting(#[from] zirbana_monitoring::InvalidSetting),
    #[error(transparent)]
    Export(#[from] zirbana_telemetry::export::DeliveryError),
    #[error("the endpoint did not answer as the probe expects")]
    ProbeUnavailable,
    #[error("deliver the {} alert", alert.rule)]
    Notification { alert: Box<AlertIdentity>, source: WebhookError },
    #[error("the collector refused {} records of {}: {}", _0.records, _0.signal, _0.reason)]
    RefusedBatch(RefusedBatch),
    #[error("metrics deadline elapsed while attempting to {operation}")]
    Elapsed { operation: &'static str, source: Elapsed },
    #[error(transparent)]
    Store(#[from] StateFailure),
    #[error(transparent)]
    Ssh(#[from] zirbana_ssh::SshError),
    #[error(transparent)]
    Account(#[from] AccountError),
    #[error(transparent)]
    Private(#[from] std::sync::Arc<PathError>),
    #[error("no retained archive for {0}")]
    NoArchive(Database),
    #[error("one or more PostgreSQL backups failed")]
    IncompleteBackup,
    #[error(transparent)]
    Repository(#[from] RepositoryError),
    #[error(transparent)]
    Retirement(Box<retirement::RemovalError>),
    #[error(transparent)]
    Rollback(Box<rollback::RestoreError>),
    #[error(transparent)]
    Checkout(#[from] CheckoutError),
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
    #[error(transparent)]
    Valkey(#[from] ValkeyError),
    #[error(transparent)]
    ReverseProxy(#[from] RouteError),
    #[error(transparent)]
    Record(#[from] RecordError),
    #[error(transparent)]
    Plan(Box<PlanError>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    Unlock,
    Replan,
    ResumeRetirement,
    VerifyBackup,
    InspectState,
    RepairState,
    SettleRequest,
}

impl DeploymentError {
    fn leaves(&self) -> Box<dyn Iterator<Item = &Self> + '_> {
        match self {
            Self::Failed(errors) => Box::new(errors.iter().flat_map(Self::leaves)),
            Self::Cleanup { source, cleanup } => Box::new(source.leaves().chain(cleanup.leaves())),
            Self::At { source, .. } | Self::QueryFiles { source, .. } | Self::Checkout(CheckoutError::Cleanup { source, .. }) => source.leaves(),
            leaf => Box::new(iter::once(leaf)),
        }
    }

    #[must_use]
    pub fn contested(&self) -> Option<&str> { self.leaves().find_map(|leaf| if let Self::Store(StateFailure::Held { address, .. }) = leaf { Some(address.as_str()) } else { None }) }

    #[must_use]
    pub fn recovery(&self) -> Option<(Recovery, Option<&str>)> {
        if let Self::At { subject: Subject::Declared(address), source } = self
            && let [Segment::Environment(name)] = address.segments()
        {
            return source.recovery().map(|(recovery, environment)| (recovery, environment.or(Some(name.as_ref()))));
        }
        self.leaves().find_map(|leaf| match leaf {
            Self::Store(StateFailure::Held { environment, .. }) => Some((Recovery::Unlock, Some(environment.as_str()))),
            Self::Store(StateFailure::Changed { environment, .. }) => Some((Recovery::Replan, Some(environment.as_str()))),
            Self::Stale { environment, .. } => Some((Recovery::Replan, Some(environment.as_ref()))),
            Self::Store(StateFailure::Conflict { .. }) | Self::Change(ChangeError { fault: Fault::Open, .. }) => Some((Recovery::RepairState, None)),
            Self::Change(ChangeError { fault: Fault::Unresolved(_), .. }) => Some((Recovery::SettleRequest, None)),
            Self::Retirement(error) => match error.as_ref() {
                retirement::RemovalError::ProviderPending => Some((Recovery::ResumeRetirement, None)),
                retirement::RemovalError::Drift | retirement::RemovalError::DifferentEngine { .. } => Some((Recovery::Replan, None)),
                retirement::RemovalError::Deploying(_) => Some((Recovery::InspectState, None)),
                _ => None,
            },
            Self::PartialPlan(plan) => plan.inventory()?.failures.iter().find_map(Self::recovery),
            Self::Repository(RepositoryError::Missing { .. }) | Self::NoArchive(_) | Self::IncompleteBackup => Some((Recovery::VerifyBackup, None)),
            _ => None,
        })
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool { self.leaves().all(|leaf| matches!(leaf, Self::Ended { cancel: Cancel::Requested, .. })) }

    #[must_use]
    pub fn positions(&self) -> Vec<(&SourcePosition, bool)> {
        self.leaves()
            .flat_map(|leaf| match leaf {
                Self::Definition(error) => error.positions(),
                _ => Vec::new(),
            })
            .collect()
    }

    pub fn all(errors: impl IntoIterator<Item = Self>) -> Result<(), Self> { NEVec::try_from_vec(errors.into_iter().collect()).map_or(Ok(()), |errors| Err(errors.into())) }

    pub(crate) fn owned(failures: impl IntoIterator<Item = (Option<Address>, Self)>) -> Result<(), Self> {
        Self::all(failures.into_iter().map(|(owner, error)| match owner {
            Some(owner) => error.at(owner),
            None => error,
        }))
    }

    pub(crate) fn each(segment: impl Fn(Name) -> Segment, failures: impl IntoIterator<Item = (Name, Self)>) -> Result<(), Self> {
        Self::all(failures.into_iter().map(|(name, error)| error.at(segment(name))))
    }

    #[must_use]
    pub fn at(self, subject: impl Into<Subject>) -> Self { Self::At { subject: subject.into(), source: Box::new(self) } }

    pub(crate) fn within(self, environment: Option<Name>) -> Self {
        match (self.recovery(), environment) {
            (Some((_, None)), Some(name)) => self.at(Segment::Environment(name)),
            _ => self,
        }
    }

    pub(crate) fn contained<T>(result: Result<T, Self>) -> Result<Result<T, Self>, Self> {
        match result {
            Err(error @ Self::Store(_)) => Err(error),
            result => Ok(result),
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
}

impl<E> From<NEVec<E>> for DeploymentError
where Self: From<E>
{
    fn from(failures: NEVec<E>) -> Self {
        match failures.len() {
            NonZero::<usize>::MIN => failures.into_nonempty_iter().next().0.into(),
            _ => Self::Failed(failures.into_nonempty_iter().map(Self::from).collect()),
        }
    }
}

impl From<DocumentError> for DeploymentError {
    fn from(error: DocumentError) -> Self {
        match error {
            DocumentError::Rules { refusals, .. } => Self::Refused { refusals, environment: None },
            DocumentError::Shape(source) => source.into(),
        }
    }
}

impl From<PlanError> for DeploymentError {
    fn from(value: PlanError) -> Self {
        match value {
            PlanError::Refused(refusals) => Self::Refused { refusals, environment: None },
            value => Self::Plan(Box::new(value)),
        }
    }
}

macro_rules! converted {
    ($($source:ty => |$value:ident| $error:expr),+ $(,)?) => {$(
        impl From<$source> for DeploymentError {
            fn from($value: $source) -> Self { $error }
        }
    )+};
}

converted! {
    bollard::errors::Error => |value| DockerError::from(value).into(),
    crate::requests::DaemonError => |value| Self::Daemon(Box::new(value)),
    DefinitionError => |value| Self::Definition(Box::new(value)),
    DeliveryError => |value| Self::Delivery(Box::new(value)),
    DnsError => |value| AccountError::from(value).into(),
    Failure<Address, ProviderError> => |value| match value {
        Failure::Change(error) => error.into(),
        Failure::Effect(error) => error.into(),
    },
    EcosystemError => |value| BuildError::from(value).into(),
    GitHubError => |value| DeliveryError::from(value).into(),
    InvalidValue => |value| Self::from(Refusal::from(value)),
    PreviewError => |value| DeliveryError::from(value).into(),
    Refusal => |value| Self::Refused { refusals: NEVec::new(value), environment: None },
    (Name, ProjectError) => |value| Self::from(value.1).at(Segment::App(value.0)),
    ProviderError => |value| AccountError::from(value).into(),
    SourceError => |value| BuildError::from(value).into(),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn both<A, B>(first: Result<A, DeploymentError>, second: Result<B, DeploymentError>) -> Result<(A, B), DeploymentError> {
    Validated::from(first).map2(Validated::from(second), |first, second| (first, second)).ok().map_err(DeploymentError::from)
}

fn listed(kind: Kind, held: &[Name]) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        let names = iter::chain(reserved(kind), held.iter().map(AsRef::<str>::as_ref)).collect::<Vec<_>>();
        match names.as_slice() {
            [] => Ok(()),
            names => write!(out, ", where it holds {}", names.iter().format_with(", ", |name, to| to(&format_args!("`{name}`")))),
        }
    })
}
