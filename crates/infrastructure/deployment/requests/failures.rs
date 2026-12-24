use std::io::{self, ErrorKind};

use http::StatusCode;
use serde::Serialize;
use zirbana_accounts::Refusal;
use zirbana_backup::RepositoryError;
use zirbana_build::{BuildError, SourceError};
use zirbana_configuration::ProjectError;
use zirbana_docker::DockerError;
use zirbana_leases::LeaseError;
use zirbana_machine::MachineError;
use zirbana_monitoring::storage::WebhookError;
use zirbana_object_storage::StorageError;
use zirbana_postgres::PostgresError;
use zirbana_registry::RegistryError;
use zirbana_ssh::SshError;
use zirbana_state::StateFailure;
use zirbana_telemetry::storage::StoreError;
use zirbana_terminal::TerminalError;

use super::{BackupList, Destroy, Inspect, Plan, Repair, Request, Unlock};
use crate::accounts::AccountError;
use crate::continuity::BackupError;
use crate::delivery::errors::DeliveryError;
use crate::delivery::github::GitHubError;
use crate::delivery::preview::PreviewError;
use crate::observation::Failure;
use crate::retirement::RemovalError;
use crate::{DefinitionError, DeploymentError, DriverError, Exchange, Recovery};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureClass {
    Unavailable,
    Retry,
    Refused,
    Forbidden,
    Defect,
}

impl From<ErrorKind> for FailureClass {
    fn from(kind: ErrorKind) -> Self {
        match kind {
            ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => Self::Forbidden,
            ErrorKind::BrokenPipe | ErrorKind::Interrupted | ErrorKind::ResourceBusy | ErrorKind::TimedOut | ErrorKind::WouldBlock => Self::Retry,
            ErrorKind::AlreadyExists | ErrorKind::InvalidData | ErrorKind::InvalidFilename | ErrorKind::InvalidInput | ErrorKind::IsADirectory | ErrorKind::NotADirectory | ErrorKind::NotFound =>
                Self::Refused,
            _ => Self::Unavailable,
        }
    }
}

impl From<&io::Error> for FailureClass {
    fn from(error: &io::Error) -> Self { error.kind().into() }
}

impl From<Option<StatusCode>> for FailureClass {
    fn from(status: Option<StatusCode>) -> Self {
        match status {
            Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => Self::Forbidden,
            Some(StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED | StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS) => Self::Retry,
            Some(status) if status.is_client_error() => Self::Refused,
            _ => Self::Unavailable,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Recovery<'_> {
    #[must_use]
    pub const fn request(&self) -> (&'static str, Option<&str>) {
        match self {
            Self::Unlock(environment) => (Unlock::NAME, Some(environment)),
            Self::Replan => (Plan::NAME, None),
            Self::ResumeRetirement => (Destroy::NAME, None),
            Self::VerifyBackup => (BackupList::NAME, None),
            Self::InspectState => (Inspect::NAME, None),
            Self::RepairState => (Repair::NAME, None),
        }
    }
}

impl DeploymentError {
    #[must_use]
    pub fn class(&self) -> FailureClass {
        match self {
            Self::Io { source, .. } | Self::File(source) | Self::Terminal(TerminalError { source, .. }) => source.into(),
            Self::Observations(errors) => most(errors.iter().map(Self::class)),
            Self::Machines(errors) => most(errors.iter().map(|(_, error)| error.class())),
            Self::Provisioning(errors) => most(errors.iter().map(|(_, error)| error.class())),
            Self::Applications(errors) => most(errors.iter().map(|failure| failure.source.class())),
            Self::Resources(errors) => most(errors.iter().map(|(_, error)| project(error))),
            Self::Driver(errors) => most(errors.iter().map(driver)),
            Self::Cleanup { source, .. } | Self::QueryFiles { source, .. } => source.class(),
            Self::Definition(error) => match error.as_ref() {
                DefinitionError::Read(source) | DefinitionError::Workspace(source) => source.into(),
                DefinitionError::Start { .. } => FailureClass::Unavailable,
                _ => FailureClass::Refused,
            },
            Self::Delivery(error) => delivery(error),
            Self::Observation(error) => match error {
                Failure::Notification { source: WebhookError::Status(status), .. } => Some(*status).into(),
                Failure::Environment | Failure::Setting(_) | Failure::Store(StoreError::Query(_)) => FailureClass::Refused,
                _ => FailureClass::Unavailable,
            },
            Self::Store(error) => state(error),
            Self::Backup(BackupError::Repository(RepositoryError::Storage(source))) => storage(source),
            Self::Account(error) => account(error),
            Self::Retirement(error) => match error.as_ref() {
                RemovalError::ProviderPending | RemovalError::Drift | RemovalError::DifferentEngine { .. } => FailureClass::Retry,
                RemovalError::Account(source) => account(source),
                RemovalError::Docker(source) => docker(source),
                _ => FailureClass::Refused,
            },
            Self::Ssh(error) => ssh(error),
            Self::Ended { .. } | Self::Session { exchange: Exchange::Serve, source: LeaseError::Locked { .. } } => FailureClass::Retry,
            Self::Encode(_) | Self::Undrawn { .. } => FailureClass::Defect,
            Self::Backup(BackupError::Independent(_) | BackupError::Repository(_))
            | Self::Metrics(_)
            | Self::PartialMetrics
            | Self::PartialPlan(_)
            | Self::Private(_)
            | Self::Regroup
            | Self::Session { .. }
            | Self::Unresolved(_) => FailureClass::Unavailable,
            _ => FailureClass::Refused,
        }
    }
}

fn most(classes: impl Iterator<Item = FailureClass>) -> FailureClass { classes.max().unwrap_or(FailureClass::Unavailable) }

fn account(error: &AccountError) -> FailureClass {
    match error {
        AccountError::MissingCredential { .. } => FailureClass::Forbidden,
        AccountError::Provider(source) if let Some(refusal) = source.refusal() => match refusal {
            Refusal::State(_) => FailureClass::Retry,
            Refusal::Absent | Refusal::Replaced | Refusal::Foreign | Refusal::Unsupported(_) | Refusal::Invalid(_) => FailureClass::Refused,
        },
        AccountError::Unavailable { .. } => FailureClass::Refused,
        _ => error.status().into(),
    }
}

const fn delivery(error: &DeliveryError) -> FailureClass {
    match error {
        DeliveryError::RevisionAdvanced | DeliveryError::Preview(PreviewError::Expired(_) | PreviewError::Changed(_)) => FailureClass::Retry,
        DeliveryError::GitHub(GitHubError::Origin | GitHubError::InvalidBranch(_)) => FailureClass::Refused,
        DeliveryError::GitHub(_) => FailureClass::Unavailable,
        _ => FailureClass::Refused,
    }
}

fn state(error: &StateFailure) -> FailureClass {
    match error {
        StateFailure::Store(object_store::Error::PermissionDenied { .. } | object_store::Error::Unauthenticated { .. }) => FailureClass::Forbidden,
        StateFailure::Store(object_store::Error::Generic { source, .. }) => source.downcast_ref::<object_store::RetryError>().and_then(object_store::RetryError::status).into(),
        StateFailure::Store(_) => FailureClass::Unavailable,
        StateFailure::Encode(_) => FailureClass::Defect,
        StateFailure::Held { .. } | StateFailure::Ended { .. } | StateFailure::Changed { .. } => FailureClass::Retry,
        _ => FailureClass::Refused,
    }
}

fn project(error: &ProjectError) -> FailureClass {
    match error {
        ProjectError::Unread { source, .. } => source.as_ref().into(),
        ProjectError::Unavailable { .. } => FailureClass::Unavailable,
        ProjectError::Refused { .. } | ProjectError::Taken { .. } => FailureClass::Refused,
    }
}

fn storage(error: &StorageError) -> FailureClass {
    match error {
        StorageError::Rejected { status, .. } => (*status).into(),
        StorageError::Input { .. } | StorageError::Refused { .. } => FailureClass::Refused,
        _ => FailureClass::Unavailable,
    }
}

const fn ssh(error: &SshError) -> FailureClass {
    match error {
        SshError::HostKey { .. } | SshError::HostIdentity { .. } | SshError::Login { .. } | SshError::Agent { .. } => FailureClass::Forbidden,
        SshError::PrivateKey { .. } | SshError::KnownHosts { .. } | SshError::Argument { .. } => FailureClass::Refused,
        _ => FailureClass::Unavailable,
    }
}

fn registry(error: &RegistryError) -> FailureClass {
    match error {
        RegistryError::Io(source) => source.into(),
        _ if error.is_unauthorized() => FailureClass::Forbidden,
        _ if error.is_rate_limited() => FailureClass::Retry,
        _ if error.is_missing() => FailureClass::Refused,
        _ => FailureClass::Unavailable,
    }
}

fn docker(error: &DockerError) -> FailureClass {
    match error {
        DockerError::Cleanup { failure, .. } => docker(failure),
        DockerError::Io(source) | DockerError::Unreachable { source, .. } => source.into(),
        DockerError::Registry(source) => registry(source),
        DockerError::Ssh(source) => ssh(source),
        DockerError::ImageChanged { .. } | DockerError::InputChanged { .. } | DockerError::PortAllocated { .. } | DockerError::TimedOut { .. } => FailureClass::Retry,
        DockerError::Conflict(_)
        | DockerError::Occupied { .. }
        | DockerError::SharedUpload { .. }
        | DockerError::Unretainable { .. }
        | DockerError::Exited { .. }
        | DockerError::UnsupportedHost { .. } => FailureClass::Refused,
        DockerError::Encode(_) => FailureClass::Defect,
        _ => FailureClass::Unavailable,
    }
}

fn postgres(error: &PostgresError) -> FailureClass {
    match error {
        PostgresError::Independent(errors) => most(errors.iter().map(postgres)),
        PostgresError::Cleanup { source, .. } | PostgresError::SchemaApply { source, .. } => postgres(source),
        PostgresError::Docker(source) => docker(source),
        PostgresError::Io(source) => source.into(),
        PostgresError::Database(_)
        | PostgresError::Hazards { .. }
        | PostgresError::Refused { .. }
        | PostgresError::Restore(_)
        | PostgresError::Statement(zirbana_postgres::statements::DescribeError::Rejected { .. }) => FailureClass::Refused,
        _ => FailureClass::Unavailable,
    }
}

fn driver(error: &DriverError) -> FailureClass {
    match error {
        DriverError::Checkout(crate::development::checkouts::CheckoutError::Cleanup { source, .. }) => source.class(),
        DriverError::Checkout(crate::development::checkouts::CheckoutError::Record { source, .. })
        | DriverError::Io(source)
        | DriverError::Image(BuildError::Io(source) | BuildError::Source(SourceError::Io(source)))
        | DriverError::Machine(MachineError::Io(source)) => source.into(),
        DriverError::Postgres(source) => postgres(source),
        DriverError::Docker(source) => docker(source),
        DriverError::Registry(source) => registry(source),
        DriverError::Machine(MachineError::Ssh(source)) => ssh(source),
        DriverError::Machine(MachineError::Timeout { .. }) => FailureClass::Retry,
        DriverError::Checkout(crate::development::checkouts::CheckoutError::Daemon { .. } | crate::development::checkouts::CheckoutError::Identity { .. })
        | DriverError::Image(BuildError::Source(_) | BuildError::Ecosystem(_) | BuildError::Secret { .. } | BuildError::Unoffered { .. })
        | DriverError::Plan(_)
        | DriverError::Record(_)
        | DriverError::Unshared { .. } => FailureClass::Refused,
        DriverError::ObjectStorage(source) => storage(source),
        _ => FailureClass::Unavailable,
    }
}
