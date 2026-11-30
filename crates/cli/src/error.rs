use core::num::NonZero;
use core::{fmt, iter};
use std::error::Report;
use std::io;
use std::path::PathBuf;
use std::process::ExitStatusError;

use http::StatusCode;
use itertools::Itertools as _;
use jsonrpsee_types::ErrorObjectOwned;
use nonempty_collections::{IntoNonEmptyIterator as _, NEVec, NonEmptyIterator as _};
use sysexits::ExitCode;
use tokio_util::codec::LinesCodecError;
use tracing_subscriber::filter::ParseError;
use zirbana_document::{Category, Form, Generated, Kind, Label, Member, Name, Owner, Refusal, cloudflare, doppler, reserved};
use zirbana_drivers::{At, Call, DriverError};
use zirbana_planner::PlannerError;
use zirbana_planner::docker::access::GROUP;
use zirbana_store::StoreError;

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
    Store(StoreError),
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

impl From<StoreError> for EngineError {
    fn from(value: StoreError) -> Self { Self::Store(value) }
}

impl From<DriverError> for EngineError {
    fn from(value: DriverError) -> Self { Self::Driver(value.into()) }
}

impl From<NEVec<DriverError>> for EngineError {
    fn from(value: NEVec<DriverError>) -> Self { Self::Driver(value) }
}

impl From<EngineError> for ExitCode {
    fn from(value: EngineError) -> Self {
        let plan = |error: &PlannerError| match error {
            PlannerError::Home { home: _, bytes: _, longest: _ } | PlannerError::Untunnelled | PlannerError::Bridgeless => Self::Config,
            PlannerError::Listed(_)
            | PlannerError::Status { supervisor: _, label: _, exit: _, output: _ }
            | PlannerError::Platformless
            | PlannerError::Gateway(_)
            | PlannerError::Undigested { image: _, found: _, source: _ } => Self::Protocol,
            PlannerError::Unlisted { user: _ } | PlannerError::Grouped => Self::NoPerm,
            PlannerError::Group(_) => Self::OsFile,
            PlannerError::Nul(_) | PlannerError::Hash(_) | PlannerError::Toml(_) => Self::Software,
            PlannerError::Held(_) => Self::CantCreat,
            PlannerError::Unbuilt { platform: _ } => Self::Unavailable,
            PlannerError::Plan(zirbana_plan::PlanError::Refused(_))
            | PlannerError::Unsigned { pulls: _, source: _ }
            | PlannerError::Plan(zirbana_plan::PlanError::Unported { ports: _ })
            | PlannerError::Plan(zirbana_plan::PlanError::Unrecorded { instance: _ })
            | PlannerError::Plan(zirbana_plan::PlanError::Unlogged { instance: _, spelling: _ })
            | PlannerError::Plan(zirbana_plan::PlanError::Unvalued { instance: _, category: _ })
            | PlannerError::Plan(zirbana_plan::PlanError::Unhomed { queue: _ })
            | PlannerError::Time(_)
            | PlannerError::Instant(_)
            | PlannerError::Path { path: _ }
            | PlannerError::Broken { value: _ } => Self::DataErr,
        };
        let driver = |error: &DriverError| match error {
            DriverError::Answered { call: Call::Doppler { project: _, config: _ } | Call::Manifest { reference: _ }, status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, body: _ }
            | DriverError::HostKey { host: _, kept: _, presented: _ }
            | DriverError::Login { host: _, user: _ } => Self::NoPerm,
            DriverError::Answered { call: Call::Doppler { project: _, config: _ } | Call::Manifest { reference: _ }, status: StatusCode::NOT_FOUND, body: _ }
            | DriverError::Request { call: Call::Probe { port: _ }, source: _ }
            | DriverError::Exited { at: At::Container(_), command: _, status: _, said: _ }
            | DriverError::Unreproduced { built: _, pinned: _ }
            | DriverError::Unsolved { name: _, source: _ }
            | DriverError::Unkept { instance: _, word: _ }
            | DriverError::Keyless { instance: _, share: _, word: _ }
            | DriverError::Version { database: _, installed: _ }
            | DriverError::Bucket { share: _, source: _ }
            | DriverError::Unsnapped { refused: _ }
            | DriverError::Git(_)
            | DriverError::Dated { commit: _, source: _ }
            | DriverError::Unread { file: _, source: _ }
            | DriverError::Text { file: _, source: _ }
            | DriverError::Folder { folder: _, source: _ }
            | DriverError::Modified { file: _, source: _ } => Self::DataErr,
            DriverError::Docker(_)
            | DriverError::Outdated { source: _ }
            | DriverError::Registry { image: _, source: _ }
            | DriverError::Stopped { socket: _ }
            | DriverError::Unready { name: _, reason: _ }
            | DriverError::Missed { name: _, within: _, source: _ }
            | DriverError::Exited { at: At::Here | At::Host(_), command: _, status: _, said: _ }
            | DriverError::Signalled { at: _, command: _, signal: _ }
            | DriverError::Forward { host: _, port: _, reason: _ }
            | DriverError::Unended { host: _, command: _, reason: _ }
            | DriverError::Ssh(_)
            | DriverError::Channel { call: _, source: _ }
            | DriverError::Sent { call: _, source: _ }
            | DriverError::Exchange { call: _, source: _ }
            | DriverError::Answered {
                call:
                    Call::Fetch { url: _ }
                    | Call::Doppler { project: _, config: _ }
                    | Call::Seaweedfs { action: _, share: _ }
                    | Call::Registry { path: _ }
                    | Call::Manifest { reference: _ }
                    | Call::Probe { port: _ }
                    | Call::Solve { name: _ }
                    | Call::Postgres { role: _, database: _ }
                    | Call::Valkey { user: _, command: _ }
                    | Call::Evaluation { image: _ }
                    | Call::Command { command: _ }
                    | Call::Ssh { host: _ }
                    | Call::Stop { job: _ },
                status: _,
                body: _,
            }
            | DriverError::Stalled { call: _, within: _ }
            | DriverError::Mismatch { url: _, pinned: _, found: _ }
            | DriverError::Unpacked { url: _, member: _ }
            | DriverError::Postgres { call: _, source: _ }
            | DriverError::Valkey { call: _, source: _ } => Self::Unavailable,
            DriverError::Work { database: _, source } if source.transient() => Self::Unavailable,
            DriverError::Work { database: _, source: _ } => Self::DataErr,
            DriverError::Allocated { port: _, source: _ } | DriverError::Moved { image: _, digest: _ } => Self::TempFail,
            DriverError::Unanswered { subject: _ }
            | DriverError::Ported { container: _, source: _ }
            | DriverError::Request { call: Call::Fetch { url: _ } | Call::Manifest { reference: _ }, source: _ }
            | DriverError::Undecoded { call: _, source: _ }
            | DriverError::Headerless { call: _, header: _ }
            | DriverError::Unparsed { call: _, source: _ }
            | DriverError::Redirected { url: _, source: _ }
            | DriverError::Misdigested { call: _, found: _, source: _ }
            | DriverError::Undigested { at: _, command: _, source: _ } => Self::Protocol,
            DriverError::Token { call: _, source: _ } | DriverError::Options | DriverError::Path(_) => Self::Config,
            DriverError::Nameless { uid: _ } => Self::NoUser,
            DriverError::Unshared { member: _ }
            | DriverError::Request {
                call:
                    Call::Doppler { project: _, config: _ }
                    | Call::Seaweedfs { action: _, share: _ }
                    | Call::Registry { path: _ }
                    | Call::Solve { name: _ }
                    | Call::Postgres { role: _, database: _ }
                    | Call::Valkey { user: _, command: _ }
                    | Call::Evaluation { image: _ }
                    | Call::Command { command: _ }
                    | Call::Ssh { host: _ }
                    | Call::Stop { job: _ },
                source: _,
            } => Self::Software,
            DriverError::Unreached { socket: _, source } | DriverError::Connect { call: _, source } | DriverError::Unrun { command: _, source } | DriverError::Io(source) => source.kind().into(),
            DriverError::Denied { socket: _, source } | DriverError::Plan(source) => plan(source),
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
            EngineError::Plan(errors) => plan(errors.first()),
            EngineError::Store(error) => match error {
                StoreError::Held { backend: _, unit: _, holder: _ } | StoreError::Changed { backend: _, unit: _ } => Self::TempFail,
                StoreError::Cloudflare { call: _, status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, reasons: _ }
                | StoreError::Answered { bucket: _, method: _, object: _, status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, body: _ } => Self::NoPerm,
                StoreError::Answered { bucket: _, method: _, object: _, status: StatusCode::NOT_FOUND, body: _ }
                | StoreError::Accounts { count: _ }
                | StoreError::Bucket { bucket: _, source: _ }
                | StoreError::Lost(_)
                | StoreError::Unread { at: _, source: _ }
                | StoreError::Unconditional { bucket: _ }
                | StoreError::Token(_)
                | StoreError::Sealed { object: _, source: _ } => Self::DataErr,
                StoreError::Cloudflare { call: _, status: _, reasons: _ }
                | StoreError::Answered { bucket: _, method: _, object: _, status: _, body: _ }
                | StoreError::Exchanged {
                    bucket: _,
                    method: _,
                    object: _,
                    source: zirbana_store::Exchange::Sent(_) | zirbana_store::Exchange::Broken(_) | zirbana_store::Exchange::Stalled { within: _ },
                }
                | StoreError::Called { call: _, source: zirbana_store::Exchange::Sent(_) | zirbana_store::Exchange::Broken(_) | zirbana_store::Exchange::Stalled { within: _ } } => Self::Unavailable,
                StoreError::Listing { bucket: _, source: _ }
                | StoreError::Untagged { bucket: _, object: _ }
                | StoreError::Unicode { bucket: _, source: _ }
                | StoreError::Undecoded { call: _, source: _ } => Self::Protocol,
                StoreError::Seal(_)
                | StoreError::Exchanged { bucket: _, method: _, object: _, source: zirbana_store::Exchange::Request(_) }
                | StoreError::Called { call: _, source: zirbana_store::Exchange::Request(_) } => Self::Software,
                StoreError::Io(source) => source.into(),
            },
            EngineError::Locked { lock: _ } => Self::TempFail,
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
        Unbucketed::Tokenless => write!(out, "`{}` is unset, where it reaches `{}`, the bucket of the backend's stored state", cloudflare::TOKEN, zirbana_store::bucket(backend)),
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

fn stored(error: &StoreError, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(out, "{}", Report::new(error))?;
    if let StoreError::Held { backend: _, unit, holder: _ } = error {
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
