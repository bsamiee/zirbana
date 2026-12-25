use std::io::{self, ErrorKind};

use bollard::errors::Error;
use http::StatusCode;
use serde::Serialize;
use zirbana_accounts::{ProviderError, Refusal};
use zirbana_backup::RepositoryError;
use zirbana_build::{BuildError, SourceError};
use zirbana_code_hosts::GitHubError;
use zirbana_dns::DnsError;
use zirbana_docker::{ConnectionError, DockerError};
use zirbana_docker::devices::DeviceError;
use zirbana_filesystem::DownloadError;
use zirbana_jobs::{ErrorCode, JobsError};
use zirbana_leases::LeaseError;
use zirbana_lima::LimaError;
use zirbana_machine::MachineError;
use zirbana_postgres::PostgresError;
use zirbana_postgres::errors::Cause;
use zirbana_provisioning::execution::Fault;
use zirbana_postgres::statements::DescribeError;
use zirbana_provisioning::execution::Fault;
use zirbana_registry::RegistryError;
use zirbana_reverse_proxy::RouteError;
use zirbana_service_manager::ServiceError;
use zirbana_ssh::SshError;
use zirbana_state::{KeyFault, StateFailure};
use zirbana_telemetry::export::DeliveryError;

use crate::accounts::AccountError;
use crate::delivery::ReconcileError;
use crate::retirement::RemovalError;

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

impl From<Cause> for FailureClass {
    fn from(cause: Cause) -> Self {
        match cause {
            Cause::Busy => Self::Retry,
            Cause::Forbidden => Self::Forbidden,
            Cause::Refused => Self::Refused,
            _ => Self::Unavailable,
        }
    }
}

impl From<&JobsError> for FailureClass {
    fn from(failure: &JobsError) -> Self {
        match failure {
            JobsError::Schema { source, .. } => postgres(source),
            JobsError::Store { code: ErrorCode::Unavailable | ErrorCode::Refused, cause } => Cause::from(cause.as_ref()).into(),
            JobsError::WorkerStopped { .. } => Self::Defect,
            JobsError::CommitUnknown { .. } | JobsError::IncompleteShutdown { .. } => Self::Unavailable,
            _ if failure.code() == Some(ErrorCode::LeaseExpired) => Self::Retry,
            _ => Self::Refused,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn build(error: &BuildError) -> FailureClass {
    match error {
        BuildError::Io(source) | BuildError::Source(SourceError::Io(source)) => source.into(),
        BuildError::Registry(source) => registry(source),
        BuildError::Docker(source) => docker(source),
        BuildError::Source(_) | BuildError::Ecosystem(_) | BuildError::Secret { .. } | BuildError::Unoffered { .. } => FailureClass::Refused,
        _ => FailureClass::Unavailable,
    }
}

pub(super) fn change(fault: &Fault) -> FailureClass {
    match fault {
        Fault::Unrecorded(source) => source.downcast_ref().map_or(FailureClass::Unavailable, state),
        Fault::Stale | Fault::Unfinished(_) => FailureClass::Retry,
        Fault::Unusable { source: None, .. } => FailureClass::Defect,
        Fault::Open | Fault::Rejected(_) | Fault::Unresolved(_) | Fault::Unusable { source: Some(_), .. } => FailureClass::Refused,
    }
}

pub(super) fn repository(error: &RepositoryError) -> FailureClass {
    match error {
        RepositoryError::Source(source) => source.into(),
        RepositoryError::Storage(source) => provider(source),
        RepositoryError::Unremoved { left, .. } => left.iter().map(|(_, _, source)| provider(source)).max().unwrap_or(FailureClass::Unavailable),
        _ => FailureClass::Refused,
    }
}

pub(super) fn lease(error: &LeaseError) -> FailureClass {
    match error {
        LeaseError::Admission(source) | LeaseError::LeaseLost(source) => lease(source),
        LeaseError::Start(source) | LeaseError::Endpoint { source, .. } | LeaseError::Io(source) => match source.into() {
            FailureClass::Refused => FailureClass::Unavailable,
            class => class,
        },
        LeaseError::Locked { .. } | LeaseError::Timeout { .. } => FailureClass::Retry,
        LeaseError::InvalidKey { .. } | LeaseError::InvalidLifetime { .. } => FailureClass::Refused,
        LeaseError::Encode(_) => FailureClass::Defect,
        _ => FailureClass::Unavailable,
    }
}

pub(super) fn machine(error: &MachineError) -> FailureClass {
    match error {
        MachineError::Io(source) => source.into(),
        MachineError::Ssh(source) => ssh(source),
        MachineError::Timeout { .. } => FailureClass::Retry,
        _ => FailureClass::Unavailable,
    }
}

pub(super) fn service(error: &ServiceError) -> FailureClass {
    match error {
        ServiceError::Machine(source) => machine(source),
        ServiceError::DependencyCycle { .. } | ServiceError::Duplicate { .. } | ServiceError::Overridden { .. } | ServiceError::Unowned { .. } | ServiceError::Unsupported { .. } =>
            FailureClass::Refused,
        _ => FailureClass::Unavailable,
    }
}

pub(super) const fn route(error: &RouteError) -> FailureClass {
    match error {
        RouteError::Path { .. } | RouteError::Duplicate { .. } | RouteError::Upstream(_) => FailureClass::Refused,
        RouteError::Encode(_) => FailureClass::Defect,
        RouteError::Unanswered { .. } => FailureClass::Retry,
        RouteError::Decode(_) | RouteError::Answer(_) | RouteError::Unloaded { .. } | RouteError::Uncertified { .. } => FailureClass::Unavailable,
    }
}

pub(super) fn lima(error: &LimaError) -> FailureClass {
    match error {
        LimaError::Io(source) | LimaError::Download(DownloadError::Io(source)) => source.into(),
        LimaError::Busy { .. } => FailureClass::Retry,
        LimaError::Download(DownloadError::Status { status, .. }) => Some(*status).into(),
        LimaError::SearchPath { .. } | LimaError::SocketPath { .. } | LimaError::UnsupportedPlatform => FailureClass::Refused,
        _ => FailureClass::Unavailable,
    }
}

pub(super) fn device(error: &DeviceError) -> FailureClass {
    match error {
        DeviceError::Machine(source) => machine(source),
        DeviceError::Docker(source) => docker(source),
        DeviceError::Capacity { .. } => FailureClass::Refused,
        DeviceError::Assignments { .. } | DeviceError::Inventory { .. } => FailureClass::Unavailable,
    }
}

pub(super) fn export(error: &DeliveryError) -> FailureClass {
    match error {
        DeliveryError::Encode(source) => source.into(),
        DeliveryError::Status { status, .. } => Some(*status).into(),
        DeliveryError::Deadline(_) => FailureClass::Retry,
        DeliveryError::RequestSize { .. } | DeliveryError::Setting { .. } => FailureClass::Refused,
        _ => FailureClass::Unavailable,
    }
}

pub(super) const fn removal(error: &RemovalError) -> FailureClass {
    match error {
        RemovalError::Drift | RemovalError::DifferentEngine { .. } => FailureClass::Retry,
        RemovalError::Deploying(_) | RemovalError::Refused(_) => FailureClass::Refused,
    }
}

pub(super) fn account(error: &AccountError) -> FailureClass {
    match error {
        AccountError::MissingCredential { .. } | AccountError::Unissued { .. } => FailureClass::Forbidden,
        AccountError::Provider(source) => provider(source),
        AccountError::Unavailable { .. } | AccountError::Unusable { .. } => FailureClass::Refused,
        AccountError::Dns(source) => dns(source),
    }
}

fn dns(error: &DnsError) -> FailureClass {
    match error {
        DnsError::Provider(source) => provider(source),
        DnsError::Partial { source, .. } => dns(source),
        DnsError::Refused { .. } => FailureClass::Refused,
        DnsError::Stale(_) | DnsError::Unconfirmed { .. } => FailureClass::Retry,
        DnsError::Protocol { .. } => FailureClass::Unavailable,
    }
}

pub(super) fn delivery(error: &ReconcileError) -> FailureClass {
    match error {
        ReconcileError::RevisionAdvanced | ReconcileError::Expired(_) | ReconcileError::Changed(_) => FailureClass::Retry,
        ReconcileError::GitHub(GitHubError::GitHub(source)) => provider(source),
        ReconcileError::GitHub(GitHubError::Io(source)) => source.into(),
        ReconcileError::GitHub(GitHubError::Origin | GitHubError::WrongOrigin { .. }) => FailureClass::Refused,
        ReconcileError::GitHub(_) => FailureClass::Unavailable,
        _ => FailureClass::Refused,
    }
}

pub(super) fn change(fault: &Fault) -> FailureClass {
    match fault {
        Fault::Stale | Fault::Unfinished(_) => FailureClass::Retry,
        Fault::Unrecorded(source) => source.downcast_ref().map_or(FailureClass::Unavailable, state),
        Fault::Open | Fault::Unresolved(_) | Fault::Rejected(_) => FailureClass::Refused,
        Fault::Unusable { .. } => FailureClass::Defect,
    }
}

pub(super) fn state(error: &StateFailure) -> FailureClass {
    match error {
        StateFailure::Store(object_store::Error::PermissionDenied { .. } | object_store::Error::Unauthenticated { .. }) | StateFailure::Key(KeyFault::Missing | KeyFault::Excluded) => FailureClass::Forbidden,
        StateFailure::Store(object_store::Error::Generic { source, .. }) => source.downcast_ref::<object_store::RetryError>().and_then(object_store::RetryError::status).into(),
        StateFailure::Store(_) => FailureClass::Unavailable,
        StateFailure::Encode(_) | StateFailure::Sealing(_) => FailureClass::Defect,
        StateFailure::Held { .. } | StateFailure::Ended { .. } | StateFailure::Changed { .. } | StateFailure::Arriving { .. } => FailureClass::Retry,
        _ => FailureClass::Refused,
    }
}

pub(super) fn provider(error: &ProviderError) -> FailureClass {
    match error.refusal() {
        Some(Refusal::State(_)) => FailureClass::Retry,
        Some(Refusal::Absent | Refusal::Replaced | Refusal::Foreign | Refusal::Unsupported(_) | Refusal::Invalid(_)) => FailureClass::Refused,
        None => error.status().into(),
    }
}

pub(super) fn ssh(error: &SshError) -> FailureClass {
    match error {
        SshError::HostKey { .. } | SshError::HostIdentity { .. } | SshError::Login { .. } | SshError::Agent { .. } => FailureClass::Forbidden,
        SshError::Disconnected { source, .. } => ssh(source),
        SshError::PrivateKey { .. } | SshError::KnownHosts { .. } | SshError::KnownHostsLine { .. } | SshError::Argument { .. } => FailureClass::Refused,
        _ => FailureClass::Unavailable,
    }
}

pub(super) fn registry(error: &RegistryError) -> FailureClass {
    match error {
        RegistryError::Io(source) => source.into(),
        RegistryError::Credential(_) => FailureClass::Forbidden,
        RegistryError::Reference { .. } | RegistryError::Platform { .. } | RegistryError::Artifact { .. } => FailureClass::Refused,
        _ => error.status().into(),
    }
}

pub(super) fn docker(error: &DockerError) -> FailureClass {
    match error {
        DockerError::Cleanup { failure, .. } => docker(failure),
        DockerError::Engine(source) | DockerError::Operation { source, .. } => engine(source),
        DockerError::Io(source) => source.into(),
        DockerError::Unreachable(ConnectionError::Socket { source, .. }) if !error.is_stopped() => source.as_ref().into(),
        DockerError::Unreachable(ConnectionError::Ssh(source)) => ssh(source),
        DockerError::Registry(source) => registry(source),
        DockerError::ImageChanged { .. } | DockerError::InputChanged { .. } | DockerError::PortAllocated { .. } | DockerError::TimedOut { .. } => FailureClass::Retry,
        DockerError::Conflict(_)
        | DockerError::Exited { .. }
        | DockerError::ImageStore { .. }
        | DockerError::Lifetime { .. }
        | DockerError::NotRegularFile { .. }
        | DockerError::Occupied { .. }
        | DockerError::Outdated { .. }
        | DockerError::SharedNetwork { .. }
        | DockerError::Unretainable { .. }| DockerError::UnsupportedHost { .. } => FailureClass::Refused,
        DockerError::Encode(_) => FailureClass::Defect,
        _ => FailureClass::Unavailable,
    }
}

fn engine(error: &Error) -> FailureClass {
    match error {
        Error::DockerResponseServerError { status_code, .. } => StatusCode::from_u16(*status_code).ok().into(),
        Error::IOError { err } => err.into(),
        Error::RequestTimeoutError => FailureClass::Retry,
        _ => FailureClass::Unavailable,
    }
}

pub(super) fn postgres(error: &PostgresError) -> FailureClass {
    match error {
        PostgresError::Independent(errors) => errors.iter().map(postgres).max().unwrap_or(FailureClass::Unavailable),
        PostgresError::Cleanup { failure: source, .. } | PostgresError::SchemaApply { source, .. } => postgres(source),
        PostgresError::Docker(source) => docker(source),
        PostgresError::Io(source) => source.into(),
        PostgresError::Session { error, .. } | PostgresError::Query(error) | PostgresError::Statement(DescribeError::Unavailable { error, .. } | DescribeError::Catalog { error }) =>
            Cause::from(error.as_ref()).into(),
        PostgresError::ClusterMismatch { .. }
        | PostgresError::Database(_)
        | PostgresError::Hazards { .. }
        | PostgresError::Refused { .. }
        | PostgresError::Restore(_)
        | PostgresError::SchemaChanged { .. }
        | PostgresError::Statement(DescribeError::Rejected { .. })
        | PostgresError::UnmanagedSchema { .. } => FailureClass::Refused,
        _ => FailureClass::Unavailable,
    }
}
