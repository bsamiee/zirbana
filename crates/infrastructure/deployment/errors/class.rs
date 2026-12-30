use core::{error::Error, iter};
use std::io::{self, ErrorKind};

use http::StatusCode;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana::reference::Address;
use zirbana_accounts::{Answer, ProviderError};
use zirbana_backup::RepositoryError;
use zirbana_build::BuildError;
use zirbana_certificates::CertificateError;
use zirbana_certificates::acme::RequestError;
use zirbana_code_hosts::github::GitHubError;
use zirbana_configuration::ProjectError;
use zirbana_dns::DnsError;
use zirbana_docker::DockerError;
use zirbana_docker::devices::DeviceError;
use zirbana_filesystem::DownloadError;
use zirbana_firewall::FirewallError;
use zirbana_jobs::JobsError;
use zirbana_kubernetes::KubernetesError;
use zirbana_leases::LeaseError;
use zirbana_lima::LimaError;
use zirbana_machine::MachineError;
use zirbana_machine::docker::PreparationError;
use zirbana_maintenance::MaintenanceError;
use zirbana_mesh_networks::MeshError;
use zirbana_monitoring::InvalidSetting;
use zirbana_postgres::PostgresError;
use zirbana_provisioning::errors::Fault;
use zirbana_provisioning::graph::Invalid;
use zirbana_registry::RegistryError;
use zirbana_registry::credentials::InvalidHost;
use zirbana_reverse_proxy::traefik::RouteError;
use zirbana_service_manager::ServiceError;
use zirbana_ssh::SshError;
use zirbana_state::StateFailure;
use zirbana_telemetry::export::DeliveryError;
use zirbana_telemetry::storage::StoreError;
use zirbana_terminal::TerminalError;
use zirbana_valkey::ValkeyError;
use zirbana_volumes::{ServerError, VolumeError};

use super::RecordError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum FailureClass {
    Paused,
    Unavailable,
    Retry,
    Refused,
    Forbidden,
    Defect,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Classified {
    pub(crate) class: FailureClass,
}

impl FailureClass {
    pub(crate) const fn is_transient(self) -> bool { matches!(self, Self::Retry | Self::Unavailable) }
}

impl From<ErrorKind> for FailureClass {
    fn from(kind: ErrorKind) -> Self {
        match kind {
            ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => Self::Forbidden,
            ErrorKind::BrokenPipe | ErrorKind::Interrupted | ErrorKind::ResourceBusy | ErrorKind::TimedOut | ErrorKind::WouldBlock => Self::Retry,
            ErrorKind::AlreadyExists
            | ErrorKind::InvalidData
            | ErrorKind::InvalidFilename
            | ErrorKind::InvalidInput
            | ErrorKind::IsADirectory
            | ErrorKind::NotADirectory
            | ErrorKind::NotFound
            | ErrorKind::Unsupported => Self::Refused,
            _ => Self::Unavailable,
        }
    }
}

impl From<FailureClass> for ErrorKind {
    fn from(class: FailureClass) -> Self {
        match class {
            FailureClass::Paused | FailureClass::Unavailable | FailureClass::Defect => Self::Other,
            FailureClass::Retry => Self::ResourceBusy,
            FailureClass::Refused => Self::InvalidInput,
            FailureClass::Forbidden => Self::PermissionDenied,
        }
    }
}

macro_rules! answered {
    ($($source:ty),+ $(,)?) => {$(
        impl From<&$source> for FailureClass {
            fn from(error: &$source) -> Self { classed(error, error.kind()) }
        }
    )+};
}

answered! { io::Error, CertificateError, DeliveryError, DeviceError, DnsError, DownloadError, FirewallError, GitHubError, KubernetesError, MachineError, MaintenanceError, MeshError, PostgresError,
PreparationError, ProjectError, ProviderError, RegistryError, RepositoryError, RequestError, ServerError, ServiceError, SshError, StoreError, TerminalError, ValkeyError, VolumeError }

impl From<Option<StatusCode>> for FailureClass {
    fn from(status: Option<StatusCode>) -> Self {
        match status {
            Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => Self::Forbidden,
            Some(StatusCode::CONFLICT | StatusCode::LOCKED | StatusCode::PRECONDITION_FAILED | StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS) => Self::Retry,
            Some(status) if status.is_client_error() => Self::Refused,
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
    BuildError {
        BuildError::Docker(source) => source.into(),
        error => classed(error, error.kind()),
    }
    DockerError {
        DockerError::Cleanup { failure, .. } => Self::from(&**failure),
        DockerError::Encode(_) => Self::Defect,
        error => classed(error, error.kind()),
    }
    Fault {
        Fault::Unrestored { failure, .. } => Self::from(&**failure),
        Fault::Incomparable(_) | Fault::Unsupplied { .. } => Self::Defect,
        fault => classed(fault, fault.kind()),
    }
    Invalid<Address> { _ => Self::Refused }
    InvalidHost { _ => Self::Refused }
    InvalidSetting { _ => Self::Refused }
    JobsError {
        JobsError::WorkerStopped { .. } => Self::Defect,
        error => error.kind().into(),
    }
    LeaseError {
        LeaseError::Refused(refusal) => refusal.data().map_or_else(|| refusal.kind().into(), |Classified { class }| class),
        LeaseError::Start(source) | LeaseError::Endpoint { source, .. } | LeaseError::Io(source) => match Self::from(source) {
            Self::Refused => Self::Unavailable,
            class => class,
        },
        LeaseError::Encode(_) => Self::Defect,
        error => error.kind().into(),
    }
    LimaError {
        LimaError::Command(_) | LimaError::NotInstalled { .. } => Self::Unavailable,
        error => error.kind().into(),
    }
    RecordError { _ => Self::Refused }
    RouteError {
        RouteError::Encode(_) | RouteError::Interrupted(_) => Self::Defect,
        error => classed(error, error.kind()),
    }
    StateFailure {
        StateFailure::Store(error) => Answer::of(error).kind().into(),
        StateFailure::Encode(_) | StateFailure::Sealing(_) => Self::Defect,
        failure => failure.kind().into(),
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn causes<'held>(error: &'held (dyn Error + 'static)) -> impl Iterator<Item = &'held (dyn Error + 'static)> {
    iter::successors(Some(error), |&cause| match cause.downcast_ref::<io::Error>().and_then(io::Error::get_ref) {
        Some(inner) => Some(inner),
        None => cause.source(),
    })
}

fn classed(error: &(dyn Error + 'static), kind: ErrorKind) -> FailureClass { causes(error).find_map(<dyn Error>::downcast_ref::<StateFailure>).map_or_else(|| kind.into(), FailureClass::from) }
