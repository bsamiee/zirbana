use core::error::Error;
use core::num::NonZero;
use core::{fmt, iter};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::error::Report;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use validated::Validated;
use zirbana::diagnostics::SourcePosition;
use zirbana::errors::{InvalidValue, Refusal, Subject};
use zirbana::names::{Key, Name};
use zirbana::project::DocumentError;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, Kind, Segment};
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
use zirbana_placement::PlanError;
use zirbana_postgres::PostgresError;
use zirbana_provisioning::execution::{ChangeError, Failure, Fault};
use zirbana_provisioning::graph::Invalid;
use zirbana_registry::RegistryError;
use zirbana_registry::credentials::InvalidHost;
use zirbana_reverse_proxy::RouteError;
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
use crate::continuity::Database;
use crate::definition::DefinitionError;
use crate::delivery::ReconcileError;
use crate::development::checkouts::CheckoutError;
use crate::network::connectivity::PathError;
use crate::report::{Plan, Scope};
use crate::requests::Advice;
use crate::requests::backups::BackupList;
use crate::requests::releases::{self, Destroy};
use crate::requests::state::{Inspect, Repair, Revisions};
use crate::retirement::RemovalError;
use crate::rollback::RestoreError;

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

#[derive(Debug)]
pub struct Foreign {
    class: FailureClass,
    source: Box<dyn Error + Send + Sync>,
}

impl Foreign {
    #[must_use]
    pub fn downcast_ref<E: Error + 'static>(&self) -> Option<&E> { self.source.downcast_ref() }
}

impl fmt::Display for Foreign {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.source.fmt(out) }
}

impl Error for Foreign {
    fn source(&self) -> Option<&(dyn Error + 'static)> { self.source.source() }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DeploymentError {
    #[error("{subject}")]
    At { subject: Subject, source: Box<Self> },
    #[error("could not {operation}")]
    During { operation: Cow<'static, str>, source: Box<Self> },
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Failed(NEVec<Self>),
    #[error("{}\ncleanup also failed: {}", Report::new(failure.as_ref()), Report::new(cleanup.as_ref()))]
    Cleanup { failure: Box<Self>, cleanup: Box<Self> },
    #[error(transparent)]
    Foreign(Foreign),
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
    #[error("app `{app}` was not released, as {} did not finish", needs.iter().format(", "))]
    Unreleased { app: Name, needs: BTreeSet<Address> },
    #[error(transparent)]
    Change(#[from] ChangeError<Address>),
    #[error("the report lists {0} that remain unresolved")]
    Unresolved(&'static str),
    #[error("the saved plan for `{environment}` no longer applies because {reason}")]
    Stale { environment: Name, reason: String },
    #[error("the plan for `{}` has unresolved parts{}", _0.environment, unresolved(_0))]
    PartialPlan(Box<Plan>),
    #[error("the session process {exchange}")]
    Session { exchange: Exchange, source: LeaseError },
    #[error("cannot describe the queries of app `{app}` for `{resource}` in `{}`", .directory.display())]
    QueryFiles { app: Name, resource: Key, directory: PathBuf, source: Box<Self> },
    #[error("could not reconcile the queues of database `{database}`")]
    Queues { database: String, source: JobsError },
    #[error("no retained archive for {0}")]
    NoArchive(Database),
    #[error("the report lists PostgreSQL backups that failed")]
    IncompleteBackup,
    #[error(transparent)]
    Terminal(#[from] TerminalError),
    #[error(transparent)]
    Definition(Box<DefinitionError>),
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
    fn leaves(&self) -> Box<dyn Iterator<Item = &Self> + '_> {
        match self {
            Self::Failed(errors) => Box::new(errors.iter().flat_map(Self::leaves)),
            Self::Cleanup { failure, cleanup } => Box::new(failure.leaves().chain(cleanup.leaves())),
            Self::At { source, .. } | Self::During { source, .. } | Self::QueryFiles { source, .. } => source.leaves(),
            Self::Shared(source) => source.leaves(),
            leaf => Box::new(iter::once(leaf)),
        }
    }

    #[must_use]
    pub fn advice(&self) -> Option<Advice> { self.advice_within(None) }

    fn advice_within(&self, outer: Option<&Name>) -> Option<Advice> {
        let named = |text: &str| text.parse::<Name>().ok();
        let advised = |advice: fn(Name) -> Advice| outer.cloned().map(advice);
        match self {
            Self::At { subject: Subject::Declared(address), source } if let [Segment::Environment(name)] = address.segments() => source.advice_within(Some(name)),
            Self::At { source, .. } | Self::During { source, .. } | Self::QueryFiles { source, .. } => source.advice_within(outer),
            Self::Shared(source) => source.advice_within(outer),
            Self::Failed(failures) => failures.iter().find_map(|failure| failure.advice_within(outer)),
            Self::Cleanup { failure, cleanup } => failure.advice_within(outer).or_else(|| cleanup.advice_within(outer)),
            Self::PartialPlan(plan) => plan.inventory()?.failures.iter().find_map(|failure| failure.advice_within(Some(&plan.environment))),
            Self::Store(StateFailure::Held { environment, .. }) => named(environment).map(Advice::of::<Inspect>),
            Self::Store(StateFailure::Changed { environment, .. }) => named(environment).map(Advice::of::<releases::Plan>),
            Self::Stale { environment, .. } => Some(Advice::of::<releases::Plan>(environment.clone())),
            Self::Foreign(foreign) if let Some(RestoreError::Changed(environment)) = foreign.downcast_ref() => Some(Advice::of::<Revisions>(environment.clone())),
            Self::Change(ChangeError { fault: Fault::Stale, .. }) => advised(Advice::of::<releases::Plan>),
            Self::Change(ChangeError { fault: Fault::Open, .. }) => advised(Advice::of::<Repair>),
            Self::Change(ChangeError { fault: Fault::Unresolved(_), .. }) | Self::Retirement(RemovalError::Deploying(_)) => advised(Advice::of::<Inspect>),
            Self::Retirement(RemovalError::Stale { selection, .. }) => outer.map(|environment| Advice { selection: Some(selection.clone()), ..Advice::of::<Destroy>(environment.clone()) }),
            Self::Repository(RepositoryError::Missing { .. } | RepositoryError::Damaged { .. } | RepositoryError::Description { .. })
            | Self::Unread(_)
            | Self::NoArchive(_)
            | Self::IncompleteBackup => advised(Advice::of::<BackupList>),
            _ => None,
        }
    }

    pub(crate) fn is_superseded(&self) -> bool {
        let is_ended = |cause: &(dyn Error + 'static)| matches!(cause.downcast_ref(), Some(StateFailure::Ended { .. }));
        self.leaves().any(|leaf| match leaf {
            Self::Store(failure) => is_ended(failure),
            leaf => iter::successors(leaf.source(), |&cause| cause.source()).any(is_ended),
        })
    }

    #[must_use]
    pub fn is_unfinished(&self) -> bool { self.leaves().all(|leaf| matches!(leaf, Self::Change(ChangeError { fault: Fault::Unfinished(_), .. }))) }

    #[must_use]
    pub fn needs_group(&self) -> bool { self.leaves().any(|leaf| matches!(leaf, Self::Regroup)) && !self.leaves().any(|leaf| matches!(leaf, Self::Ended { .. })) }

    #[must_use]
    pub fn class(&self) -> FailureClass {
        match self {
            Self::Failed(errors) => errors.iter().map(Self::class).max().unwrap_or(FailureClass::Unavailable),
            Self::At { source, .. } | Self::During { source, .. } | Self::Cleanup { failure: source, .. } | Self::QueryFiles { source, .. } => source.class(),
            Self::Shared(source) => source.class(),
            Self::Foreign(Foreign { class, .. }) => *class,
            Self::Terminal(TerminalError { source, .. }) => source.into(),
            Self::Change(error) => class::change(&error.fault),
            Self::Store(error) => class::state(error),
            Self::Session { source, .. } => class::lease(source),
            Self::Ssh(error) => class::ssh(error),
            Self::Account(error) => class::account(error),
            Self::Repository(error) => class::repository(error),
            Self::Retirement(error) => class::removal(error),
            Self::Postgres(error) => class::postgres(error),
            Self::Queues { source, .. } => source.into(),
            Self::Ended { .. } => FailureClass::Retry,
            Self::Regroup => FailureClass::Forbidden,
            Self::Unplanned { .. } => FailureClass::Defect,
            Self::IncompleteBackup | Self::PartialPlan(_) | Self::Reported(_) | Self::Unread(_) | Self::Unreleased { .. } | Self::Unresolved(_) => FailureClass::Unavailable,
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

    pub(crate) fn foreign(class: FailureClass, source: impl Error + Send + Sync + 'static) -> Self { Self::Foreign(Foreign { class, source: Box::new(source) }) }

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
        match environment.filter(|name| self.advice() != self.advice_within(Some(name))) {
            Some(name) => self.at(Segment::Environment(name)),
            None => self,
        }
    }

    pub(crate) fn contained<T>(result: Result<T, Self>) -> Result<Result<T, Self>, Self> {
        match result {
            Err(error) if error.leaves().any(|leaf| matches!(leaf, Self::Store(_) | Self::Change(ChangeError { fault: Fault::Unrecorded(_), .. }))) => Err(error),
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
            value => Self::foreign(FailureClass::Refused, value),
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
    ($($source:ty => $class:expr),+ $(,)?) => {
        converted! { $($source => |value| Self::foreign($class(&value), value)),+ }
    };
}

converted! {
    bollard::errors::Error => |value| DockerError::from(value).into(),
    serde_json::Error => |value| Self::foreign(FailureClass::Defect, value).during("write a value as JSON"),
    serde_path_to_error::Error<serde_json::Error> => |value| Self::foreign(FailureClass::Refused, value).during("read the recorded JSON value"),
    DefinitionError => |value| Self::Definition(Box::new(value)),
    DockerError => |value| match value {
        DockerError::Cleanup { failure, cleanup } => Self::from(*failure).cleanup(*cleanup),
        value => Self::foreign(class::docker(&value), value),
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
    ProviderError => |value| AccountError::from(value).into(),
    RepositoryError => |value| match value {
        RepositoryError::Unread(unread) => Self::Unread(unread),
        value => Self::Repository(value),
    },
    SourceError => |value| BuildError::from(value).into(),
}

foreign! {
    io::Error => FailureClass::from,
    Arc<PathError> => |_| FailureClass::Unavailable,
    Arc<RegistryError> => |error: &Arc<RegistryError>| class::registry(error),
    Arc<PostgresError> => |error: &Arc<PostgresError>| class::postgres(error),
    DeviceError => class::device,
    PreparationError => |error: &PreparationError| class::machine(&error.source),
    zirbana_monitoring::InvalidSetting => |_| FailureClass::Refused,
    DeliveryError => class::export,
    BuildError => class::build,
    CheckoutError => CheckoutError::class,
    ReconcileError => class::delivery,
    Invalid<Address> => |_| FailureClass::Refused,
    InvalidHost => |_| FailureClass::Refused,
    LimaError => class::lima,
    MachineError => class::machine,
    ProjectError => |error: &_| match error {
        ProjectError::Inaccessible { source, .. } => source.as_ref().into(),
        ProjectError::Unavailable { .. } => FailureClass::Unavailable,
        _ => FailureClass::Refused,
    },
    RecordError => |_| FailureClass::Refused,
    RegistryError => class::registry,
    RouteError => class::route,
    ServiceError => class::service,
    StoreError => |error: &_| if matches!(error, StoreError::Query(_)) { FailureClass::Refused } else { FailureClass::Unavailable },
    ValkeyError => |error: &_| if let ValkeyError::Snapshot { source } = error { source.into() } else { FailureClass::Unavailable },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn both<A, B>(first: Result<A, DeploymentError>, second: Result<B, DeploymentError>) -> Result<(A, B), DeploymentError> {
    Validated::from(first).map2(Validated::from(second), |first, second| (first, second)).ok().map_err(DeploymentError::from)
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
