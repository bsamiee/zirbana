use core::error::Error;
use core::num::NonZero;
use core::{fmt, iter};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;
use std::sync::Arc;

use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use serde_with::{DeserializeAs, SerializeAs};
use validated::Validated;
use zirbana::DocumentError;
use zirbana::declaration::{Lookup, Undeclared};
use zirbana::diagnostics::Diagnostic;
use zirbana::errors::{InvalidValue, Refusal, Subject, grouped};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, LOCAL, Producer, Segment};
use zirbana_accounts::ProviderError;
use zirbana_build::{BuildError, EcosystemError, SourceError};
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
use zirbana_machine::docker::GROUP;
use zirbana_mesh_networks::MeshError;
use zirbana_monitoring::InvalidSetting;
use zirbana_object_storage::container::ContainerError;
use zirbana_placement::PlanError;
use zirbana_postgres::PostgresError;
use zirbana_provisioning::errors::{ChangeError, Fault, LedgerError, Pending, StepError};
use zirbana_provisioning::graph::Invalid;
use zirbana_registry::RegistryError;
use zirbana_registry::credentials::InvalidHost;
use zirbana_reverse_proxy::traefik::RouteError;
use zirbana_service_manager::ServiceError;
use zirbana_service_manager::supervision::Signal;
use zirbana_ssh::SshError;
use zirbana_state::{StateFailure, Unreleased};
use zirbana_telemetry::export::DeliveryError;
use zirbana_telemetry::storage::StoreError;
use zirbana_terminal::TerminalError;
use zirbana_valkey::ValkeyError;
use zirbana_volumes::{ServerError, VolumeError};

use self::class::FailureClass;
use self::failure::{Evidence, Failure, RunHandle, SuggestedArguments, SuggestedCall, SuggestedRemoval, Suggestion};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod class;
pub(crate) mod failure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Cancel {
    #[display("was cancelled by the caller")]
    Requested,
    #[display("passed its time limit of {_0}")]
    Timeout(Duration),
    #[display("received the signal `{_0}`")]
    Signal(Signal),
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RecordError {
    #[error("the store's record of `{instance}` holds no {field}")]
    Missing { instance: Name, field: String },
    #[error("cannot transfer data implicitly. {}", _0.iter().format("\n"))]
    Retained(NEVec<String>),
}

impl RecordError {
    pub(crate) fn retained(reasons: impl IntoIterator<Item = String>) -> Result<(), Self> { NEVec::try_from_vec(reasons.into_iter().collect()).map_or(Ok(()), |reasons| Err(Self::Retained(reasons))) }
}

// --- [CAUSES]

#[derive(Debug, derive_more::Display)]
#[display("{source}")]
pub struct ScopedError {
    environment: Name,
    is_declared: bool,
    pub(crate) source: Box<DeploymentError>,
}

impl Error for ScopedError {
    fn source(&self) -> Option<&(dyn Error + 'static)> { self.source.source() }
}

#[derive(Debug, derive_more::Display)]
#[display("{source}")]
pub struct ForeignError {
    recovery: Box<Recovery>,
    source: Box<dyn Error + Send + Sync>,
}

impl ForeignError {
    pub const fn class(&self) -> FailureClass { self.recovery.class }

    pub fn downcast_ref<E: Error + 'static>(&self) -> Option<&E> { self.source.downcast_ref() }
}

impl Error for ForeignError {
    fn source(&self) -> Option<&(dyn Error + 'static)> { self.source.source() }
}

#[derive(Debug, Clone)]
pub(crate) struct Recovery {
    pub(crate) class: FailureClass,
    pub(crate) next: Option<Suggestion> = None,
    pub(crate) diagnostics: Vec<Diagnostic<String>> = Vec::new(),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Surrounding<'held> {
    environment: &'held Name,
    is_declared: bool,
}

impl<'held> Surrounding<'held> {
    pub(crate) const fn declared(environment: &'held Name) -> Self { Self { environment, is_declared: true } }

    pub(crate) const fn preview(environment: &'held Name) -> Self { Self { environment, is_declared: false } }

    pub(crate) fn of(document: &Document, environment: &'held Name) -> Self {
        Self { environment, is_declared: environment.as_ref() == LOCAL || document.environments.find(environment).is_some_and(|named| !named.preview) }
    }

    fn at(subject: &'held Subject, outer: Option<Self>) -> Option<Self> {
        let entered = environment_of(subject).filter(|environment| outer.is_none_or(|outer| outer.environment != *environment));
        entered.map(Self::declared).or(outer)
    }
}

// --- [FAILURES]

#[derive(Debug, thiserror::Error, schemars::JsonSchema)]
#[schemars(with = "Failure")]
#[non_exhaustive]
pub enum DeploymentError {
    #[error("{subject}")]
    At { subject: Subject, source: Box<Self> },
    #[error(transparent)]
    Within(ScopedError),
    #[error("could not {operation}")]
    During { operation: Cow<'static, str>, source: Box<Self> },
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Failed(NEVec<Self>),
    #[error("{}\ncleanup also failed: {}", Report::new(failure.as_ref()), Report::new(cleanup.as_ref()))]
    Cleanup { failure: Box<Self>, cleanup: Box<Self> },
    #[error(transparent)]
    Shared(#[from] Arc<Self>),
    #[error(transparent)]
    Foreign(ForeignError),
    #[error("{}", refusals.iter().format("\n"))]
    Refused { refusals: NEVec<Refusal>, environment: Option<Name> },
    #[error(transparent)]
    Undeclared(#[from] Undeclared),
    #[error("`{command}` {cancel}, so it stopped waiting on each call it held and started no other")]
    Ended { command: &'static str, cancel: Cancel },
    #[error("this process started before its user joined the group `{GROUP}`, which opens Docker. Start it again from a new login")]
    Regroup,
    #[error("the plan holds nothing for `{name}`, which a step of it needs")]
    Unplanned { name: Name },
    #[error("`{name}`: {reason}")]
    Destination { name: String, reason: String },
    #[error("`{target}`: {reason}")]
    Unsupported { target: Name, reason: String },
    #[error("{address} {reason}")]
    Resource { address: Box<Address>, reason: String },
    #[error("{reason}")]
    Reported { class: FailureClass, reason: String },
    #[error("{}{}", fmt::from_fn(|out| _0.run.iter().try_for_each(|run| write!(out, "run {}: ", run.id))), _0.message)]
    Recorded(Box<Failure<Value>>),
    #[error("unresolved: {0}")]
    Unresolved(&'static str),
    #[error("{}", waiting(_0))]
    Unsupplied(BTreeMap<Producer, BTreeSet<String>>),
    #[error("the saved plan for `{environment}` no longer applies because {reason}")]
    Stale { environment: Name, reason: String },
    #[error(transparent)]
    Change(Box<ChangeError<Address>>),
    #[error(transparent)]
    Store(#[from] StateFailure),
    #[error(transparent)]
    Ssh(#[from] Arc<SshError>),
    #[error(transparent)]
    Provider(Box<ProviderError>),
    #[error(transparent)]
    Postgres(Box<PostgresError>),
}

impl DeploymentError {
    // --- [CONSTRUCTION]

    pub(crate) fn raised(recovery: Recovery, source: impl Error + Send + Sync + 'static) -> Self { Self::Foreign(ForeignError { recovery: Box::new(recovery), source: Box::new(source) }) }

    pub fn foreign(class: FailureClass, source: impl Error + Send + Sync + 'static) -> Self { Self::raised(Recovery { class, .. }, source) }

    pub fn reported(class: FailureClass, reason: impl Into<String>) -> Self { Self::Reported { class, reason: reason.into() } }

    pub(crate) fn unsupplied(producer: Producer, value: impl fmt::Display) -> Self { Self::Unsupplied(BTreeMap::from([(producer, BTreeSet::from([value.to_string()]))])) }

    pub fn all(errors: impl IntoIterator<Item = Self>) -> Result<(), Self> { NEVec::try_from_vec(errors.into_iter().collect()).map_or(Ok(()), |errors| Err(errors.into())) }

    pub(crate) fn collected<T>(outcomes: impl IntoIterator<Item = Result<T, Self>>) -> Result<Vec<T>, Self> {
        let (values, errors): (Vec<_>, Vec<_>) = outcomes.into_iter().partition_result();
        Self::all(errors).map(|()| values)
    }

    // --- [CONTEXT]

    pub fn at(self, subject: impl Into<Subject>) -> Self {
        match (subject.into(), self) {
            (Subject::Declared(address), Self::Change(error)) if address == error.address => Self::Change(error),
            (Subject::Declared(address), Self::Resource { address: held, reason }) if address == *held => Self::Resource { address: held, reason },
            (subject, Self::Failed(failures)) => Self::Failed(failures.into_nonempty_iter().map(|failure| failure.at(subject.clone())).collect()),
            (subject, Self::At { subject: held, source }) if subject == held => Self::At { subject, source },
            (subject, source) => Self::At { subject, source: Box::new(source) },
        }
    }

    pub fn during(self, operation: impl Into<Cow<'static, str>>) -> Self { Self::During { operation: operation.into(), source: Box::new(self) } }

    pub(crate) fn within(self, surrounding: Option<Surrounding<'_>>) -> Self {
        match surrounding {
            Some(Surrounding { environment, is_declared }) => Self::Within(ScopedError { environment: environment.clone(), is_declared, source: Box::new(self) }),
            None => self,
        }
    }

    pub(crate) fn cleanup(self, cleanup: impl Into<Self>) -> Self { Self::Cleanup { failure: Box::new(self), cleanup: Box::new(cleanup.into()) } }

    pub(crate) fn cleaned<T>(result: Result<T, Self>, cleanup: Result<(), Self>) -> Result<T, Self> {
        match (result, cleanup) {
            (Err(source), Err(failure)) => Err(source.cleanup(failure)),
            (result, Ok(())) => result,
            (Ok(_), Err(failure)) => Err(failure),
        }
    }

    // --- [TRAVERSAL]

    pub(crate) fn leaves<'held>(&'held self, within: Option<Surrounding<'held>>) -> Box<dyn Iterator<Item = (Option<Surrounding<'held>>, &'held Self)> + 'held> {
        match self {
            Self::At { subject, source } => source.leaves(Surrounding::at(subject, within)),
            Self::Within(ScopedError { environment, is_declared, source }) => source.leaves(Some(Surrounding { environment, is_declared: *is_declared })),
            Self::During { source, .. } => source.leaves(within),
            Self::Shared(source) => source.leaves(within),
            Self::Failed(errors) => Box::new(errors.iter().flat_map(move |error| error.leaves(within))),
            Self::Cleanup { failure, cleanup } => Box::new(failure.leaves(within).chain(cleanup.leaves(within))),
            leaf => Box::new(iter::once((within, leaf))),
        }
    }

    pub(crate) fn map_leaves(self, within: Option<&Name>, map: &impl Fn(Self, Option<&Name>) -> Self) -> Self {
        match self {
            Self::At { subject, source } => source.map_leaves(environment_of(&subject).or(within), map).at(subject),
            Self::Within(ScopedError { environment, is_declared, source }) => source.map_leaves(Some(&environment), map).within(Some(Surrounding { environment: &environment, is_declared })),
            Self::During { operation, source } => source.map_leaves(within, map).during(operation),
            Self::Shared(source) => Arc::try_unwrap(source).map_or_else(Self::Shared, |source| source.map_leaves(within, map)),
            Self::Failed(errors) => Self::Failed(errors.into_nonempty_iter().map(|error| error.map_leaves(within, map)).collect()),
            Self::Cleanup { failure, cleanup } => failure.map_leaves(within, map).cleanup(cleanup.map_leaves(within, map)),
            leaf => map(leaf, within),
        }
    }

    fn causes(&self) -> impl Iterator<Item = &(dyn Error + 'static)> {
        let held: Option<&(dyn Error + 'static)> = match self {
            Self::Foreign(ForeignError { source, .. }) => Some(source.as_ref()),
            Self::Change(error) => Some(&**error),
            Self::Store(error) => Some(error),
            Self::Ssh(error) => Some(&**error),
            Self::Provider(error) => Some(&**error),
            Self::Postgres(error) => Some(&**error),
            leaf => leaf.source(),
        };
        held.into_iter().flat_map(class::causes)
    }

    pub fn find<E: Error + 'static>(&self) -> Option<&E> { self.leaves(None).find_map(|(_, leaf)| leaf.causes().find_map(<dyn Error>::downcast_ref)) }

    pub(crate) fn into_source<E: Error + 'static>(self) -> Result<E, Self> {
        match self {
            Self::Foreign(ForeignError { recovery, source }) => source.downcast::<E>().map(|source| *source).map_err(|source| Self::Foreign(ForeignError { recovery, source })),
            error => Err(error),
        }
    }

    // --- [QUESTIONS]

    pub fn class(&self) -> FailureClass {
        match self {
            Self::Failed(errors) => errors.nonempty_iter().map(Self::class).max(),
            Self::At { source, .. } | Self::During { source, .. } | Self::Cleanup { failure: source, .. } | Self::Within(ScopedError { source, .. }) => source.class(),
            Self::Shared(source) => source.class(),
            Self::Foreign(error) => error.class(),
            Self::Reported { class, .. } => *class,
            Self::Change(error) => (&error.fault).into(),
            Self::Store(error) => error.into(),
            Self::Ssh(error) => FailureClass::from(&**error),
            Self::Provider(error) => (&**error).into(),
            Self::Postgres(error) => (&**error).into(),
            Self::Recorded(failure) => failure.class,
            Self::Ended { .. } | Self::Stale { .. } => FailureClass::Retry,
            Self::Regroup => FailureClass::Forbidden,
            Self::Unplanned { .. } => FailureClass::Defect,
            Self::Unresolved(_) | Self::Unsupplied(_) => FailureClass::Unavailable,
            Self::Destination { .. } | Self::Refused { .. } | Self::Resource { .. } | Self::Undeclared(_) | Self::Unsupported { .. } => FailureClass::Refused,
        }
    }

    pub fn advice(&self) -> Option<SuggestedCall> { self.advice_within(None) }

    pub(crate) fn advice_within(&self, outer: Option<&Name>) -> Option<SuggestedCall> { self.leaves(outer.map(Surrounding::declared)).find_map(|(environment, leaf)| leaf.suggestion(environment)) }

    fn suggestion(&self, surrounding: Option<Surrounding<'_>>) -> Option<SuggestedCall> {
        let environment = surrounding.map(|Surrounding { environment, .. }| environment);
        let here = |call: fn(SuggestedArguments) -> SuggestedCall| Suggestion::Here(call).call(environment);
        let own = |partition: &str| partition.parse::<Name>().ok().filter(|_| environment.map_or(LOCAL, AsRef::as_ref) == partition);
        let suggested = match self {
            Self::Foreign(ForeignError { recovery, .. }) => recovery.next.as_ref()?.call(environment),
            Self::Recorded(failure) => failure.next.as_deref().cloned(),
            Self::Stale { environment, .. } => Some(SuggestedCall::Plan(environment.clone().into())),
            Self::Store(StateFailure::Held { partition, .. }) => own(partition).map(|name| SuggestedCall::StateInspect(name.into())),
            Self::Store(StateFailure::Changed { partition, .. }) => own(partition).map(|name| SuggestedCall::Plan(name.into())),
            Self::Change(ChangeError { address, fault, .. }) => match fault {
                Fault::Stale => here(SuggestedCall::Plan),
                Fault::Open => here(SuggestedCall::StateRepair),
                Fault::Unresolved(_) => here(SuggestedCall::StateInspect),
                Fault::Abandoned(objects) => {
                    let delete = objects.iter().map(|object| address.child(Segment::Order(object.request))).collect();
                    Some(SuggestedCall::Destroy(SuggestedRemoval { environment: environment?.clone(), workloads: false, delete, place: None }))
                }
                Fault::Incomparable(_) | Fault::Invalid(_) | Fault::Irreversible | Fault::Rejected { .. } | Fault::Unfinished(_) | Fault::Unrecorded(_) | Fault::Unsupplied { .. } => None,
            },
            _ => None,
        };
        suggested.filter(|call| !matches!(call, SuggestedCall::Plan(_)) || surrounding.is_none_or(|surrounding| surrounding.is_declared))
    }

    pub fn diagnostics(&self) -> Vec<Diagnostic<String>> {
        let diagnostics = self.leaves(None).flat_map(|(_, leaf)| match leaf {
            Self::Foreign(ForeignError { recovery, .. }) => recovery.diagnostics.as_slice(),
            Self::Recorded(failure) => &failure.diagnostics,
            _ => &[],
        });
        diagnostics.cloned().collect()
    }

    pub(crate) fn retained_failure(&self) -> Option<&Failure<Value>> {
        self.leaves(None).exactly_one().ok().and_then(|(_, leaf)| match leaf {
            Self::Recorded(failure) => Some(failure.as_ref()),
            _ => None,
        })
    }

    pub(crate) fn retained_run(&self) -> Option<&RunHandle> {
        self.leaves(None)
            .filter_map(|(_, leaf)| match leaf {
                Self::Recorded(failure) => failure.run.as_ref(),
                _ => None,
            })
            .exactly_one()
            .ok()
    }

    pub fn is_unfinished(&self) -> bool { self.leaves(None).all(|(_, leaf)| leaf.unfinished().is_some()) }

    pub(crate) fn is_awaited(&self) -> bool { self.leaves(None).all(|(_, leaf)| matches!(leaf.unfinished(), Some(Pending::Awaiting(_)))) }

    pub(crate) fn is_postponed(&self) -> bool {
        self.leaves(None).all(|(_, leaf)| match leaf {
            Self::Store(StateFailure::Held { .. } | StateFailure::Changed { .. }) | Self::Ended { cancel: Cancel::Requested | Cancel::Signal(_), .. } => true,
            leaf => matches!(leaf.pending(), Some(Pending::Stopped | Pending::Unobserved | Pending::Underway { .. } | Pending::Awaiting(_))),
        })
    }

    fn unfinished(&self) -> Option<&Pending> { self.causes().find_map(<dyn Error>::downcast_ref) }

    pub(crate) fn is_superseded(&self) -> bool { self.leaves(None).flat_map(|(_, leaf)| leaf.causes()).any(|cause| matches!(cause.downcast_ref(), Some(StateFailure::Ended { .. }))) }

    pub fn is_cancelled(&self) -> bool {
        self.leaves(None).all(|(_, leaf)| match leaf {
            Self::Ended { cancel: Cancel::Requested, .. } => true,
            Self::Recorded(failure) => failure.cancelled,
            _ => false,
        })
    }

    pub fn needs_group(&self) -> bool {
        self.leaves(None)
            .try_fold(false, |needed, (_, leaf)| match leaf {
                Self::Ended { .. } => None,
                Self::Recorded(failure) if failure.cancelled => None,
                Self::Regroup => Some(true),
                _ => Some(needed),
            })
            .unwrap_or_default()
    }

    // --- [RESULTS]

    pub(crate) fn contained<T>(result: Result<T, Self>) -> Result<Result<T, Self>, Self> {
        match result {
            Err(error) if error.is_unrecorded() => Err(error),
            result => Ok(result),
        }
    }

    pub(crate) fn unless_ended<T>(result: Result<T, Self>) -> Result<Result<T, Self>, Self> {
        match result {
            Err(error) if error.leaves(None).any(|(_, leaf)| matches!(leaf, Self::Ended { .. })) => Err(error),
            result => Self::contained(result),
        }
    }

    pub(crate) fn interrupted<T>(result: Result<T, Self>) -> Result<Result<T, Cancel>, Self> {
        match result {
            Err(Self::Ended { cancel, .. }) => Ok(Err(cancel)),
            result => result.map(Ok),
        }
    }
}

impl StepError<Address> for DeploymentError {
    fn pending(&self) -> Option<&Pending> {
        self.leaves(None).map(|(_, leaf)| leaf.unfinished()).max_by_key(|pending| match pending {
            Some(Pending::Stopped) => 0,
            Some(Pending::Expired) => 1,
            Some(Pending::Awaiting(_)) => 2,
            None => 3,
            Some(Pending::Unobserved | Pending::Underway { .. }) => 4,
        })?
    }

    fn is_unrecorded(&self) -> bool { self.find::<LedgerError>().is_some() || self.leaves(None).any(|(_, leaf)| matches!(leaf, Self::Store(_))) }

    fn with_cleanup(self, cleanup: Self) -> Self { self.cleanup(cleanup) }
}

impl From<Unreleased<Self>> for DeploymentError {
    fn from(Unreleased { failure, release }: Unreleased<Self>) -> Self { failure.cleanup(release) }
}

impl From<SshError> for DeploymentError {
    fn from(error: SshError) -> Self { Arc::new(error).into() }
}

impl<E> From<NEVec<E>> for DeploymentError
where Self: From<E>
{
    fn from(failures: NEVec<E>) -> Self {
        let (needs, failures): (Vec<_>, Vec<_>) = failures.into_iter().map(Self::from).partition_map(|failure| match failure {
            Self::Unsupplied(needs) => Either::Left(needs),
            failure => Either::Right(failure),
        });
        match NEVec::try_from_vec(failures) {
            None => Self::Unsupplied(grouped(needs.into_iter().flatten())),
            Some(failures) if failures.len() == NonZero::<usize>::MIN => failures.into_nonempty_iter().next().0,
            Some(failures) => Self::Failed(failures),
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

macro_rules! foreign {
    ($($source:ty),+ $(,)?) => {
        converted! { $($source => |value| Self::foreign(FailureClass::from(&value), value)),+ }
    };
}

converted! {
    ChangeError<Address> => |value| Self::Change(Box::new(value)),
    BuildError => |value| match value {
        BuildError::Independent(failures) => failures.into(),
        value => Self::foreign(FailureClass::from(&value), value),
    },
    PostgresError => |value| Self::Postgres(Box::new(value)),
    ProviderError => |value| Self::Provider(Box::new(value)),
    bollard::errors::Error => |value| DockerError::from(value).into(),
    serde_json::Error => |value| Self::foreign(FailureClass::Defect, value).during("write a value as JSON"),
    serde_path_to_error::Error<serde_json::Error> => |value| Self::foreign(FailureClass::Refused, value).during("read the recorded JSON value"),
    Arc<PostgresError> => |value| Self::foreign(FailureClass::from(&*value), value),
    Arc<RegistryError> => |value| Self::foreign(FailureClass::from(&*value), value),
    Arc<StateFailure> => |value| Self::foreign(FailureClass::from(&*value), value),
    ContainerError => |value| match value {
        ContainerError::Docker(source) => (*source).into(),
        ContainerError::Store(source) => source.into(),
        value @ ContainerError::Configured(_) => Self::foreign(value.kind().into(), value),
    },
    DockerError => |value| match value {
        DockerError::Independent(failures) => failures.into(),
        DockerError::Cleanup { failure, cleanup } => Self::from(*failure).cleanup(*cleanup),
        value => Self::foreign(FailureClass::from(&value), value),
    },
    DocumentError => |value| match value {
        DocumentError::Rules { refusals, .. } => Self::Refused { refusals, environment: None },
        DocumentError::Shape(source) => source.into(),
    },
    zirbana_provisioning::errors::Failure<Address, ProviderError> => |value| match value {
        zirbana_provisioning::errors::Failure::Change(error) => error.into(),
        zirbana_provisioning::errors::Failure::Effect(error) => error.into(),
        zirbana_provisioning::errors::Failure::Unrestored { failure, cleanup } => Self::from(*failure).cleanup(*cleanup),
    },
    EcosystemError => |value| BuildError::from(value).into(),
    InvalidValue => |value| Self::from(Refusal::from(value)),
    Failure => |value| Self::Recorded(Box::new(Failure { partial: None, ..value })),
    Refusal => |value| Self::Refused { refusals: NEVec::new(value), environment: None },
    (Name, ProjectError) => |value| Self::from(value.1).at(Segment::App(value.0)),
    PlanError => |value| match value {
        PlanError::Refused(refusals) => Self::Refused { refusals, environment: None },
        PlanError::Unconnected { subject, reason } => Self::reported(FailureClass::Refused, reason.to_string()).at(*subject),
        PlanError::Unissued { producer, values } => Self::Unsupplied(BTreeMap::from([(producer.into(), values.iter().map(ToString::to_string).collect())])),
        value => Self::foreign(value.kind().into(), value),
    },
    RouteError => |value| match value {
        RouteError::Docker(source) => Self::from(*source),
        value => Self::foreign(FailureClass::from(&value), value),
    },
    SourceError => |value| BuildError::from(value).into(),
    ValkeyError => |value| match value {
        ValkeyError::Docker(source) => (*source).into(),
        value => Self::foreign(FailureClass::from(&value), value),
    },
}

foreign! {
    io::Error, CertificateError, DeliveryError, DeviceError, DnsError, DownloadError, FirewallError, GitHubError, Invalid<Address>, InvalidHost, InvalidSetting, JobsError,
        KubernetesError, LeaseError, LimaError, MachineError, MeshError,
    ProjectError, RecordError, RegistryError, RequestError, ServerError, ServiceError, StoreError, TerminalError, VolumeError,
}

// --- [SCOPES]

fn environment_of(subject: &Subject) -> Option<&Name> {
    match subject {
        Subject::Declared(address) if let [Segment::Environment(name)] = address.segments() => Some(name),
        Subject::Declared(_) | Subject::Backend | Subject::Local => None,
    }
}

// --- [SERIALIZATION]

impl Serialize for DeploymentError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { Failure::from(self).serialize(serializer) }
}

impl<'de> Deserialize<'de> for DeploymentError {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> { <Failure as Deserialize>::deserialize(deserializer).map(Self::from) }
}

pub(crate) struct ErrorReport;

impl<E: Error> SerializeAs<E> for ErrorReport {
    fn serialize_as<S: Serializer>(error: &E, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&Report::new(error)) }
}

pub(crate) struct Outcome;

impl<T: Serialize, E: Error> SerializeAs<Result<T, E>> for Outcome {
    fn serialize_as<S: Serializer>(outcome: &Result<T, E>, serializer: S) -> Result<S::Ok, S::Error> { zirbana_machine::facts::outcome(outcome, serializer) }
}

impl<T: Serialize> SerializeAs<Result<T, Failure>> for Outcome {
    fn serialize_as<S: Serializer>(outcome: &Result<T, Failure>, serializer: S) -> Result<S::Ok, S::Error> {
        outcome.as_ref().map_or_else(|failure| Evidence::Failed { failure: failure.clone() }, Evidence::Read).serialize(serializer)
    }
}

impl<'de, T: Deserialize<'de>> DeserializeAs<'de, Result<T, Failure>> for Outcome {
    fn deserialize_as<D: Deserializer<'de>>(deserializer: D) -> Result<Result<T, Failure>, D::Error> { Evidence::deserialize(deserializer).map(Result::from) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn refused(address: &Address, reason: impl Into<String>) -> DeploymentError { DeploymentError::Resource { address: Box::new(address.clone()), reason: reason.into() } }

pub(crate) fn unsupported_by(target: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: target.clone(), reason: reason.into() } }

pub(crate) fn both<A, B>(first: Result<A, DeploymentError>, second: Result<B, DeploymentError>) -> Result<(A, B), DeploymentError> {
    Validated::from(first).map2(Validated::from(second), |first, second| (first, second)).ok().map_err(DeploymentError::from)
}

pub(crate) fn waiting(needs: &BTreeMap<Producer, BTreeSet<String>>) -> impl fmt::Display {
    fmt::from_fn(move |out| write!(out, "waits for {}", needs.iter().format_with(", ", |(producer, values), part| part(&format_args!("the {} of {producer}", values.iter().format(" and "))))))
}
