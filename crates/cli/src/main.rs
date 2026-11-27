#![feature(closure_lifetime_binder, deref_patterns, error_reporter, exit_status_error, try_blocks)]

use core::num::NonZero;
use core::{fmt, iter};
use std::error::Report;
use std::ffi::OsString;
use std::io::{self, ErrorKind, Write as _};
use std::path::PathBuf;
use std::process::{self, ExitStatusError};
use std::thread;

use clap::Parser;
use clap::builder::{ArgPredicate, PathBufValueParser, TypedValueParser as _, ValueParser};
use clap_verbosity_flag::{Verbosity, WarnLevel};
use hyper::StatusCode;
use itertools::Itertools as _;
use jsonrpsee_types::ErrorObjectOwned;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use sysexits::ExitCode;
use tokio::runtime::{Builder, Runtime};
use tokio_util::codec::LinesCodecError;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::ParseError;
use zirbana_drivers::{Call, DriverError};
use zirbana_planner::PlanError;
use zirbana_planner::docker::access::GROUP;
use zirbana_store::StoreError;
use zirbana_types::{Category, Kind, Name, Os, Owner, Refusal, Scope, reserved};

use crate::resources::cargo::Unrooted;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const SYSTEM: Os = cfg_select! {
    target_os = "macos" => Os::Macos,
    _ => Os::Linux,
};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Parser)]
#[command(about = "Makes real systems match a backend's definition, and keeps them matched", long_about = None)]
#[command(name = env!("CARGO_BIN_NAME"), version)]
struct Arguments {
    #[command(subcommand)]
    command: Command,
    #[command(flatten)]
    verbosity: Verbosity<WarnLevel>,
    #[arg(help = "Filter directives of the events written to stderr, which replace the level `-v` and `-q` set", long_help = None)]
    #[arg(long, env = "ZIRBANA_LOG", hide = true, global = true)]
    log: Option<String>,
}

#[derive(Debug, clap::Subcommand)]
#[command(about = "Each command of the engine", long_about = None)]
enum Command {
    #[command(about = "Prints the document the definition in this directory produces", long_about = None)]
    Emit(Home),
    #[command(about = "Prints what an apply of an environment would change, and changes nothing: of `local`, on this computer, and of another, \
        what runs on which machine and each image with its digest and the registry that signs it", long_about = None)]
    Plan {
        #[arg(help = "The environment", long_help = None)]
        #[arg(default_value = reserved(Kind::Environment))]
        environment: Name,
        #[arg(help = "Prints the plan as JSON, for a program to read", long_help = None)]
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        host: Host,
        #[arg(help = "The token a named environment's secrets are read from Doppler with, from `DOPPLER_TOKEN` alone", long_help = None)]
        #[arg(long, env = zirbana_providers::doppler::TOKEN, hide = true)]
        doppler_token: Option<SecretString>,
    },
    #[command(about = "Makes an environment match the definition in this directory, printing its plan first: `local` on this \
        computer", long_about = None)]
    Apply {
        #[arg(help = "The environment", long_help = None)]
        #[arg(default_value = reserved(Kind::Environment))]
        environment: Name,
        #[arg(help = "How many changes it makes at once, this computer's processors where none is stated", long_help = None)]
        #[arg(long)]
        parallel: Option<NonZero<usize>>,
        #[command(flatten)]
        host: Host,
    },
    #[command(about = "Starts the parts this directory's apps need on this computer and makes their shares, installs the engine's own copy and \
        the `tend` timer, prints each part's ports and each app's file, and holds them until `INT` or `TERM`, their volumes kept once they \
        end", long_about = None)]
    Up(Host),
    #[command(about = "Runs a command on this computer with an app's values and settings set, starting the parts it needs for its life where no \
        `up` holds them, and exits with its status", long_about = None)]
    Exec {
        #[arg(help = "The app whose values the command receives", long_help = None)]
        app: Name,
        #[arg(help = "The command and its arguments, after `--`", long_help = None)]
        #[arg(last = true, required = true)]
        command: Vec<OsString>,
        #[command(flatten)]
        host: Host,
    },
    #[command(about = "The process that removes a test run's fixtures once its last connection closes, and the hold a test process keeps on \
        it", long_about = None)]
    #[command(subcommand)]
    Session(commands::session::Session),
    #[command(about = "Sweeps this computer once: rotates daemons' logs, removes the logs and own copies no job names and each snapshot \
        repository whose folder is gone, renews expiring containers by traffic, removes what expired, what a dead session left, helpers past \
        their own end, and deadline files no container holds", long_about = None)]
    Tend(Swept),
}

#[derive(Debug, clap::Args)]
#[command(about = "The home whose `.zirbana` folder is the engine's folder of user scope, its spelling's `//`, `.`, and trailing \
    `/` dropped, so one folder takes one name of its timer", long_about = None)]
struct Home {
    #[arg(long, env = "HOME", hide = true, value_parser = normal())]
    home: PathBuf,
}

#[derive(Debug, clap::Args)]
#[command(about = "The engine's folder one sweep reads: the user's under its home, or the system's, `/var/lib/zirbana`, which names no home", long_about = None)]
struct Swept {
    #[arg(help = "Sweeps the system's folder in place of the user's, as a machine's timer runs it as root", long_help = None)]
    #[arg(long)]
    system: bool,
    #[arg(help = "The home of user scope, `/` under `--system`, whose folder names no home", long_help = None)]
    #[arg(long, env = "HOME", hide = true, value_parser = normal(), required = false, required_unless_present = "system", default_value_if("system", ArgPredicate::IsPresent, "/"))]
    home: PathBuf,
}

#[derive(Debug, clap::Args)]
#[command(about = "What a command of `local` reads of this computer: its user's home, the `PATH` the engine's helpers run under, and \
    `DOCKER_AUTH_CONFIG`, Docker's own form of the credential each registry that signs a pull takes", long_about = None)]
struct Host {
    #[command(flatten)]
    home: Home,
    #[arg(long, env = "PATH", hide = true)]
    path: OsString,
    #[arg(help = "The credentials of the registries that sign a pull, in Docker's own form, from `DOCKER_AUTH_CONFIG` alone", long_help = None)]
    #[arg(long, env = zirbana_types::DOCKER_AUTH_CONFIG, hide = true)]
    auth_config: Option<SecretString>,
}

#[derive(Debug, derive_more::Display)]
enum Operation {
    #[display("read the definition")]
    Read,
    #[display("start {_0}")]
    Start(&'static str),
    #[display("print {_0}")]
    Print(&'static str),
    #[display("count this computer's processors")]
    Count,
    #[display("read this computer's memory")]
    Memory,
    #[display("read the process table for process {_0}, its parent, and its start")]
    Process(u32),
    #[display("lock `{}`", _0.display())]
    Lock(PathBuf),
    #[display("run again under group `{}`", GROUP)]
    Regroup,
    #[display("start a session of its own")]
    Detach,
    #[display("listen on `{}`", _0.display())]
    Listen(PathBuf),
    #[display("accept a connection")]
    Accept,
    #[display("reach the session process at `{}`", _0.display())]
    Connect(PathBuf),
    #[display("read the session process's answer")]
    Answer,
    #[display("hold the session label")]
    Hold,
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

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum EngineError {
    #[error("could not {operation}")]
    Io { operation: Operation, source: io::Error },
    #[error(transparent)]
    File(#[from] io::Error),
    #[error("`ZIRBANA_LOG` holds no filter of events")]
    Log(#[from] ParseError),
    #[error("this directory holds {}", fmt::from_fn(|out| match _0 {
        [(typescript, false), (python, false)] => write!(out, "no definition, `{typescript}` or `{python}`"),
        [(typescript, _), (python, _)] => write!(out, "both `{typescript}` and `{python}`, where a definition is one file"),
    }))]
    Definitions([(&'static str, bool); 2]),
    #[error("definition `{definition}` failed")]
    Failed { definition: &'static str, source: ExitStatusError },
    #[error("definition `{0}` ended before its document was written")]
    Unwritten(&'static str),
    #[error("the definition printed a document this engine refuses{}", fmt::from_fn(|out| written.iter().try_for_each(|(file, line)| write!(out, ", written at {}:{line}", file.display()))))]
    Refused { source: zirbana_document::DocumentError, written: Option<(PathBuf, NonZero<u32>)> },
    #[error("the definition holds no environment `{environment}`, where it holds {}",
        iter::chain(reserved(Kind::Environment), held.iter().map(AsRef::<str>::as_ref)).format_with(", ", |name, out| out(&format_args!("`{name}`"))))]
    Absent { environment: Name, held: Vec<Name> },
    #[error("`apply` of `{environment}` needs the driver of its machines, which this engine does not hold yet: `plan {environment}` prints where each thing runs")]
    Unplaced { environment: Name },
    #[error("could not {operation}")]
    System { operation: Operation, source: Option<sysinfo::Error> },
    #[error("could not {operation}")]
    Decode { operation: Operation, source: serde_path_to_error::Error<serde_json::Error> },
    #[error(transparent)]
    Plan(Box<PlanError>),
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Driver(NEVec<DriverError>),
    #[error("could not write a value as JSON")]
    Encode(#[from] serde_json::Error),
    #[error("could not place the file app `{app}` reads its resources through")]
    Placed { app: Name, source: zirbana_codegen::ConfigError },
    #[error("could not write the file app `{app}` reads its resources through")]
    Resources { app: Name, source: zirbana_codegen::CodegenError },
    #[error("could not place the module app `{app}` reads its resources through")]
    Module { app: Name, source: Unrooted },
    #[error("another session process holds `{}`", lock.display())]
    Locked { lock: PathBuf },
    #[error("the session process sent a line past the limit or none")]
    Line(#[from] LinesCodecError),
    #[error("the session process could not {operation}: {}", answer.message())]
    Unserved { operation: Operation, answer: ErrorObjectOwned },
    #[error("the session process answered with no hold of `{label}`")]
    Unheld { label: String },
    #[error("the session process closed the connection")]
    Closed,
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("this engine makes no fixture of a {category} yet")]
    Unfixed { category: Category },
    #[error("`{owner}` requests a {category}, whose share this engine does not make yet")]
    Unshared { owner: Owner, category: Category },
    #[error("the definition holds no app `{app}`, where it holds{}", held.iter().format_with(",", |name, out| out(&format_args!(" `{name}`"))))]
    Stranger { app: Name, held: Vec<Name> },
    #[error("{}", _0.iter().format("\n"))]
    Unset(NEVec<Refusal>),
    #[error("the store's record of `{instance}` holds no value a container or an app reads")]
    Unkept { instance: Name },
}

impl From<PlanError> for EngineError {
    fn from(value: PlanError) -> Self { Self::Plan(Box::new(value)) }
}

impl From<DriverError> for EngineError {
    fn from(value: DriverError) -> Self { Self::Driver(value.into()) }
}

impl From<NEVec<DriverError>> for EngineError {
    fn from(value: NEVec<DriverError>) -> Self { Self::Driver(value) }
}

impl From<EngineError> for ExitCode {
    fn from(value: EngineError) -> Self {
        let plan = |error: &PlanError| match error {
            PlanError::Home { home: _, bytes: _, longest: _ } | PlanError::Untunnelled => Self::Config,
            PlanError::Listed(_) | PlanError::Status { command: _, exit: _, output: _ } => Self::Protocol,
            PlanError::Unlisted { user: _ } | PlanError::Grouped => Self::NoPerm,
            PlanError::Group(_) => Self::OsFile,
            PlanError::Nul(_) | PlanError::Hash(_) => Self::Software,
            PlanError::Held(_) => Self::CantCreat,
            PlanError::Unbuilt { platform: _ } => Self::Unavailable,
            PlanError::Refused(_)
            | PlanError::Unsigned { pulls: _, source: _ }
            | PlanError::Unported { container: _, port: _ }
            | PlanError::Time(_)
            | PlanError::Instant(_)
            | PlanError::Path { path: _ }
            | PlanError::Broken { value: _ } => Self::DataErr,
        };
        let driver = |error: &DriverError| match error {
            DriverError::Answered { call: Call::Doppler { project: _, config: _ } | Call::Manifest { reference: _ }, status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, body: _ }
            | DriverError::HostKey { host: _, kept: _, presented: _ }
            | DriverError::Login { host: _, user: _ } => Self::NoPerm,
            DriverError::Answered { call: Call::Doppler { project: _, config: _ } | Call::Manifest { reference: _ }, status: StatusCode::NOT_FOUND, body: _ }
            | DriverError::Request { call: Call::Probe { port: _ }, source: _ }
            | DriverError::Unreproduced { built: _, pinned: _ }
            | DriverError::Unsolved { name: _, source: _ }
            | DriverError::Evaluated { image: _, command: _, code: _, said: _ }
            | DriverError::Unkept { instance: _, word: _ }
            | DriverError::Keyless { instance: _, share: _, word: _ }
            | DriverError::Version { database: _, installed: _ }
            | DriverError::Bucket { share: _, source: _ }
            | DriverError::Unsnapped { refused: _ }
            | DriverError::Git(_)
            | DriverError::Unread { file: _, source: _ }
            | DriverError::Text { file: _, source: _ }
            | DriverError::Folder { folder: _, source: _ } => Self::DataErr,
            DriverError::Docker(_)
            | DriverError::Outdated { source: _ }
            | DriverError::Registry { image: _, source: _ }
            | DriverError::Stopped { socket: _ }
            | DriverError::Unready { name: _, reason: _ }
            | DriverError::Probed { name: _, code: _ }
            | DriverError::Missed { name: _, within: _, source: _ }
            | DriverError::Ended { command: _, status: _ }
            | DriverError::Failed { command: _, output: _ }
            | DriverError::Forward { host: _, port: _, reason: _ }
            | DriverError::Exited { host: _, command: _, status: _, said: _ }
            | DriverError::Signalled { host: _, command: _, signal: _ }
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
            | DriverError::Postgres { role: _, database: _, source: _ }
            | DriverError::Valkey { user: _, command: _, source: _ } => Self::Unavailable,
            DriverError::Allocated { port: _, source: _ } | DriverError::Moved { image: _, digest: _ } => Self::TempFail,
            DriverError::Unanswered { subject: _ }
            | DriverError::Platformless
            | DriverError::Ported { container: _, source: _ }
            | DriverError::Gateway(_)
            | DriverError::Request { call: Call::Fetch { url: _ } | Call::Manifest { reference: _ }, source: _ }
            | DriverError::Undecoded { call: _, source: _ }
            | DriverError::Headerless { call: _, header: _ }
            | DriverError::Unparsed { call: _, source: _ }
            | DriverError::Redirected { url: _, source: _ } => Self::Protocol,
            DriverError::Bridgeless | DriverError::Unset { project: _, config: _ } | DriverError::Token { project: _, config: _, source: _ } | DriverError::Options | DriverError::Path(_) =>
                Self::Config,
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
                    | Operation::Count
                    | Operation::Lock(_)
                    | Operation::Regroup
                    | Operation::Detach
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
            | EngineError::Unfixed { category: _ } => Self::Unavailable,
            EngineError::Io { operation: Operation::Memory | Operation::Process(_) | Operation::Answer | Operation::Hold, source: _ }
            | EngineError::Encode(_)
            | EngineError::Resources { app: _, source: _ } => Self::Software,
            EngineError::Log(_) | EngineError::Absent { environment: _, held: _ } | EngineError::Stranger { app: _, held: _ } => Self::Usage,
            EngineError::Definitions([(_, false), (_, false)]) => Self::NoInput,
            EngineError::Definitions(_) | EngineError::Failed { definition: _, source: _ } | EngineError::Unwritten(_) | EngineError::Unset(_) => Self::Config,
            EngineError::Refused { source: _, written: _ } | EngineError::Placed { app: _, source: _ } | EngineError::Unkept { instance: _ } => Self::DataErr,
            EngineError::System { operation: _, source: _ } => Self::OsErr,
            EngineError::Decode { operation: _, source: _ } | EngineError::Line(_) | EngineError::Unserved { operation: _, answer: _ } | EngineError::Unheld { label: _ } | EngineError::Closed =>
                Self::Protocol,
            EngineError::Driver(errors) => driver(errors.first()),
            EngineError::Plan(error) => plan(&error),
            EngineError::Store(error) => match error {
                StoreError::Held { backend: _, unit: _, holder: _ } | StoreError::Changed { backend: _, unit: _ } => Self::TempFail,
                StoreError::Cloudflare { call: _, status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, reasons: _ }
                | StoreError::Answered { bucket: _, method: _, object: _, status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, body: _ } => Self::NoPerm,
                StoreError::Unlocking { bucket: _, status: _ }
                | StoreError::Answered { bucket: _, method: _, object: _, status: StatusCode::NOT_FOUND, body: _ }
                | StoreError::Accounts { count: _ }
                | StoreError::Bucket { bucket: _, source: _ }
                | StoreError::Lost(_)
                | StoreError::Unread { file: _, source: _ }
                | StoreError::Sealed { object: _, source: _ } => Self::DataErr,
                StoreError::Cloudflare { call: _, status: _, reasons: _ }
                | StoreError::Answered { bucket: _, method: _, object: _, status: _, body: _ }
                | StoreError::Request(_)
                | StoreError::Body(_) => Self::Unavailable,
                StoreError::Unreadable { at: _, source: _ }
                | StoreError::Listing { bucket: _, source: _ }
                | StoreError::Untagged { bucket: _, object: _ }
                | StoreError::Unicode { bucket: _, source: _ } => Self::Protocol,
                StoreError::Seal(_) | StoreError::Http(_) => Self::Software,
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

fn normal() -> ValueParser { ValueParser::new(PathBufValueParser::new().map(|path: PathBuf| path.components().collect::<PathBuf>())) }

pub(crate) fn runtime() -> Result<Runtime, EngineError> { Builder::new_current_thread().enable_all().build().map_err(|source| EngineError::Io { operation: Operation::Start("a runtime"), source }) }

pub(crate) fn processors() -> Result<NonZero<usize>, EngineError> { thread::available_parallelism().map_err(|source| EngineError::Io { operation: Operation::Count, source }) }

fn unread(written: io::Result<()>) -> io::Result<()> { written.or_else(|source| (source.kind() == ErrorKind::BrokenPipe).ok_or(source)) }

fn printed(what: &'static str, bytes: &[u8]) -> Result<(), EngineError> {
    let mut stdout = io::stdout().lock();
    unread(try {
        stdout.write_all(bytes)?;
        stdout.flush()?
    })
    .map_err(|source| EngineError::Io { operation: Operation::Print(what), source })
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod commands;
mod resources;

fn main() -> process::ExitCode {
    let done = |ran: Result<(), EngineError>| ran.map(|()| u8::from(ExitCode::Ok));
    let ran = Arguments::try_parse().map(|Arguments { command, verbosity, log }| {
        let filter = EnvFilter::builder().with_default_directive(verbosity.tracing_level_filter().into()).parse(log.unwrap_or_default())?;
        tracing_subscriber::fmt().with_env_filter(filter).with_writer(io::stderr).init();
        match command {
            Command::Emit(Home { home }) => done(commands::emit::run(&home)),
            Command::Plan { environment, json, host, doppler_token } => done(commands::plan::run(&environment, json, &host, doppler_token.as_ref())),
            Command::Apply { environment, parallel, host } => done(commands::apply::run(&environment, parallel, &host)),
            Command::Up(host) => done(commands::up::run(&host)),
            Command::Exec { app, command, host } => commands::exec::run(&app, &command, &host),
            Command::Session(commands::session::Session::Serve(Home { home })) => done(commands::session::serve(&home)),
            Command::Session(commands::session::Session::Attach(Home { home })) => done(commands::session::attach(&home)),
            Command::Tend(Swept { system, home }) => done(commands::tend::run(if system { Scope::System } else { Scope::User }, &home)),
        }
    });
    let status = match ran {
        Err(error) if error.use_stderr() => error.print().map(|()| u8::from(ExitCode::Usage)),
        Err(error) => unread(error.print()).map(|()| u8::from(ExitCode::Ok)),
        Ok(Ok(status)) => Ok(status),
        Ok(Err(error)) => writeln!(io::stderr(), "error: {}", Report::new(&error)).map(|()| u8::from(ExitCode::from(error))),
    };
    process::ExitCode::from(status.unwrap_or_else(|unwritten| u8::from(ExitCode::from(unwritten))))
}
