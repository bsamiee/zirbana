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
use serde::{Serialize, Serializer};
use serde_with::SerializeAs;
use validated::Validated;
use zirbana::errors::{InvalidValue, Refusal, Subject, grouped};
use zirbana::names::Name;
use zirbana::project::DocumentError;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, Kind, Producer, Segment};
use zirbana_accounts::ProviderError;
use zirbana_backup::{RepositoryError, Unread};
use zirbana_build::{BuildError, EcosystemError, SourceError};
use zirbana_code_hosts::GitHubError;
use zirbana_configuration::ProjectError;
use zirbana_dns::DnsError;
use zirbana_docker::DockerError;
use zirbana_docker::devices::DeviceError;
use zirbana_jobs::JobsError;
use zirbana_leases::LeaseError;
use zirbana_lima::LimaError;
use zirbana_machine::MachineError;
use zirbana_machine::docker::{GROUP, PreparationError};
use zirbana_monitoring::InvalidSetting;
use zirbana_object_storage::container::ContainerError;
use zirbana_placement::PlanError;
use zirbana_postgres::PostgresError;
use zirbana_provisioning::errors::{ChangeError, Failure, Fault, StepError};
use zirbana_provisioning::graph::Invalid;
use zirbana_registry::RegistryError;
use zirbana_registry::credentials::InvalidHost;
use zirbana_reverse_proxy::traefik::RouteError;
use zirbana_service_manager::ServiceError;
use zirbana_service_manager::supervision::Signal;
use zirbana_ssh::SshError;
use zirbana_state::StateFailure;
use zirbana_telemetry::export::DeliveryError;
use zirbana_telemetry::storage::StoreError;
use zirbana_terminal::TerminalError;
use zirbana_valkey::ValkeyError;

use self::class::FailureClass;
use crate::accounts::AccountError;
use crate::continuity::data::Data;
use crate::definition::EvaluationError;
use crate::development::checkouts::CheckoutError;
use crate::network::connectivity::PathError;
use crate::plan::report::{Plan, Scope};
use crate::releases::delivery::ReconcileError;
use crate::releases::runs::RunHandle;
use crate::retirement::RemovalError;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod class;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Exchange {
    #[display("did not start")]
    Start,
    #[display("does not hold this session")]
    Hold,
    #[display("could not exchange a fixture")]
    Fixture,
    #[display("could not give a program its address")]
    Address,
    #[display("could not serve")]
    Serve,
}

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

#[derive(Debug, derive_more::Display)]
#[display("{source}")]
pub struct Annotated<A, E: ?Sized> {
    pub(crate) annotation: A,
    pub(crate) source: Box<E>,
}

impl<A> Annotated<A, dyn Error + Send + Sync> {
    #[must_use]
    pub fn downcast_ref<E: Error + 'static>(&self) -> Option<&E> { self.source.downcast_ref() }
}

impl<A: fmt::Debug, E: Error + ?Sized> Error for Annotated<A, E> {
    fn source(&self) -> Option<&(dyn Error + 'static)> { self.source.source() }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DeploymentError {
    #[error("{subject}")]
    At { subject: Subject, source: Box<Self> },
    #[error(transparent)]
    Within(Annotated<Name, Self>),
    #[error("could not {operation}")]
    During { operation: Cow<'static, str>, source: Box<Self> },
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Failed(NEVec<Self>),
    #[error("{}\ncleanup also failed: {}", Report::new(failure.as_ref()), Report::new(cleanup.as_ref()))]
    Cleanup { failure: Box<Self>, cleanup: Box<Self> },
    #[error(transparent)]
    Foreign(Annotated<FailureClass, dyn Error + Send + Sync>),
    #[error(transparent)]
    Shared(#[from] Arc<Self>),
    #[error("{}", refusals.iter().format("\n"))]
    Refused { refusals: NEVec<Refusal>, environment: Option<Name> },
    #[error("the definition holds no {kind} `{name}`{}", listed(*kind, name, held))]
    Undeclared { kind: Kind, name: Name, held: Vec<Name> },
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
    #[error("{0}")]
    Reported(String),
    #[error("run {id}: {}", failure.message)]
    RunFailed { id: uuid::Uuid, failure: Box<crate::requests::Failure<serde_json::Value>> },
    #[error("app `{app}` was not released, as {} did not finish", needs.iter().format(", "))]
    Unreleased { app: Name, needs: BTreeSet<Address> },
    #[error(transparent)]
    Change(#[from] ChangeError<Address>),
    #[error("unresolved: {0}")]
    Unresolved(&'static str),
    #[error("{}", waiting(_0))]
    Unsupplied(BTreeMap<Producer, BTreeSet<String>>),
    #[error("the saved plan for `{environment}` no longer applies because {reason}")]
    Stale { environment: Name, reason: String },
    #[error("the plan for `{}` has unresolved parts{}", _0.environment, unresolved(_0))]
    PartialPlan(Box<Plan>),
    #[error("the session process {exchange}")]
    Session { exchange: Exchange, source: LeaseError },
    #[error("could not reconcile the queues of database `{database}`")]
    Queues { database: String, source: JobsError },
    #[error("no retained archive for {0}")]
    NoArchive(Box<Data>),
    #[error("the report lists backups that failed")]
    IncompleteBackup,
    #[error(transparent)]
    Definition(Box<EvaluationError>),
    #[error(transparent)]
    Store(#[from] StateFailure),
    #[error(transparent)]
    Ssh(#[from] SshError),
    #[error(transparent)]
    Account(#[from] AccountError),
    #[error("{_0}. `backup remove` plans its removal")]
    Unread(Box<Unread>),
    #[error(transparent)]
    Repository(RepositoryError),
    #[error(transparent)]
    Retirement(Box<RemovalError>),
    #[error(transparent)]
    Postgres(#[from] PostgresError),
}

impl DeploymentError {
    pub(crate) fn retained_failure(&self) -> Option<&crate::requests::Failure<serde_json::Value>> {
        self.leaves(None).exactly_one().ok().and_then(|(_, leaf)| match leaf {
            Self::RunFailed { failure, .. } => Some(failure.as_ref()),
            _ => None,
        })
    }

    pub(crate) fn retained_run(&self) -> Option<&RunHandle> {
        self.leaves(None)
            .filter_map(|(_, leaf)| match leaf {
                Self::RunFailed { failure, .. } => failure.run.as_ref(),
                _ => None,
            })
            .exactly_one()
            .ok()
    }

    pub(crate) fn leaves<'held>(&'held self, within: Option<&'held Name>) -> Box<dyn Iterator<Item = (Option<&'held Name>, &'held Self)> + 'held> {
        match self {
            Self::At { subject, source } => source.leaves(environment_of(subject).or(within)),
            Self::Within(Annotated { annotation, source }) => source.leaves(Some(annotation)),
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
            Self::Within(Annotated { annotation, source }) => source.map_leaves(Some(&annotation), map).within(Some(annotation)),
            Self::During { operation, source } => source.map_leaves(within, map).during(operation),
            Self::Failed(errors) => Self::Failed(errors.into_nonempty_iter().map(|error| error.map_leaves(within, map)).collect()),
            Self::Cleanup { failure, cleanup } => failure.map_leaves(within, map).cleanup(cleanup.map_leaves(within, map)),
            leaf => map(leaf, within),
        }
    }

    pub(crate) fn is_superseded(&self) -> bool {
        let is_ended = |cause: &(dyn Error + 'static)| matches!(cause.downcast_ref(), Some(StateFailure::Ended { .. }));
        self.leaves(None).any(|(_, leaf)| match leaf {
            Self::Store(failure) => is_ended(failure),
            leaf => iter::successors(leaf.source(), |&cause| cause.source()).any(is_ended),
        })
    }

    #[must_use]
    pub fn is_unfinished(&self) -> bool { self.leaves(None).all(|(_, leaf)| matches!(leaf, Self::Change(ChangeError { fault: Fault::Unfinished(_), .. }))) }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.leaves(None).all(|(_, leaf)| match leaf {
            Self::Ended { cancel: Cancel::Requested, .. } => true,
            Self::RunFailed { failure, .. } => failure.cancelled,
            _ => false,
        })
    }

    #[must_use]
    pub fn needs_group(&self) -> bool {
        self.leaves(None)
            .try_fold(false, |needed, (_, leaf)| match leaf {
                Self::Ended { .. } => None,
                Self::RunFailed { failure, .. } if failure.cancelled => None,
                Self::Regroup => Some(true),
                _ => Some(needed),
            })
            .unwrap_or_default()
    }

    #[must_use]
    pub fn class(&self) -> FailureClass {
        match self {
            Self::Failed(errors) => errors.nonempty_iter().map(Self::class).max(),
            Self::At { source, .. } | Self::During { source, .. } | Self::Cleanup { failure: source, .. } | Self::Within(Annotated { source, .. }) => source.class(),
            Self::Shared(source) => source.class(),
            Self::Foreign(Annotated { annotation, .. }) => *annotation,
            Self::Change(error) => (&error.fault).into(),
            Self::Store(error) => error.into(),
            Self::Session { source, .. } => source.into(),
            Self::Ssh(error) => error.into(),
            Self::Account(error) => error.into(),
            Self::Repository(error) => error.into(),
            Self::Retirement(error) => FailureClass::from(&**error),
            Self::Postgres(error) => error.into(),
            Self::Queues { source, .. } => source.into(),
            Self::RunFailed { failure, .. } => failure.class,
            Self::Ended { .. } => FailureClass::Retry,
            Self::Regroup => FailureClass::Forbidden,
            Self::Unplanned { .. } => FailureClass::Defect,
            Self::IncompleteBackup | Self::PartialPlan(_) | Self::Reported(_) | Self::Unread(_) | Self::Unreleased { .. } | Self::Unresolved(_) | Self::Unsupplied(_) => FailureClass::Unavailable,
            Self::Definition(_)
            | Self::Destination { .. }
            | Self::NoArchive(_)
            | Self::Refused { .. }
            | Self::Resource { .. }
            | Self::Stale { .. }
            | Self::Undeclared { .. }
            | Self::Unsupported { .. } => FailureClass::Refused,
        }
    }

    pub(crate) fn foreign(class: FailureClass, source: impl Error + Send + Sync + 'static) -> Self { Self::Foreign(Annotated { annotation: class, source: Box::new(source) }) }

    pub fn all(errors: impl IntoIterator<Item = Self>) -> Result<(), Self> { NEVec::try_from_vec(errors.into_iter().collect()).map_or(Ok(()), |errors| Err(errors.into())) }

    pub(crate) fn collected<T>(outcomes: impl IntoIterator<Item = Result<T, Self>>) -> Result<Vec<T>, Self> {
        let (values, errors): (Vec<_>, Vec<_>) = outcomes.into_iter().partition_result();
        Self::all(errors).map(|()| values)
    }

    pub(crate) fn unsupplied(producer: Producer, value: impl fmt::Display) -> Self { Self::Unsupplied(BTreeMap::from([(producer, BTreeSet::from([value.to_string()]))])) }

    #[must_use]
    pub fn at(self, subject: impl Into<Subject>) -> Self {
        match (subject.into(), self) {
            (Subject::Declared(address), Self::Change(error)) if address == error.address => error.into(),
            (subject, Self::Failed(failures)) => Self::Failed(failures.into_nonempty_iter().map(|failure| failure.at(subject.clone())).collect()),
            (subject, Self::At { subject: held, source }) if subject == held => Self::At { subject, source },
            (subject, source) => Self::At { subject, source: Box::new(source) },
        }
    }

    #[must_use]
    pub fn during(self, operation: impl Into<Cow<'static, str>>) -> Self { Self::During { operation: operation.into(), source: Box::new(self) } }

    pub(crate) fn within(self, environment: Option<Name>) -> Self {
        match environment {
            Some(environment) => Self::Within(Annotated { annotation: environment, source: Box::new(self) }),
            None => self,
        }
    }

    pub(crate) fn contained<T>(result: Result<T, Self>) -> Result<Result<T, Self>, Self> {
        match result {
            Err(error) if error.leaves(None).any(|(_, leaf)| matches!(leaf, Self::Store(_) | Self::Change(ChangeError { fault: Fault::Unrecorded(_), .. }))) => Err(error),
            result => Ok(result),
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

    pub(crate) fn interrupted<T>(result: Result<T, Self>) -> Result<Result<T, Cancel>, Self> {
        match result {
            Err(Self::Ended { cancel, .. }) => Ok(Err(cancel)),
            result => result.map(Ok),
        }
    }
}

impl StepError<Address> for DeploymentError {
    fn is_stopped(&self) -> bool { self.leaves(None).all(|(_, leaf)| matches!(leaf, Self::Change(error) if error.is_stopped())) }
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
    bollard::errors::Error => |value| DockerError::from(value).into(),
    serde_json::Error => |value| Self::foreign(FailureClass::Defect, value).during("write a value as JSON"),
    serde_path_to_error::Error<serde_json::Error> => |value| Self::foreign(FailureClass::Refused, value).during("read the recorded JSON value"),
    Arc<PostgresError> => |value| Self::foreign(FailureClass::from(&*value), value),
    Arc<RegistryError> => |value| Self::foreign(FailureClass::from(&*value), value),
    ContainerError => |value| match value {
        ContainerError::Docker(source) => (*source).into(),
        ContainerError::Store(source) => source.into(),
    },
    EvaluationError => |value| Self::Definition(Box::new(value)),
    DockerError => |value| match value {
        DockerError::Cleanup { failure, cleanup } => Self::from(*failure).cleanup(*cleanup),
        value => Self::foreign(FailureClass::from(&value), value),
    },
    DocumentError => |value| match value {
        DocumentError::Rules { refusals, .. } => Self::Refused { refusals, environment: None },
        DocumentError::Shape(source) => source.into(),
    },
    DnsError => |value| AccountError::from(value).into(),
    Failure<Address, ProviderError> => |value| match value {
        Failure::Change(error) => error.into(),
        Failure::Effect(error) => error.into(),
    },
    EcosystemError => |value| BuildError::from(value).into(),
    GitHubError => |value| ReconcileError::from(value).into(),
    InvalidValue => |value| Self::from(Refusal::from(value)),
    Refusal => |value| Self::Refused { refusals: NEVec::new(value), environment: None },
    (Name, ProjectError) => |value| Self::from(value.1).at(Segment::App(value.0)),
    PlanError => |value| match value {
        PlanError::Refused(refusals) => Self::Refused { refusals, environment: None },
        PlanError::Unissued { producer, values } => Self::Unsupplied(BTreeMap::from([(producer.into(), values.iter().map(ToString::to_string).collect())])),
        value => Self::foreign(FailureClass::Refused, value),
    },
    ProviderError => |value| AccountError::from(value).into(),
    RepositoryError => |value| match value {
        RepositoryError::Unread(unread) => Self::Unread(unread),
        value => Self::Repository(value),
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
    io::Error, BuildError, CheckoutError, DeliveryError, DeviceError, Invalid<Address>, InvalidHost, InvalidSetting, LimaError, MachineError, PathError, PreparationError, ProjectError, ReconcileError,
    RecordError, RegistryError, ServiceError, StoreError, TerminalError,
}

// --- [SCOPES]

fn environment_of(subject: &Subject) -> Option<&Name> {
    match subject {
        Subject::Declared(address) if let [Segment::Environment(name)] = address.segments() => Some(name),
        Subject::Declared(_) | Subject::Backend | Subject::Local => None,
    }
}

// --- [SERIALIZATION]

pub(crate) struct ErrorReport;

impl<E: Error> SerializeAs<E> for ErrorReport {
    fn serialize_as<S: Serializer>(error: &E, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&Report::new(error)) }
}

pub(crate) struct Outcome;

impl<T: Serialize, E: Error> SerializeAs<Result<T, E>> for Outcome {
    fn serialize_as<S: Serializer>(outcome: &Result<T, E>, serializer: S) -> Result<S::Ok, S::Error> { zirbana_machine::facts::outcome(outcome, serializer) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn refused(address: &Address, reason: impl Into<String>) -> DeploymentError { DeploymentError::Resource { address: Box::new(address.clone()), reason: reason.into() } }

pub(crate) fn both<A, B>(first: Result<A, DeploymentError>, second: Result<B, DeploymentError>) -> Result<(A, B), DeploymentError> {
    Validated::from(first).map2(Validated::from(second), |first, second| (first, second)).ok().map_err(DeploymentError::from)
}

pub(crate) fn waiting(needs: &BTreeMap<Producer, BTreeSet<String>>) -> impl fmt::Display {
    fmt::from_fn(move |out| write!(out, "waits for {}", needs.iter().format_with(", ", |(producer, values), part| part(&format_args!("the {} of {producer}", values.iter().format(" and "))))))
}

fn listed(kind: Kind, missing: &Name, held: &[Name]) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        let names = iter::chain(kind.reserved(), held.iter().map(AsRef::<str>::as_ref)).filter(|name| *name != missing.as_ref()).collect::<Vec<_>>();
        match names.as_slice() {
            [] => Ok(()),
            names => write!(out, ", where it holds {}", names.iter().format_with(", ", |name, to| to(&format_args!("`{name}`")))),
        }
    })
}

fn unresolved(plan: &Plan) -> impl fmt::Display {
    fmt::from_fn(|out| match &plan.scope {
        Scope::Local { failures, .. } => failures.iter().try_for_each(|failure| write!(out, "\n{}", Report::new(failure))),
        Scope::Named { inventory, .. } => {
            inventory.unscheduled.iter().try_for_each(|failure| write!(out, "\n{}", Report::new(failure)))?;
            inventory.unresolved().try_for_each(|(subject, reason)| match subject {
                Some(subject) => write!(out, "\n`{subject}`: {reason}"),
                None => write!(out, "\n{reason}"),
            })
        }
    })
}
