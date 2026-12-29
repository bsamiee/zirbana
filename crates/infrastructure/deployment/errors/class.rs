use std::io::{self, ErrorKind};

use bollard::errors::Error;
use http::StatusCode;
use nonempty_collections::NonEmptyIterator;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana::reference::Address;
use zirbana_accounts::{ProviderError, Refusal, object_store};
use zirbana_backup::RepositoryError;
use zirbana_build::{BuildError, SourceError};
use zirbana_code_hosts::GitHubError;
use zirbana_configuration::ProjectError;
use zirbana_dns::DnsError;
use zirbana_docker::devices::DeviceError;
use zirbana_docker::{ConflictOwner, ConnectionError, DockerError};
use zirbana_filesystem::DownloadError;
use zirbana_jobs::{ErrorCode, JobsError};
use zirbana_leases::LeaseError;
use zirbana_lima::LimaError;
use zirbana_machine::MachineError;
use zirbana_machine::docker::PreparationError;
use zirbana_monitoring::InvalidSetting;
use zirbana_postgres::PostgresError;
use zirbana_postgres::errors::Cause;
use zirbana_postgres::statements::DescribeError;
use zirbana_provisioning::errors::{Fault, Unusable};
use zirbana_provisioning::graph::Invalid;
use zirbana_registry::RegistryError;
use zirbana_registry::credentials::{CredentialError, InvalidHost};
use zirbana_reverse_proxy::traefik::RouteError;
use zirbana_service_manager::ServiceError;
use zirbana_ssh::SshError;
use zirbana_state::{KeyFault, StateFailure};
use zirbana_telemetry::export::DeliveryError;
use zirbana_telemetry::storage::StoreError;
use zirbana_terminal::TerminalError;
use zirbana_valkey::ValkeyError;

use super::RecordError;
use crate::accounts::AccountError;
use crate::development::checkouts::CheckoutError;
use crate::network::connectivity::PathError;
use crate::releases::delivery::ReconcileError;
use crate::retirement::RemovalError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum FailureClass {
    Unavailable,
    Retry,
    Refused,
    Forbidden,
    Defect,
}

impl From<&io::Error> for FailureClass {
    fn from(error: &io::Error) -> Self {
        match error.kind() {
            ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => Self::Forbidden,
            ErrorKind::BrokenPipe | ErrorKind::Interrupted | ErrorKind::ResourceBusy | ErrorKind::TimedOut | ErrorKind::WouldBlock => Self::Retry,
            ErrorKind::AlreadyExists | ErrorKind::InvalidData | ErrorKind::InvalidFilename | ErrorKind::InvalidInput | ErrorKind::IsADirectory | ErrorKind::NotADirectory | ErrorKind::NotFound =>
                Self::Refused,
            _ => Self::Unavailable,
        }
    }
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

macro_rules! classified {
    ($($source:ty { $($failure:pat $(if $guard:expr)? => $class:expr),+ $(,)? })+) => {$(
        impl From<&$source> for FailureClass {
            fn from(error: &$source) -> Self {
                match error { $($failure $(if $guard)? => $class),+ }
            }
        }
    )+};
}

classified! {
    AccountError {
        AccountError::Source(error) => error.as_ref().into(),
        AccountError::MissingCredential { .. } => Self::Forbidden,
        error @ AccountError::Unissued { .. } => error.status().into(),
        AccountError::Provider(source) => source.into(),
        AccountError::Unavailable { .. } => Self::Refused,
        error @ AccountError::Unusable { source, .. } => match error.status() {
            None => source.downcast_ref::<StateFailure>().map(Self::from).or_else(|| source.downcast_ref::<io::Error>().map(Self::from)).unwrap_or(Self::Refused),
            status => status.into(),
        },
        AccountError::Dns(source) => source.into(),
    }
    BuildError {
        BuildError::Io(source) | BuildError::Source(SourceError::Io(source)) => source.into(),
        BuildError::Registry(source) => source.into(),
        BuildError::Docker(source) => source.into(),
        BuildError::Source(_) | BuildError::Ecosystem(_) | BuildError::Command { .. } | BuildError::Secret { .. } | BuildError::SecretEncoding { .. } | BuildError::Unoffered { .. } => Self::Refused,
        _ => Self::Unavailable,
    }
    CheckoutError {
        CheckoutError::Volumes { .. } => Self::Unavailable,
        CheckoutError::InUse { .. } => Self::Retry,
        CheckoutError::Daemon { .. }
        | CheckoutError::Empty { .. }
        | CheckoutError::Held { .. }
        | CheckoutError::Identity { .. }
        | CheckoutError::Mixed { .. }
        | CheckoutError::Occupied { .. }
        | CheckoutError::Unbound { .. } => Self::Refused,
    }
    DeliveryError {
        DeliveryError::Encode(source) => source.into(),
        DeliveryError::Status { status, .. } => Some(*status).into(),
        DeliveryError::Deadline(_) => Self::Retry,
        DeliveryError::RequestSize { .. } | DeliveryError::Setting { .. } => Self::Refused,
        _ => Self::Unavailable,
    }
    DeviceError {
        DeviceError::Machine(source) => source.into(),
        DeviceError::Docker(source) => source.into(),
        DeviceError::Capacity { .. } => Self::Refused,
        DeviceError::Assignments { .. } | DeviceError::Inventory { .. } => Self::Unavailable,
    }
    DnsError {
        DnsError::Provider(source) => source.into(),
        DnsError::Partial { source, .. } => Self::from(&**source),
        DnsError::Refused { .. } => Self::Refused,
        DnsError::Stale(_) | DnsError::Unconfirmed { .. } => Self::Retry,
        DnsError::Protocol { .. } => Self::Unavailable,
    }
    DockerError {
        DockerError::Conflict(conflicts) if conflicts.iter().all(|conflict| matches!(conflict.owner, ConflictOwner::Session(_))) => Self::Retry,
        DockerError::Cleanup { failure, .. } => Self::from(&**failure),
        DockerError::Engine(source) | DockerError::Operation { source, .. } => source.into(),
        DockerError::Io(source) => source.into(),
        stopped @ DockerError::Unreachable(ConnectionError::Socket { source, .. }) if !stopped.is_stopped() => Self::from(&**source),
        DockerError::Unreachable(ConnectionError::Ssh(source)) => Self::from(&**source),
        DockerError::Registry(source) => source.into(),
        DockerError::Terminal(source) => source.into(),
        DockerError::Fenced(source) => source.downcast_ref::<StateFailure>().map_or(Self::Retry, Self::from),
        DockerError::ImageChanged { .. } | DockerError::InputChanged { .. } | DockerError::PortAllocated { .. } | DockerError::TimedOut { .. } => Self::Retry,
        DockerError::Conflict(_)
        | DockerError::Exited { .. }
        | DockerError::IgnoredSignal { .. }
        | DockerError::ImageStore { .. }
        | DockerError::Lifetime { .. }
        | DockerError::NotRegularFile { .. }
        | DockerError::Occupied { .. }
        | DockerError::Outdated { .. }
        | DockerError::SharedNetwork { .. }
        | DockerError::Stopped { .. }
        | DockerError::UnknownOwner { .. }
        | DockerError::Unretainable { .. }
        | DockerError::UnsupportedHost { .. } => Self::Refused,
        DockerError::Encode(_) => Self::Defect,
        _ => Self::Unavailable,
    }
    Error {
        Error::DockerResponseServerError { status_code, .. } => StatusCode::from_u16(*status_code).ok().into(),
        Error::IOError { err } => err.into(),
        Error::RequestTimeoutError => Self::Retry,
        _ => Self::Unavailable,
    }
    Fault {
        Fault::Unrecorded(source) => source.downcast_ref::<StateFailure>().map_or(Self::Unavailable, Self::from),
        Fault::Stale | Fault::Unfinished(_) => Self::Retry,
        Fault::Unusable { source: Unusable::Missing | Unusable::Visibility | Unusable::Type, .. } => Self::Defect,
        Fault::Open | Fault::Rejected(_) | Fault::Unresolved(_) | Fault::Unusable { source: Unusable::Malformed(_), .. } => Self::Refused,
    }
    Invalid<Address> { _ => Self::Refused }
    InvalidHost { _ => Self::Refused }
    InvalidSetting { _ => Self::Refused }
    JobsError {
        JobsError::Schema { source, .. } | JobsError::SchemaInUse { source, .. } => Self::from(&**source),
        JobsError::Store { code: ErrorCode::Unavailable | ErrorCode::Refused, cause } => Cause::from(cause.as_ref()).into(),
        JobsError::WorkerStopped { .. } => Self::Defect,
        JobsError::CommitUnknown { .. } | JobsError::IncompleteShutdown { .. } => Self::Unavailable,
        expired if expired.code() == Some(ErrorCode::LeaseExpired) => Self::Retry,
        _ => Self::Refused,
    }
    LeaseError {
        LeaseError::Start(source) | LeaseError::Endpoint { source, .. } | LeaseError::Io(source) => match Self::from(source) {
            Self::Refused => Self::Unavailable,
            class => class,
        },
        LeaseError::Locked { .. } | LeaseError::Timeout { .. } => Self::Retry,
        LeaseError::Encode(_) => Self::Defect,
        _ => Self::Unavailable,
    }
    LimaError {
        LimaError::Io(source) | LimaError::Download(DownloadError::Io(source)) => source.into(),
        LimaError::Busy { .. } => Self::Retry,
        LimaError::Download(DownloadError::Status { status, .. }) => Some(*status).into(),
        LimaError::SearchPath { .. } | LimaError::SocketPath { .. } | LimaError::UnsupportedPlatform => Self::Refused,
        _ => Self::Unavailable,
    }
    MachineError {
        MachineError::Io(source) => source.into(),
        MachineError::Ssh(source) => source.into(),
        MachineError::Timeout { .. } => Self::Retry,
        _ => Self::Unavailable,
    }
    PathError { _ => Self::Unavailable }
    PostgresError {
        PostgresError::Independent(errors) => errors.nonempty_iter().map(Self::from).max(),
        PostgresError::Cleanup { failure: source, .. } | PostgresError::SchemaApply { source, .. } => Self::from(&**source),
        PostgresError::Docker(source) => Self::from(&**source),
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
        | PostgresError::UnmanagedSchema { .. } => Self::Refused,
        _ => Self::Unavailable,
    }
    PreparationError { PreparationError { source, .. } => Self::from(&**source) }
    ProjectError {
        ProjectError::Inaccessible { source, .. } => Self::from(&**source),
        ProjectError::Unavailable { .. } => Self::Unavailable,
        _ => Self::Refused,
    }
    ProviderError {
        error => match error.refusal() {
            Some(Refusal::State(_)) => Self::Retry,
            Some(Refusal::Absent | Refusal::Replaced | Refusal::Foreign | Refusal::Unsupported(_) | Refusal::Invalid(_)) => Self::Refused,
            None => error.status().into(),
        },
    }
    ReconcileError {
        ReconcileError::RevisionAdvanced | ReconcileError::PlanAdvanced | ReconcileError::Expired(_) | ReconcileError::Changed(_)
        | ReconcileError::Removing(_) | ReconcileError::GitHub(GitHubError::Limited { .. }) => Self::Retry,
        ReconcileError::GitHub(GitHubError::GitHub(source)) => source.into(),
        ReconcileError::GitHub(GitHubError::Io(source)) => source.into(),
        ReconcileError::GitHub(GitHubError::Origin | GitHubError::WrongOrigin { .. } | GitHubError::Variable(_) | GitHubError::Event(_)) => Self::Refused,
        ReconcileError::GitHub(_) => Self::Unavailable,
        _ => Self::Refused,
    }
    RecordError { _ => Self::Refused }
    RegistryError {
        RegistryError::Io(source) => source.into(),
        RegistryError::Credential(CredentialError::Provider { source, .. }) => source.downcast_ref::<AccountError>().map_or(Self::Forbidden, Self::from),
        RegistryError::Credential(_) => Self::Forbidden,
        RegistryError::Reference { .. } | RegistryError::Platform { .. } | RegistryError::DuplicatePlatform { .. } | RegistryError::Artifact { .. } => Self::Refused,
        answered => answered.status().into(),
    }
    RemovalError {
        RemovalError::Stale { .. } => Self::Retry,
        RemovalError::Deploying(_) | RemovalError::Refused(_) => Self::Refused,
    }
    RepositoryError {
        RepositoryError::Source(source) => source.into(),
        RepositoryError::Storage(source) => source.into(),
        RepositoryError::Unfinished { failures, .. } => failures.iter().map(|(_, source)| Self::from(source)).max().unwrap_or(Self::Unavailable),
        RepositoryError::Deleting { .. } | RepositoryError::Held { .. } | RepositoryError::Released { .. } | RepositoryError::Reserved { .. } => Self::Retry,
        _ => Self::Refused,
    }
    RouteError {
        RouteError::Path { .. } | RouteError::Duplicate { .. } | RouteError::Unready(_) => Self::Refused,
        RouteError::Encode(_) | RouteError::Interrupted(_) => Self::Defect,
        RouteError::Unanswered { .. } | RouteError::Resolve { .. } => Self::Retry,
        RouteError::Decode(_) | RouteError::Unloaded { .. } | RouteError::Uncertified { .. } => Self::Unavailable,
        RouteError::Docker(source) => Self::from(&**source),
    }
    ServiceError {
        ServiceError::Machine(source) => source.into(),
        ServiceError::ContestedFile { .. }
        | ServiceError::DependencyCycle { .. }
        | ServiceError::Duplicate { .. }
        | ServiceError::ForeignFile { .. }
        | ServiceError::Overridden { .. }
        | ServiceError::Unowned { .. }
        | ServiceError::Unsupported { .. } => Self::Refused,
        _ => Self::Unavailable,
    }
    SshError {
        SshError::HostKey { .. } | SshError::Login { .. } | SshError::Agent { .. } => Self::Forbidden,
        SshError::Disconnected { source, .. } => Self::from(&**source),
        SshError::AgentIdentity { .. }
        | SshError::Algorithm { .. }
        | SshError::Argument { .. }
        | SshError::Certificate { .. }
        | SshError::KnownHosts { .. }
        | SshError::KnownHostsLine { .. }
        | SshError::PrivateKey { .. }
        | SshError::PublicKey { .. } => Self::Refused,
        _ => Self::Unavailable,
    }
    StateFailure {
        StateFailure::Store(error) => object_store::status(error).into(),
        StateFailure::Key(KeyFault::Missing | KeyFault::Excluded) => Self::Forbidden,
        StateFailure::Encode(_) | StateFailure::Sealing(_) => Self::Defect,
        StateFailure::Held { .. } | StateFailure::Ended { .. } | StateFailure::Changed { .. } | StateFailure::Arriving { .. } => Self::Retry,
        _ => Self::Refused,
    }
    StoreError {
        StoreError::Query(_) | StoreError::Oversized { .. } => Self::Refused,
        _ => Self::Unavailable,
    }
    TerminalError { TerminalError { source, .. } => source.into() }
    ValkeyError {
        ValkeyError::Docker(source) => Self::from(&**source),
        ValkeyError::Interrupted { .. } | ValkeyError::NotDurable { .. } | ValkeyError::Unloaded { .. } | ValkeyError::Unsaved | ValkeyError::Unstaged { .. } => Self::Refused,
        ValkeyError::Login { .. } => Self::Forbidden,
        ValkeyError::Snapshot { source } => source.into(),
        _ => Self::Unavailable,
    }
}
