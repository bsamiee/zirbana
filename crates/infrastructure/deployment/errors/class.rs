use core::error::Error;
use std::io::{self, ErrorKind};
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::diagnostics::Diagnostic;
use zirbana::errors::{InvalidValue, Refusal};
use zirbana::names::Name;
use zirbana::reference::{Address, LOCAL, Segment};
use zirbana_accounts::{Answer, ProviderError};
use zirbana_build::BuildError;
use zirbana_configuration::{ProjectError, WriteError};
use zirbana_docker::DockerError;
use zirbana_provisioning::errors::{ChangeError, Failure, Fault, Pending};
use zirbana_state::StateFailure;

use super::failure::{RemovalSelection, SuggestedArguments, SuggestedCall, SuggestedRemoval};
use super::{DeploymentError, Ended, Regroup, Reported, Stale, Unsupplied};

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
pub(crate) struct RefusedClass {
    pub class: FailureClass,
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

// --- [ERRORS]

pub impl(crate) trait Classified: Error + Send + Sync + 'static {
    fn class(&self) -> FailureClass;

    fn next(&self, _environment: Option<&Name>) -> Option<SuggestedCall> { None }

    fn diagnostics(&self) -> Vec<Diagnostic<String>> { Vec::new() }

    fn raised(self) -> DeploymentError
    where Self: Sized {
        Arc::new(self).into()
    }
}

impl Classified for StateFailure {
    fn class(&self) -> FailureClass {
        match self {
            Self::Store(error) => Answer::of(error).status.kind().into(),
            Self::Encode(_) | Self::Sealing(_) => FailureClass::Defect,
            failure => failure.kind().into(),
        }
    }

    fn next(&self, environment: Option<&Name>) -> Option<SuggestedCall> {
        let (partition, call): (_, fn(SuggestedArguments) -> SuggestedCall) = match self {
            Self::Held { partition, .. } => (partition, SuggestedCall::StateInspect),
            Self::Changed { partition, .. } => (partition, SuggestedCall::Plan),
            Self::Altered { .. }
            | Self::Arriving { .. }
            | Self::Conflict { .. }
            | Self::Encode(_)
            | Self::Ended { .. }
            | Self::Key(_)
            | Self::Moved { .. }
            | Self::Reader { .. }
            | Self::Sealing(_)
            | Self::Store(_)
            | Self::Unconditional { .. }
            | Self::Unread { .. } => return None,
        };
        let own = partition.parse::<Name>().ok().filter(|own| own.as_ref() == environment.map_or(LOCAL, AsRef::as_ref))?;
        Some(call(own.into()))
    }
}

impl Classified for ChangeError<Address> {
    fn class(&self) -> FailureClass {
        match &self.fault {
            Fault::Incomparable(_) | Fault::Unsupplied { .. } => FailureClass::Defect,
            fault => classed(fault, fault.kind()),
        }
    }

    fn next(&self, environment: Option<&Name>) -> Option<SuggestedCall> {
        let environment = environment?.clone();
        match &self.fault {
            Fault::Stale => Some(SuggestedCall::Plan(environment.into())),
            Fault::Open => Some(SuggestedCall::StateRepair(environment.into())),
            Fault::Unresolved(_) => Some(SuggestedCall::StateInspect(environment.into())),
            Fault::Abandoned(objects) => {
                let delete = objects.iter().map(|object| self.address.child(Segment::Order(object.request))).collect();
                Some(SuggestedCall::Destroy(SuggestedRemoval { environment, selection: RemovalSelection::Obsolete { delete }, place: None }))
            }
            Fault::Incomparable(_) | Fault::Invalid(_) | Fault::Irreversible | Fault::Rejected { .. } | Fault::Unfinished(_) | Fault::Unrecorded(_) | Fault::Unsupplied { .. } => None,
        }
    }
}

impl Classified for Stale {
    fn class(&self) -> FailureClass { FailureClass::Retry }

    fn next(&self, _: Option<&Name>) -> Option<SuggestedCall> { Some(SuggestedCall::Plan(self.environment.clone().into())) }
}

impl Classified for super::failure::Failure<Value> {
    fn class(&self) -> FailureClass { self.class }

    fn next(&self, _: Option<&Name>) -> Option<SuggestedCall> { self.next.as_deref().cloned() }

    fn diagnostics(&self) -> Vec<Diagnostic<String>> { self.diagnostics.clone() }
}

impl Classified for Diagnostic {
    fn class(&self) -> FailureClass { FailureClass::Refused }

    fn diagnostics(&self) -> Vec<Diagnostic<String>> { vec![Diagnostic { message: self.message.to_string(), position: self.position.clone(), related: self.related.clone() }] }
}

macro_rules! classified {
    (@class $error:ident) => { classed($error, $error.kind()) };
    (@class $error:ident { $($failure:pat $(if $guard:expr)? => $class:expr),+ $(,)? }) => { match $error { $($failure $(if $guard)? => $class),+ } };
    ($($source:ty $({ $($classes:tt)+ })? $(=> |$value:ident| $raised:expr)?;)+) => {$(
        impl Classified for $source {
            fn class(&self) -> FailureClass { classified!(@class self $({ $($classes)+ })?) }

            $(fn raised(self) -> DeploymentError {
                let $value = self;
                $raised
            })?
        }
    )+};
}

classified! {
    // --- [ENGINE]

    Reported { error => error.class };
    Ended { _ => FailureClass::Retry };
    Pending { _ => FailureClass::Unavailable };
    Regroup { _ => FailureClass::Forbidden };
    Unsupplied { _ => FailureClass::Unavailable };

    // --- [LIBRARIES]

    io::Error;
    zirbana_certificates::CertificateError;
    zirbana_telemetry::export::DeliveryError;
    zirbana_docker::devices::Shortage { _ => FailureClass::Refused };
    zirbana_dns::DnsError;
    zirbana_filesystem::DownloadError;
    zirbana_firewall::FirewallError;
    zirbana_code_hosts::github::GitHubError;
    zirbana_provisioning::graph::Invalid<Address> { _ => FailureClass::Refused };
    zirbana_registry::credentials::InvalidHost { _ => FailureClass::Refused };
    zirbana_monitoring::InvalidSetting { _ => FailureClass::Refused };
    zirbana_jobs::JobsError {
        Self::WorkerStopped { .. } => FailureClass::Defect,
        error => error.kind().into(),
    };
    zirbana_jobs::postgres::moves::MoveError;
    zirbana_kubernetes::KubernetesError;
    zirbana_leases::LeaseError {
        Self::Refused(refusal) => refusal.data().map_or_else(|| refusal.kind().into(), |RefusedClass { class }| class),
        Self::Start(source) | Self::Endpoint { source, .. } | Self::Io(source) => match source.class() {
            FailureClass::Refused => FailureClass::Unavailable,
            class => class,
        },
        Self::Encode(_) => FailureClass::Defect,
        error => error.kind().into(),
    };
    zirbana_lima::LimaError {
        Self::Command(_) | Self::NotInstalled { .. } => FailureClass::Unavailable,
        error => error.kind().into(),
    };
    zirbana_machine::MachineError;
    zirbana_mesh_networks::MeshError;
    zirbana_postgres::PostgresError;
    ProjectError { error => error.kind.into() } => |error| match error.app.clone() {
        Some(app) => DeploymentError::from(Arc::new(error)).at(Segment::App(app)),
        None => Arc::new(error).into(),
    };
    WriteError { Self(errors) => errors.first().kind.into() } => |error| error.0.into();
    ProviderError;
    Refusal { _ => FailureClass::Refused } => |message| Diagnostic { message, position: None, related: Vec::new() }.into();
    zirbana_registry::RegistryError;
    zirbana_certificates::acme::RequestError;
    zirbana_volumes::ServerError;
    zirbana_service_manager::ServiceError;
    zirbana_ssh::SshError;
    zirbana_telemetry::storage::StoreError;
    zirbana_terminal::TerminalError;
    zirbana::declaration::Undeclared { _ => FailureClass::Refused };
    zirbana_volumes::VolumeError;

    // --- [AGGREGATES]

    BuildError {
        Self::Docker(source) => source.class(),
        error => classed(error, error.kind()),
    } => |error| match error {
        Self::Independent(failures) => failures.into(),
        error => Arc::new(error).into(),
    };
    zirbana_object_storage::container::ContainerError => |error| match error {
        Self::Docker(source) => (*source).into(),
        Self::Store(source) => source.into(),
        error @ Self::Configured(_) => Arc::new(error).into(),
    };
    DockerError {
        Self::Cleanup { failure, .. } => failure.class(),
        error => classed(error, error.kind()),
    } => |error| match error {
        Self::Independent(failures) => failures.into(),
        Self::Cleanup { failure, cleanup } => DeploymentError::from(*failure).cleanup(*cleanup),
        error => Arc::new(error).into(),
    };
    zirbana::DocumentError { _ => FailureClass::Refused } => |error| match error {
        Self::Rules { refusals, .. } => refusals.into(),
        Self::Shape(source) => source.into(),
    };
    Failure<Address, ProviderError> {
        Self::Change(error) => error.class(),
        Self::Effect(error) => error.class(),
        Self::Unrestored { failure, .. } => failure.class(),
    } => |error| match error {
        Failure::Change(error) => error.into(),
        Failure::Effect(error) => error.into(),
        Failure::Unrestored { failure, cleanup } => DeploymentError::from(*failure).cleanup(*cleanup),
    };
    zirbana_placement::PlanError { error => error.kind().into() } => |error| match error {
        Self::Refused(refusals) => refusals.into(),
        Self::Unconnected { subject, reason } => DeploymentError::reported(FailureClass::Refused, reason.to_string()).at(*subject),
        Self::Unissued { producer, values } => Unsupplied([(producer.into(), values.iter().map(ToString::to_string).collect())].into()).into(),
        error => Arc::new(error).into(),
    };
    zirbana_reverse_proxy::traefik::RouteError => |error| match error {
        Self::Docker(source) => (*source).into(),
        error => Arc::new(error).into(),
    };
    zirbana_valkey::ValkeyError => |error| match error {
        Self::Independent(failures) => failures.into(),
        Self::Docker(source) => (*source).into(),
        error => Arc::new(error).into(),
    };

    // --- [OTHER_FORMS]

    bollard::errors::Error { _ => FailureClass::Unavailable } => |error| DockerError::from(error).into();
    zirbana_build::EcosystemError { _ => FailureClass::Refused } => |error| BuildError::from(error).into();
    InvalidValue { _ => FailureClass::Refused } => |error| Refusal::from(error).into();
    serde_json::Error { _ => FailureClass::Defect } => |error| DeploymentError::from(Arc::new(error)).during("write a value as JSON");
    serde_path_to_error::Error<serde_json::Error> { _ => FailureClass::Refused } => |error| DeploymentError::from(Arc::new(error)).during("read the recorded JSON value");
    zirbana_build::SourceError { _ => FailureClass::Refused } => |error| BuildError::from(error).into();
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn search<'held, E: Error + 'static>(error: &'held (dyn Error + 'static)) -> Option<&'held E> {
    error.downcast_ref().or_else(|| match (error.downcast_ref::<DeploymentError>(), error.downcast_ref::<io::Error>().and_then(io::Error::get_ref)) {
        (Some(failure), _) => failure.find(),
        (None, Some(inner)) => search(inner),
        (None, None) => error.source().and_then(search),
    })
}

pub(crate) fn classed(error: &(dyn Error + 'static), kind: ErrorKind) -> FailureClass { search::<StateFailure>(error).map_or_else(|| kind.into(), Classified::class) }
