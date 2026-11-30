use core::num::NonZero;
use core::{fmt, iter};
use std::error::Report;
use std::io;
use std::path::PathBuf;
use std::process::ExitStatusError;

use itertools::Itertools as _;
use jsonrpsee_types::ErrorObjectOwned;
use nonempty_collections::{IntoNonEmptyIterator as _, NEVec, NonEmptyIterator as _};
use sysexits::ExitCode;
use tokio_util::codec::LinesCodecError;
use tracing_subscriber::filter::ParseError;
use zirbana_docker::{DockerError, GROUP};
use zirbana_document::{Category, Duration, Form, Generated, Kind, Label, Member, Name, Owner, Refusal, Signal, cloudflare, doppler, reserved};
use zirbana_drivers::{Call, DriverError};
use zirbana_image::ImageError;
use zirbana_planner::PlannerError;
use zirbana_shares::SharesError;
use zirbana_state::StateError;

use crate::commands::emit::{Language, Output};
use crate::resources::cargo::Unrooted;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Unbucketed {
    Tokenless,
    Filed,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Found {
    Neither,
    Both,
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub(crate) enum Printed {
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
pub(crate) enum Exchange {
    #[display("start")]
    Start,
    #[display("hold of the session label")]
    Hold,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub(crate) enum Program {
    #[display("a runtime")]
    Runtime,
    #[display("the session process")]
    Session,
    #[display("{}", _0.program())]
    Definition(Language),
}

#[derive(Debug, derive_more::Display)]
pub(crate) enum Operation {
    #[display("read the definition")]
    Read,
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
pub(crate) enum Cancel {
    #[display("passed the backend's `timeout` of {_0}")]
    Timeout(Duration),
    #[display("took `{_0}`")]
    Signal(Signal),
}

#[derive(Debug, derive_more::Display)]
pub(crate) enum Fact {
    #[display("this computer's memory")]
    Memory,
    #[display("the process table for process {_0}, its parent, and its start")]
    Process(u32),
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub(crate) enum EngineError {
    #[error("could not {operation}")]
    Io { operation: Operation, source: io::Error },
    #[error(transparent)]
    File(#[from] io::Error),
    #[error("`ZIRBANA_LOG` holds no filter of events")]
    Log(#[from] ParseError),
    #[error(fmt = definitions)]
    Definitions { found: Found },
    #[error("definition `{}` failed", language.file())]
    Failed { language: Language, source: ExitStatusError },
    #[error("definition `{}` ended before {output} was written", language.file())]
    Unwritten { language: Language, output: Output },
    #[error("definition `{}` wrote a map of its records' sites this engine cannot read", language.file())]
    Unmapped { language: Language, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{}", fmt::from_fn(|out| site(written, out)))]
    Shaped { source: serde_path_to_error::Error<serde_json::Error>, written: Option<(PathBuf, NonZero<u32>)> },
    #[error("{}: {}", fmt::from_fn(|out| site(written, out)), refusals.iter().format("\n"))]
    Refused { refusals: NEVec<Refusal>, written: Option<(PathBuf, NonZero<u32>)> },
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

impl From<PlannerError> for EngineError {
    fn from(value: PlannerError) -> Self { Self::Plan(NEVec::new(value)) }
}

impl From<NEVec<PlannerError>> for EngineError {
    fn from(value: NEVec<PlannerError>) -> Self { Self::Plan(value) }
}

impl From<zirbana_plan::PlanError> for EngineError {
    fn from(value: zirbana_plan::PlanError) -> Self { Self::Plan(NEVec::new(PlannerError::Plan(value))) }
}

impl From<NEVec<zirbana_plan::PlanError>> for EngineError {
    fn from(value: NEVec<zirbana_plan::PlanError>) -> Self { Self::Plan(value.into_nonempty_iter().map(PlannerError::Plan).collect()) }
}

impl From<StateError> for EngineError {
    fn from(value: StateError) -> Self { Self::Store(value) }
}

impl From<DriverError> for EngineError {
    fn from(value: DriverError) -> Self { Self::Driver(value.into()) }
}

impl From<NEVec<DriverError>> for EngineError {
    fn from(value: NEVec<DriverError>) -> Self { Self::Driver(value) }
}

impl From<DockerError> for EngineError {
    fn from(value: DockerError) -> Self { Self::Docker(value.into()) }
}

impl From<NEVec<DockerError>> for EngineError {
    fn from(value: NEVec<DockerError>) -> Self { Self::Docker(value) }
}

impl From<ImageError> for EngineError {
    fn from(value: ImageError) -> Self { Self::Image(value.into()) }
}

impl From<NEVec<ImageError>> for EngineError {
    fn from(value: NEVec<ImageError>) -> Self { Self::Image(value) }
}

impl From<SharesError> for EngineError {
    fn from(value: SharesError) -> Self { Self::Shares(value.into()) }
}

impl From<NEVec<SharesError>> for EngineError {
    fn from(value: NEVec<SharesError>) -> Self { Self::Shares(value) }
}

impl From<EngineError> for ExitCode {
    fn from(value: EngineError) -> Self {
        let plan = |error: &PlannerError| match error {
            PlannerError::Status { supervisor: _, label: _, exit: _, output: _ } => Self::Protocol,
            PlannerError::Shares(source) => source.into(),
            PlannerError::Plan(
                zirbana_plan::PlanError::Refused(_)
                | zirbana_plan::PlanError::Unported { ports: _ }
                | zirbana_plan::PlanError::Unrecorded { instance: _ }
                | zirbana_plan::PlanError::Unlogged { instance: _, spelling: _ }
                | zirbana_plan::PlanError::Unvalued { instance: _, category: _ }
                | zirbana_plan::PlanError::Unhomed { queue: _ },
            )
            | PlannerError::Path { path: _ }
            | PlannerError::Broken { value: _ } => Self::DataErr,
        };
        let driver = |error: &DriverError| match error {
            DriverError::Modified { file: _, source: _ } | DriverError::Git(_) | DriverError::Request { call: Call::Probe { port: _ }, source: _ } => Self::DataErr,
            DriverError::Missed { name: _, within: _, source: _ }
            | DriverError::Exited { at: _, command: _, status: _, said: _ }
            | DriverError::Signalled { at: _, command: _, signal: _ }
            | DriverError::Answered { call: _, status: _, body: _ }
            | DriverError::Stalled { call: _, within: _ } => Self::Unavailable,
            DriverError::Undecoded { call: _, source: _ } | DriverError::Undigested { at: _, command: _, source: _ } => Self::Protocol,
            DriverError::Path(_) => Self::Config,
            DriverError::Request { call: Call::Command { command: _ } | Call::Stop { job: _ }, source: _ } => Self::Software,
            DriverError::Connect { call: _, source } | DriverError::Unrun { command: _, source } | DriverError::Io(source) => source.kind().into(),
            DriverError::Plan(source) => plan(source),
            DriverError::Docker(source) => source.into(),
            DriverError::Image(source) => source.into(),
            DriverError::Ssh(source) => source.into(),
            DriverError::Shares(source) => source.into(),
        };
        match value {
            EngineError::Io {
                operation:
                    Operation::Read
                    | Operation::Print(_)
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
            | EngineError::File(source) => source.into(),
            EngineError::Io { operation: Operation::Start(_), source: _ }
            | EngineError::Unplaced { environment: _ }
            | EngineError::Unshared { owner: _, category: _ }
            | EngineError::Unfixed { category: _ }
            | EngineError::Formless { category: _, member: _ } => Self::Unavailable,
            EngineError::Io { operation: Operation::Count, source: _ } | EngineError::System { fact: _, source: _ } => Self::OsErr,
            EngineError::Placed { app: _, source } | EngineError::Resources { app: _, source } => source.into(),
            EngineError::Encode(_) | EngineError::Undrawn { instance: _, secrets: _ } => Self::Software,
            EngineError::Log(_) | EngineError::Absent { environment: _, held: _ } | EngineError::Stranger { app: _, held: _ } | EngineError::Bucket { backend: _, fault: Unbucketed::Filed } =>
                Self::Usage,
            EngineError::Definitions { found: Found::Neither } => Self::NoInput,
            EngineError::Definitions { found: Found::Both }
            | EngineError::Failed { language: _, source: _ }
            | EngineError::Unwritten { language: _, output: _ }
            | EngineError::Unmapped { language: _, source: _ }
            | EngineError::Unset(_)
            | EngineError::Bucket { backend: _, fault: Unbucketed::Tokenless }
            | EngineError::Secretless { project: _, config: _ } => Self::Config,
            EngineError::Shaped { source: _, written: _ } | EngineError::Refused { refusals: _, written: _ } | EngineError::Unexposed { instance: _, secret: _ } => Self::DataErr,
            EngineError::Decode { exchange: _, source: _ }
            | EngineError::Line(_)
            | EngineError::Unserved { exchange: _, answer: _ }
            | EngineError::Unheld { label: _ }
            | EngineError::Closed { exchange: _ } => Self::Protocol,
            EngineError::Driver(errors) => driver(errors.first()),
            EngineError::Docker(errors) => errors.first().into(),
            EngineError::Image(errors) => errors.first().into(),
            EngineError::Shares(errors) => errors.first().into(),
            EngineError::Vendors(source) => Self::from(&source),
            EngineError::Plan(errors) => plan(errors.first()),
            EngineError::Store(error) => Self::from(&error),
            EngineError::Locked { lock: _ } | EngineError::Ended { command: _, cancel: _ } => Self::TempFail,
            EngineError::Module { app: _, source } => match source {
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

#[expect(clippy::trivially_copy_pass_by_ref, reason = "`thiserror` hands each field of a variant to its `fmt` function by reference")]
fn definitions(found: &Found, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    let (typescript, python) = (Language::TypeScript.file(), Language::Python.file());
    match found {
        Found::Neither => write!(out, "this directory holds no definition, `{typescript}` or `{python}`"),
        Found::Both => write!(out, "this directory holds both `{typescript}` and `{python}`, where a definition is one file"),
    }
}

#[expect(clippy::ref_option, reason = "`thiserror` hands each field of a variant to its `fmt` function by reference")]
fn site(written: &Option<(PathBuf, NonZero<u32>)>, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    match written {
        Some((file, line)) => write!(out, "the definition printed a document this engine refuses, written at {}:{line}", file.display()),
        None => out.write_str("the definition printed a document this engine refuses"),
    }
}

fn stored(error: &StateError, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(out, "{}", Report::new(error))?;
    if let StateError::Held { backend: _, unit, holder: _ } = error {
        return write!(out, "\nnext: {} unlock {unit}", env!("CARGO_BIN_NAME"));
    }
    Ok(())
}

#[expect(clippy::ref_option, reason = "`thiserror` hands each field of a variant to its `fmt` function by reference")]
fn stranger(app: &Name, held: &Option<NEVec<Name>>, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    match held {
        Some(names) => write!(out, "the definition holds no app `{app}`, where it holds {}", names.iter().format_with(", ", |name, to| to(&format_args!("`{name}`")))),
        None => write!(out, "the definition holds no app, so none named `{app}`"),
    }
}
