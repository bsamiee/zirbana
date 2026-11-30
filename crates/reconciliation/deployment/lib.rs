#![feature(deref_patterns, error_reporter, try_blocks)]

use core::{fmt, iter};
use std::error::Report;
use std::io;
use std::path::PathBuf;

use itertools::Itertools as _;
use jsonrpsee_types::ErrorObjectOwned;
use nonempty_collections::{IntoNonEmptyIterator as _, NEVec, NonEmptyIterator as _};
use sysexits::ExitCode;
use tokio_util::codec::LinesCodecError;
use zirbana_docker::{DockerError, GROUP};
use zirbana_document::{Category, Duration, Form, Generated, Kind, Label, Member, Name, Owner, Refusal, Signal, cloudflare, doppler, reserved};
use zirbana_image::ImageError;
use zirbana_planner::PlannerError;
use zirbana_shares::SharesError;
use zirbana_state::StateError;
use zirbana_supervisor::SupervisorError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Unbucketed {
    Tokenless,
    Filed,
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Printed {
    #[display("the document")]
    Document,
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

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Program {
    #[display("a runtime")]
    Runtime,
    #[display("the session process")]
    Session,
}

#[derive(Debug, derive_more::Display)]
pub enum Operation {
    #[display("start {_0}")]
    Start(Program),
    #[display("print {_0}")]
    Print(Printed),
    #[display("count this computer's processors")]
    Count,
    #[display("lock `{}`", _0.display())]
    Lock(PathBuf),
    #[display("run again under group `{}`", GROUP)]
    Regroup,
    #[display("start a session of its own")]
    Detach,
    #[display("raise its limit of open files")]
    Files,
    #[display("listen on `{}`", _0.display())]
    Listen(PathBuf),
    #[display("accept a connection")]
    Accept,
    #[display("reach the session process at `{}`", _0.display())]
    Connect(PathBuf),
    #[display("relay between the caller and the session process")]
    Relay,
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

#[derive(Debug, derive_more::Display)]
pub enum Fact {
    #[display("this computer's memory")]
    Memory,
    #[display("the process table for process {_0}, its parent, and its start")]
    Process(u32),
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error(transparent)]
    Supervisor(#[from] SupervisorError),
    #[error(transparent)]
    Shares(#[from] SharesError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Plan(Box<PlannerError>),
}

impl From<bollard::errors::Error> for DriverError {
    fn from(value: bollard::errors::Error) -> Self { Self::Docker(value.into()) }
}

impl From<PlannerError> for DriverError {
    fn from(value: PlannerError) -> Self { Self::Plan(Box::new(value)) }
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
    #[error("`apply` of `{environment}` needs the driver of its machines, which this engine does not hold yet: `plan {environment}` prints where each thing runs")]
    Unplaced { environment: Name },
    #[error("could not read {fact}")]
    System { fact: Fact, source: Option<sysinfo::Error> },
    #[error("could not read the session process's answer to its {exchange}")]
    Decode { exchange: Exchange, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Plan(NEVec<PlannerError>),
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Driver(NEVec<DriverError>),
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Shares(NEVec<SharesError>),
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Docker(NEVec<DockerError>),
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Image(NEVec<ImageError>),
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Supervisor(NEVec<SupervisorError>),
    #[error("could not write a value as JSON")]
    Encode(#[from] serde_json::Error),
    #[error("could not place the file app `{app}` reads its resources through")]
    Placed { app: Name, source: zirbana_codegen::CodegenError },
    #[error("could not write the file app `{app}` reads its resources through")]
    Resources { app: Name, source: zirbana_codegen::CodegenError },
    #[error("could not place the module app `{app}` reads its resources through")]
    Module { app: Name, source: Unrooted },
    #[error("another session process holds `{}`", lock.display())]
    Locked { lock: PathBuf },
    #[error("the session process sent a line past the limit or none")]
    Line(#[from] LinesCodecError),
    #[error("the session process refused its {exchange}: {}", answer.message())]
    Unserved { exchange: Exchange, answer: ErrorObjectOwned },
    #[error("the session process answered with no hold of `{label}`")]
    Unheld { label: Label },
    #[error("the session process closed its {exchange}")]
    Closed { exchange: Exchange },
    #[error(fmt = stored)]
    Store(StateError),
    #[error(transparent)]
    Vendors(#[from] zirbana_vendors::VendorsError),
    #[error(fmt = bucket)]
    Bucket { backend: Name, fault: Unbucketed },
    #[error("`{}` is unset, where it reads the config `{config}` of Doppler project `{project}`", doppler::TOKEN)]
    Secretless { project: Name, config: Name },
    #[error("this engine makes no fixture of a {category} yet")]
    Unfixed { category: Category },
    #[error("`{owner}` requests a {category}, whose share this engine does not make yet")]
    Unshared { owner: Owner, category: Category },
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

impl From<PlannerError> for DeploymentError {
    fn from(value: PlannerError) -> Self { Self::Plan(NEVec::new(value)) }
}

impl From<NEVec<PlannerError>> for DeploymentError {
    fn from(value: NEVec<PlannerError>) -> Self { Self::Plan(value) }
}

impl From<zirbana_plan::PlanError> for DeploymentError {
    fn from(value: zirbana_plan::PlanError) -> Self { Self::Plan(NEVec::new(PlannerError::Plan(value))) }
}

impl From<NEVec<zirbana_plan::PlanError>> for DeploymentError {
    fn from(value: NEVec<zirbana_plan::PlanError>) -> Self { Self::Plan(value.into_nonempty_iter().map(PlannerError::Plan).collect()) }
}

impl From<StateError> for DeploymentError {
    fn from(value: StateError) -> Self { Self::Store(value) }
}

impl From<DriverError> for DeploymentError {
    fn from(value: DriverError) -> Self { Self::Driver(value.into()) }
}

impl From<NEVec<DriverError>> for DeploymentError {
    fn from(value: NEVec<DriverError>) -> Self { Self::Driver(value) }
}

impl From<DockerError> for DeploymentError {
    fn from(value: DockerError) -> Self { Self::Docker(value.into()) }
}

impl From<NEVec<DockerError>> for DeploymentError {
    fn from(value: NEVec<DockerError>) -> Self { Self::Docker(value) }
}

impl From<ImageError> for DeploymentError {
    fn from(value: ImageError) -> Self { Self::Image(value.into()) }
}

impl From<NEVec<ImageError>> for DeploymentError {
    fn from(value: NEVec<ImageError>) -> Self { Self::Image(value) }
}

impl From<SupervisorError> for DeploymentError {
    fn from(value: SupervisorError) -> Self { Self::Supervisor(value.into()) }
}

impl From<NEVec<SupervisorError>> for DeploymentError {
    fn from(value: NEVec<SupervisorError>) -> Self { Self::Supervisor(value) }
}

impl From<SharesError> for DeploymentError {
    fn from(value: SharesError) -> Self { Self::Shares(value.into()) }
}

impl From<NEVec<SharesError>> for DeploymentError {
    fn from(value: NEVec<SharesError>) -> Self { Self::Shares(value) }
}

impl From<DeploymentError> for ExitCode {
    fn from(value: DeploymentError) -> Self {
        let plan = |error: &PlannerError| match error {
            PlannerError::Shares(source) => source.into(),
            PlannerError::Plan(
                zirbana_plan::PlanError::Refused(_)
                | zirbana_plan::PlanError::Unported { ports: _ }
                | zirbana_plan::PlanError::Unrecorded { instance: _ }
                | zirbana_plan::PlanError::Unlogged { instance: _, spelling: _ }
                | zirbana_plan::PlanError::Unvalued { instance: _, category: _ }
                | zirbana_plan::PlanError::Unhomed { queue: _ },
            ) => Self::DataErr,
        };
        let driver = |error: &DriverError| match error {
            DriverError::Plan(source) => plan(source),
            DriverError::Docker(source) => source.into(),
            DriverError::Image(source) => source.into(),
            DriverError::Supervisor(source) => source.into(),
            DriverError::Shares(source) => source.into(),
            DriverError::Io(source) => source.kind().into(),
        };
        match value {
            DeploymentError::Io {
                operation:
                    Operation::Print(_)
                    | Operation::Lock(_)
                    | Operation::Regroup
                    | Operation::Detach
                    | Operation::Files
                    | Operation::Listen(_)
                    | Operation::Accept
                    | Operation::Connect(_)
                    | Operation::Relay
                    | Operation::Output
                    | Operation::Signal
                    | Operation::Terminal
                    | Operation::Run,
                source,
            }
            | DeploymentError::File(source) => source.into(),
            DeploymentError::Io { operation: Operation::Start(_), source: _ }
            | DeploymentError::Unplaced { environment: _ }
            | DeploymentError::Unshared { owner: _, category: _ }
            | DeploymentError::Unfixed { category: _ }
            | DeploymentError::Formless { category: _, member: _ } => Self::Unavailable,
            DeploymentError::Io { operation: Operation::Count, source: _ } | DeploymentError::System { fact: _, source: _ } => Self::OsErr,
            DeploymentError::Placed { app: _, source } | DeploymentError::Resources { app: _, source } => source.into(),
            DeploymentError::Encode(_) | DeploymentError::Undrawn { instance: _, secrets: _ } => Self::Software,
            DeploymentError::Absent { environment: _, held: _ } | DeploymentError::Stranger { app: _, held: _ } | DeploymentError::Bucket { backend: _, fault: Unbucketed::Filed } => Self::Usage,
            DeploymentError::Unset(_) | DeploymentError::Bucket { backend: _, fault: Unbucketed::Tokenless } | DeploymentError::Secretless { project: _, config: _ } => Self::Config,
            DeploymentError::Refused { refusals: _, environment: _ } | DeploymentError::Unexposed { instance: _, secret: _ } => Self::DataErr,
            DeploymentError::Decode { exchange: _, source: _ }
            | DeploymentError::Line(_)
            | DeploymentError::Unserved { exchange: _, answer: _ }
            | DeploymentError::Unheld { label: _ }
            | DeploymentError::Closed { exchange: _ } => Self::Protocol,
            DeploymentError::Driver(errors) => driver(errors.first()),
            DeploymentError::Docker(errors) => errors.first().into(),
            DeploymentError::Image(errors) => errors.first().into(),
            DeploymentError::Supervisor(errors) => errors.first().into(),
            DeploymentError::Shares(errors) => errors.first().into(),
            DeploymentError::Vendors(source) => Self::from(&source),
            DeploymentError::Plan(errors) => plan(errors.first()),
            DeploymentError::Store(error) => Self::from(&error),
            DeploymentError::Locked { lock: _ } | DeploymentError::Ended { command: _, cancel: _ } => Self::TempFail,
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

#[expect(clippy::trivially_copy_pass_by_ref, reason = "`thiserror` hands each field of a variant to its `fmt` function by reference")]
fn bucket(backend: &Name, fault: &Unbucketed, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    match fault {
        Unbucketed::Tokenless => write!(out, "`{}` is unset, where it reaches `{}`, the bucket of the backend's stored state", cloudflare::TOKEN, zirbana_state::bucket(backend)),
        Unbucketed::Filed => write!(
            out,
            "backend `{backend}` keeps its stored state in files under this home, which hold no lock of a unit, since a bucket holds it only where \
             `forms` hold `{}` and an environment holds machines",
            Form::CloudflareR2
        ),
    }
}

fn stored(error: &StateError, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{}", Report::new(error)) }

#[expect(clippy::ref_option, reason = "`thiserror` hands each field of a variant to its `fmt` function by reference")]
fn stranger(app: &Name, held: &Option<NEVec<Name>>, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    match held {
        Some(names) => write!(out, "the definition holds no app `{app}`, where it holds {}", names.iter().format_with(", ", |name, to| to(&format_args!("`{name}`")))),
        None => write!(out, "the definition holds no app, so none named `{app}`"),
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod app_file;
mod apply;
mod bootstrap;
mod exec;
mod fixture;
mod host;
mod housekeeping;
mod plan;
mod report;
mod session;
mod shares;
mod unlock;
mod up;
mod walk;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use app_file::cargo::{Holder, Unrooted};
pub use app_file::{IGNORE_FILE, IGNORE_TEXT, kept};
pub use apply::apply;
pub use exec::exec;
pub use fixture::{FixtureLease, release_fixture, start_fixture};
pub use host::{Host, Run, STARTED, locked, printed, processors, tried, unread};
pub use housekeeping::sweep;
pub use plan::{Target, plan};
pub use report::{Local, Plan};
pub use session::{VERSION, codec, held};
pub use shares::{apply_shares, plan_shares};
pub use unlock::unlock;
pub use up::up;
pub use walk::{Drivers, applied, carried, guested};
