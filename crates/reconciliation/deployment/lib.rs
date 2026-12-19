#![feature(default_field_values, deref_patterns, error_reporter, try_blocks, type_changing_struct_update)]

use core::{fmt, iter};
use std::error::Report;
use std::io;
use std::path::PathBuf;

use itertools::Itertools;
use jsonrpsee_types::ErrorObjectOwned;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use sysexits::ExitCode;
use tokio_util::codec::LinesCodecError;
use zirbana_docker::{DockerError, GROUP};
use zirbana_document::{Category, Duration, Generated, Kind, Label, Member, Name, Owner, Refusal, Signal, reserved};
use zirbana_image::ImageError;
use zirbana_plan::PlanError;
use zirbana_shares::SharesError;
use zirbana_state::StateError;
use zirbana_supervisor::SupervisorError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Printed {
    #[display("the document")]
    Document,
    #[display("the metrics")]
    Metrics,
    #[display("the plan")]
    Plan,
    #[display("the lock")]
    Lock,
    #[display("the parts")]
    Parts,
    #[display("the answer to its start")]
    Start,
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Exchange {
    #[display("start")]
    Start,
    #[display("hold of the session label")]
    Hold,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
pub enum Operation {
    #[display("start the session process")]
    Start,
    #[display("print {_0}")]
    Print(Printed),
    #[display("count this computer's processors")]
    Count,
    #[display("run again under group `{}`", GROUP)]
    Regroup,
    #[display("reach the session process at `{}`", _0.display())]
    Connect(PathBuf),
    #[display("relay the command's output to the caller")]
    Output,
    #[display("listen for signals")]
    Signal,
    #[display("open a pseudo-terminal")]
    Terminal,
    #[display("run the command")]
    Run,
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Cancel {
    #[display("passed the backend's `timeout` of {_0}")]
    Timeout(Duration),
    #[display("took `{_0}`")]
    Signal(Signal),
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    #[error("{owner} requests a {category} without a provisioning driver")]
    Unshared { owner: Owner, category: Category },
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error(transparent)]
    Supervisor(#[from] SupervisorError),
    #[error(transparent)]
    Machine(#[from] zirbana_machine::MachineError),
    #[error(transparent)]
    Shares(#[from] SharesError),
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
    #[error("could not {operation}")]
    Io { operation: Operation, source: io::Error },
    #[error(transparent)]
    File(#[from] io::Error),
    #[error("{}", refusals.iter().format("
"))]
    Refused { refusals: NEVec<Refusal>, environment: Option<Name> },
    #[error("the definition holds no environment `{environment}`, where it holds {}",
        iter::chain(reserved(Kind::Environment), held.iter().map(AsRef::<str>::as_ref)).format_with(", ", |name, out| out(&format_args!("`{name}`"))))]
    Absent { environment: Name, held: Vec<Name> },
    #[error("cannot resolve a deployment machine for `{environment}`")]
    Unplaced { environment: Name },
    #[error("cannot select `{name}`: {reason}")]
    Destination { name: String, reason: String },
    #[error("Docker is unavailable for project `{backend}`")]
    NoDocker { backend: Name },
    #[error(transparent)]
    Metrics(#[from] zirbana_metrics::MetricsError),
    #[error("one or more machines or containers could not be sampled")]
    PartialMetrics,
    #[error("the plan contains unresolved observations or unsatisfied placement constraints")]
    PartialPlan,
    #[error("could not read the session process's answer to its {exchange}")]
    Decode { exchange: Exchange, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Driver(NEVec<DriverError>),
    #[error("could not write a value as JSON")]
    Encode(#[from] serde_json::Error),
    #[error("app `{app}` {reason}")]
    AppOption { app: Name, reason: String },
    #[error("{target}: {reason}")]
    Unsupported { target: Name, reason: String },
    #[error("{}", .0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Applications(NEVec<ApplicationFailure>),
    #[error("{}", _0.iter().format_with("\n", |(machine, error), line| line(&format_args!("machine {machine}: {}", Report::new(error)))))]
    Machines(NEVec<(Name, Self)>),
    #[error("could not write the file app `{app}` reads its resources through")]
    Resources { app: Name, source: zirbana_codegen::CodegenError },
    #[error("could not place the module app `{app}` reads its resources through")]
    Module { app: Name, source: Unrooted },
    #[error("the session process sent a line past the limit or none")]
    Line(#[from] LinesCodecError),
    #[error("the session process refused its {exchange}: {}", answer.message())]
    Unserved { exchange: Exchange, answer: ErrorObjectOwned },
    #[error("the session process answered with no hold of `{label}`")]
    Unheld { label: Label },
    #[error("the session process closed its {exchange}")]
    Closed { exchange: Exchange },
    #[error(transparent)]
    Store(#[from] StateError),
    #[error(transparent)]
    Ssh(#[from] zirbana_ssh::SshError),
    #[error(transparent)]
    Vendors(#[from] zirbana_vendors::VendorsError),
    #[error("backend `{backend}` has no remote state bucket")]
    FileState { backend: Name },
    #[error("this engine makes no fixture of a {category} yet")]
    Unfixed { category: Category },
    #[error(fmt = stranger)]
    Stranger { app: Name, held: Option<NEVec<Name>> },
    #[error("{}", _0.iter().format("\n"))]
    Unset(NEVec<Refusal>),
    #[error("the catalog holds no form of member `{member}` on a machine for a {category}")]
    Formless { category: Category, member: Member },
    #[error("the store's record of `{instance}` holds no {}, which its form draws", secrets.iter().format(", "))]
    Undrawn { instance: Name, secrets: NEVec<Generated> },
    #[error("no running container of `{instance}` holds its {secret}")]
    Unexposed { instance: Name, secret: Generated },
    #[error("`{command}` {cancel}, so it stopped waiting on each call it held and started no other")]
    Ended { command: &'static str, cancel: Cancel },
}

impl From<DriverError> for DeploymentError {
    fn from(value: DriverError) -> Self { Self::Driver(NEVec::new(value)) }
}

impl From<PlanError> for DeploymentError {
    fn from(value: PlanError) -> Self { DriverError::from(value).into() }
}

impl From<DockerError> for DeploymentError {
    fn from(value: DockerError) -> Self { DriverError::from(value).into() }
}

impl From<ImageError> for DeploymentError {
    fn from(value: ImageError) -> Self { DriverError::from(value).into() }
}

impl From<SupervisorError> for DeploymentError {
    fn from(value: SupervisorError) -> Self { DriverError::from(value).into() }
}

impl From<SharesError> for DeploymentError {
    fn from(value: SharesError) -> Self { DriverError::from(value).into() }
}

impl<E> From<NEVec<E>> for DeploymentError
where DriverError: From<E>
{
    fn from(value: NEVec<E>) -> Self { Self::Driver(value.into_nonempty_iter().map(DriverError::from).collect()) }
}

impl From<DeploymentError> for ExitCode {
    fn from(value: DeploymentError) -> Self {
        let driver = |error: &DriverError| match error {
            DriverError::Unshared { .. } => Self::Unavailable,
            DriverError::Plan(_) => Self::DataErr,
            DriverError::Docker(source) => source.into(),
            DriverError::Image(source) => source.into(),
            DriverError::Supervisor(source) => source.into(),
            DriverError::Machine(error) => match error {
                zirbana_machine::MachineError::Uid { .. } => Self::Protocol,
                zirbana_machine::MachineError::Docker(docker) => docker.into(),
                zirbana_machine::MachineError::Ssh(ssh) => ssh.into(),
            },
            DriverError::Shares(source) => source.into(),
            DriverError::Io(source) => source.kind().into(),
        };
        match value {
            DeploymentError::Io {
                operation: Operation::Print(_) | Operation::Regroup | Operation::Connect(_) | Operation::Output | Operation::Signal | Operation::Terminal | Operation::Run,
                source,
            }
            | DeploymentError::File(source) => source.into(),
            DeploymentError::Io { operation: Operation::Start, source: _ }
            | DeploymentError::NoDocker { backend: _ }
            | DeploymentError::Metrics(_)
            | DeploymentError::PartialMetrics
            | DeploymentError::PartialPlan
            | DeploymentError::Unplaced { environment: _ }
            | DeploymentError::Unfixed { category: _ }
            | DeploymentError::Applications(_)
            | DeploymentError::Formless { category: _, member: _ } => Self::Unavailable,
            DeploymentError::Io { operation: Operation::Count, source: _ } => Self::OsErr,
            DeploymentError::Resources { app: _, source } => source.into(),
            DeploymentError::Encode(_) | DeploymentError::Undrawn { instance: _, secrets: _ } => Self::Software,
            DeploymentError::Destination { .. } | DeploymentError::Absent { environment: _, held: _ } | DeploymentError::Stranger { app: _, held: _ } | DeploymentError::FileState { backend: _ } =>
                Self::Usage,
            DeploymentError::Unset(_) => Self::Config,
            DeploymentError::AppOption { .. }
            | DeploymentError::Unsupported { .. }
            | DeploymentError::Refused { refusals: _, environment: _ }
            | DeploymentError::Unexposed { instance: _, secret: _ } => Self::DataErr,
            DeploymentError::Decode { exchange: _, source: _ }
            | DeploymentError::Line(_)
            | DeploymentError::Unserved { exchange: _, answer: _ }
            | DeploymentError::Unheld { label: _ }
            | DeploymentError::Closed { exchange: _ } => Self::Protocol,
            DeploymentError::Driver(errors) => driver(errors.first()),
            DeploymentError::Machines(errors) => {
                let ((_, first), _) = errors.into_nonempty_iter().next();
                Self::from(first)
            }
            DeploymentError::Vendors(source) => Self::from(&source),
            DeploymentError::Store(error) => Self::from(&error),
            DeploymentError::Ssh(error) => Self::from(&error),

            DeploymentError::Ended { command: _, cancel: _ } => Self::TempFail,
            DeploymentError::Module { app: _, source } => match source {
                Unrooted::Metadata { manifest: _, source: cargo_metadata::Error::Io(source) } | Unrooted::File(source) => source.into(),
                Unrooted::Metadata { manifest: _, source: cargo_metadata::Error::CargoMetadata { stderr: _ } }
                | Unrooted::Unpackaged { manifest: _ }
                | Unrooted::Backend { holder: _ }
                | Unrooted::Rootless
                | Unrooted::Binless { bin: _ } => Self::DataErr,
                Unrooted::Metadata { manifest: _, source: cargo_metadata::Error::Utf8(_) | cargo_metadata::Error::ErrUtf8(_) | cargo_metadata::Error::Json(_) | cargo_metadata::Error::NoJson } =>
                    Self::Protocol,
            },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::ref_option, reason = "`thiserror` hands each field of a variant to its `fmt` function by reference")]
fn stranger(app: &Name, held: &Option<NEVec<Name>>, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    match held {
        Some(names) => write!(out, "the definition holds no app `{app}`, where it holds {}", names.iter().format_with(", ", |name, to| to(&format_args!("`{name}`")))),
        None => write!(out, "the definition holds no app, so none named `{app}`"),
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod access;
mod app_file;
mod application;
mod apply;
mod exec;
mod fixture;
mod host;
mod housekeeping;
mod inventory;
mod metrics;
mod plan;
mod remote;
mod report;
mod services;
mod session;
mod shares;
mod structure;
mod unlock;
mod up;
mod walk;
mod work;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use access::{connect, logs};
pub use app_file::cargo::{Holder, Unrooted};
pub use app_file::generate;
pub use application::{ApplicationFailure, public_configuration};
pub use apply::apply;
pub use exec::{exec, local_telemetry};
pub use fixture::{FixtureLease, release_fixture, start_fixture};
pub use host::{Host, Run, STARTED, locked, printed, processors, tried, unread};
pub use housekeeping::sweep;
pub use inventory::{Demand, Inventory, Machine};
pub use metrics::metrics;
pub use plan::{Target, plan};
pub use report::{Local, Plan};
pub use session::{VERSION, codec, held};
pub use shares::{apply_shares, plan_shares};
pub use unlock::unlock;
pub use up::up;
pub use walk::{Drivers, applied, carried, guested};
pub use work::move_work;
