//! The engine: one program holding every piece of logic, with a command line.

#![feature(closure_lifetime_binder, deref_patterns, error_reporter, exit_status_error, try_blocks)]

use core::fmt;
use core::num::NonZero;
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
use zirbana_catalog::Category;
use zirbana_document::Scope;
use zirbana_drivers::docker::DriverError;
use zirbana_drivers::docker::guest::Unmet;
use zirbana_drivers::procedure::ShareError;
use zirbana_drivers::secrets::Unread;
use zirbana_drivers::ssh::{MachineError, Step};
use zirbana_drivers::supervisor::JobError;
use zirbana_planner::access::Unregrouped;
use zirbana_planner::docker::{HeldError, PartError};
use zirbana_planner::guest::Unplanned;
use zirbana_store::StoreError;
use zirbana_types::{Name, Os, Owner, Refusal};

use crate::resources::cargo::Unrooted;

mod commands;
mod resources;

/// Makes real systems match a backend's definition, and keeps them matched.
#[derive(Debug, Parser)]
#[command(name = env!("CARGO_BIN_NAME"), version, args_override_self = true)]
struct Arguments {
    #[command(subcommand)]
    command: Command,
    #[command(flatten)]
    verbosity: Verbosity<WarnLevel>,
    /// Filter directives of the events written to stderr, which replace the level `-v` and `-q` set
    #[arg(long, env = "ZIRBANA_LOG", hide = true, global = true)]
    log: Option<String>,
}

/// Each command of the engine.
#[derive(Debug, clap::Subcommand)]
enum Command {
    /// Prints the document the definition in this directory produces
    Emit,
    /// Prints what an apply of an environment would change, and changes nothing: of `local`, on this computer, and of another, what runs on which
    /// machine
    Plan {
        /// The environment, `local` where none is named
        #[arg(default_value = "local")]
        environment: Name,
        /// Prints the plan as JSON, for a program to read
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        host: Host,
        /// The token a named environment's secrets are read from Doppler with, from `DOPPLER_TOKEN` alone (gap 04.2 02)
        #[arg(long, env = "DOPPLER_TOKEN", hide = true)]
        doppler_token: Option<String>,
    },
    /// Makes an environment match the definition in this directory, printing its plan first: `local` on this computer
    Apply {
        /// The environment, `local` where none is named
        #[arg(default_value = "local")]
        environment: Name,
        /// How many changes it makes at once, this computer's processors where none is stated
        #[arg(long)]
        parallel: Option<NonZero<usize>>,
        #[command(flatten)]
        host: Host,
    },
    /// Starts the parts this directory's apps need on this computer and makes their shares, prints each part's ports and each app's file, and
    /// holds them until `INT` or `TERM`, their volumes kept once they end
    Up(Host),
    /// Runs a command on this computer with an app's values and settings set, starting the parts it needs for its life where no `up` holds them,
    /// and exits with its status
    Exec {
        /// The app whose values the command receives
        app: Name,
        /// The command and its arguments, after `--`
        #[arg(last = true, required = true)]
        command: Vec<OsString>,
        #[command(flatten)]
        host: Host,
    },
    /// The process that removes a test run's fixtures once its last connection closes, and the hold a test process keeps on it
    #[command(subcommand)]
    Session(commands::session::Session),
    /// Sweeps this computer once: rotates daemons' logs and removes the logs and own copies no job names, renews expiring containers by traffic, and removes what
    /// expired, what a dead session left, old probe helpers, and deadline files no container holds
    Tend(Swept),
}

/// The home whose `.zirbana` folder is the engine's folder of user scope (decision 205), its spelling's `//`, `.`, and trailing `/` dropped, so
/// one folder takes one name of its timer (decision 488).
#[derive(Debug, clap::Args)]
struct Home {
    #[arg(long, env = "HOME", hide = true, value_parser = normal())]
    home: PathBuf,
}

/// The engine's folder one sweep reads: the user's under its home, or the system's, `/var/lib/zirbana`, which names no home (decisions 205 and
/// 251).
#[derive(Debug, clap::Args)]
struct Swept {
    /// Sweeps the system's folder in place of the user's, as a machine's timer runs it as root
    #[arg(long)]
    system: bool,
    /// The home of user scope, `/` under `--system`, whose folder names no home
    #[arg(long, env = "HOME", hide = true, value_parser = normal(), required = false, required_unless_present = "system", default_value_if("system", ArgPredicate::IsPresent, "/"))]
    home: PathBuf,
}

/// A path read with its `//`, `.`, and trailing `/` dropped, as `Path::components` reads it.
fn normal() -> ValueParser { ValueParser::new(PathBufValueParser::new().map(|path: PathBuf| path.components().collect::<PathBuf>())) }

/// What a command of `local` reads of this computer: its user's home, and the `PATH` the engine's helpers run under.
#[derive(Debug, clap::Args)]
struct Host {
    #[command(flatten)]
    home: Home,
    #[arg(long, env = "PATH", hide = true)]
    path: OsString,
}

/// What the engine was doing when the system refused it.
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
    #[display("render a supervisor's file")]
    Render,
    #[display("lock `{_0}` of the engine's folder")]
    Lock(&'static str),
    #[display("run again under group `docker`")]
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
    #[display("listen for signals")]
    Signal,
    #[display("open a pseudo-terminal")]
    Terminal,
    #[display("run the command")]
    Run,
}

/// Each way a command of the engine fails, and through `sysexits::ExitCode` the status it exits with.
#[derive(Debug, thiserror::Error)]
enum EngineError {
    #[error("could not {operation}")]
    Io { operation: Operation, source: io::Error },
    /// A file call, which `fs_err` names with its path.
    #[error(transparent)]
    File(#[from] io::Error),
    #[error("`ZIRBANA_LOG` holds no filter of events")]
    Log(#[from] ParseError),
    /// A directory holding no definition or two: each file a definition is written in, with whether the directory holds it.
    #[error("this directory holds {}", fmt::from_fn(|out| match _0 {
        [(typescript, false), (python, false)] => write!(out, "no definition, `{typescript}` or `{python}`"),
        [(typescript, _), (python, _)] => write!(out, "both `{typescript}` and `{python}`, where a definition is one file"),
    }))]
    Definitions([(&'static str, bool); 2]),
    #[error("definition `{definition}` failed")]
    Failed { definition: &'static str, source: ExitStatusError },
    #[error("definition `{0}` ended before its document was written")]
    Unwritten(&'static str),
    /// A refused document, with the file and line of the writer's source where the builder of the nearest record holding the refused field, or the
    /// subject of the first refusal, was called, where the definition's run wrote one.
    #[error("the definition printed a document this engine refuses{}", fmt::from_fn(|out| written.iter().try_for_each(|(file, line)| write!(out, ", written at {}:{line}", file.display()))))]
    Refused { source: zirbana_document::DocumentError, written: Option<(PathBuf, NonZero<u32>)> },
    #[error("the definition holds no environment `{environment}`, where it holds `local`{}", held.iter().format_with("", |name, out| out(&format_args!(", `{name}`"))))]
    Absent { environment: Name, held: Vec<Name> },
    /// An apply of a named environment, which reaches its machines through a driver phase 07 builds.
    #[error("`apply` of `{environment}` needs the driver of its machines, which this engine does not hold yet: `plan {environment}` prints where each thing runs")]
    Unplaced { environment: Name },
    #[error("could not {operation}")]
    System { operation: Operation, source: Option<sysinfo::Error> },
    #[error("could not {operation}")]
    Decode { operation: Operation, source: serde_path_to_error::Error<serde_json::Error> },
    #[error(transparent)]
    Unplanned(#[from] Unplanned),
    #[error(transparent)]
    Guest(#[from] Unmet),
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Docker(NEVec<DriverError>),
    #[error(transparent)]
    Job(#[from] JobError),
    #[error("{}", _0.iter().format("\n"))]
    Held(NEVec<HeldError>),
    #[error("could not give an expiring container its deadline")]
    Deadline(#[from] jiff::Error),
    #[error("could not write a value as JSON")]
    Encode(#[from] serde_json::Error),
    /// An app's file of its resources, whose folder its own configs give.
    #[error("could not place the file app `{app}` reads its resources through")]
    Resources { app: Name, source: zirbana_codegen::CodegenError },
    /// A Rust app's package, which holds no root file to place its module beside, or holds the name the module takes.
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
    Secrets(#[from] Unread),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Part(#[from] PartError),
    #[error(transparent)]
    Share(#[from] ShareError),
    /// A file of a fixture's structure folder whose name is no UTF-8, which no template's name hashes (decision 363).
    #[error("a file of the structure folder is named in no UTF-8")]
    Unfolded,
    /// A fixture of a category no fixture takes a share of yet (decisions 291 and 570).
    #[error("this engine makes no fixture of a {category} yet")]
    Unfixed { category: Category },
    /// A share no procedure of the engine makes yet, which a request of an app holds.
    #[error("`{owner}` requests a {category}, whose share this engine does not make yet")]
    Unshared { owner: Owner, category: Category },
    #[error("the definition holds no app `{app}`, where it holds{}", held.iter().format_with(",", |name, out| out(&format_args!(" `{name}`"))))]
    Stranger { app: Name, held: Vec<Name> },
    /// Each secret of the app that this process's environment lacks, which `local` reads from there (decision 335).
    #[error("{}", _0.iter().format("\n"))]
    Unset(NEVec<Refusal>),
    /// A value the store's record of an instance lacks, which it drew and kept before the instance's parts started.
    #[error("the store's record of `{instance}` holds no value a container or an app reads")]
    Unkept { instance: Name },
}

impl From<DriverError> for EngineError {
    fn from(value: DriverError) -> Self { Self::Docker(value.into()) }
}

/// Every failure of one step of an apply's containers.
impl From<NEVec<DriverError>> for EngineError {
    fn from(value: NEVec<DriverError>) -> Self { Self::Docker(value) }
}

impl From<EngineError> for ExitCode {
    fn from(value: EngineError) -> Self {
        // The status of a failure of a machine's SSH server or of a command run there.
        let machine = |error: &MachineError| match error {
            MachineError::HostKey { host: _, kept: _, presented: _ } | MachineError::Refused { host: _, step: Step::Key { user: _ } } => Self::NoPerm,
            MachineError::Refused { host: _, step: Step::Connect | Step::Forward { port: _ } } | MachineError::Command { host: _, command: _, failed: _ } | MachineError::Ssh(_) => Self::Unavailable,
            MachineError::Quote(_) => Self::Software,
        };
        // The status of a failure of Docker or of a container on it.
        let docker = |error: &DriverError| match error {
            DriverError::Outdated { message: _ }
            | DriverError::Registry { image: _, source: _ }
            | DriverError::Unready { name: _, reason: _ }
            | DriverError::Fetch(_)
            | DriverError::Ended { command: _, status: _ }
            | DriverError::Stopped { socket: _ }
            | DriverError::Connection(_)
            | DriverError::Docker(_) => Self::Unavailable,
            DriverError::Refused { socket: _, source: Unregrouped::Unlisted { user: _ } | Unregrouped::Held } => Self::NoPerm,
            DriverError::Refused { socket: _, source: Unregrouped::Group(_) } => Self::OsFile,
            DriverError::Refused { socket: _, source: Unregrouped::Nul(_) } => Self::Software,
            DriverError::Moved { image: _, digest: _ } => Self::TempFail,
            DriverError::Unanswered { subject: _ } => Self::Protocol,
            DriverError::Unreached { socket: _, source } | DriverError::Record { file: _, source } | DriverError::Io(source) => source.kind().into(),
            DriverError::Renewal(_)
            | DriverError::Unreproduced { built: _, pinned: _ }
            | DriverError::Built { name: _, source: _ }
            | DriverError::Evaluated { image: _, command: _, code: _, said: _ } => Self::DataErr,
            DriverError::Nameless { uid: _ } => Self::NoUser,
            DriverError::Untunnelled(_) => Self::Config,
            DriverError::Machine(error) => machine(error),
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
            EngineError::Io { operation: Operation::Render | Operation::Memory | Operation::Process(_) | Operation::Answer | Operation::Hold, source: _ }
            | EngineError::Deadline(_)
            | EngineError::Encode(_) => Self::Software,
            EngineError::Log(_) | EngineError::Absent { environment: _, held: _ } | EngineError::Stranger { app: _, held: _ } => Self::Usage,
            EngineError::Definitions([(_, false), (_, false)]) => Self::NoInput,
            EngineError::Definitions(_)
            | EngineError::Failed { definition: _, source: _ }
            | EngineError::Unwritten(_)
            | EngineError::Unplanned(Unplanned::Home { home: _, bytes: _, longest: _ })
            | EngineError::Unset(_) => Self::Config,
            EngineError::Refused { source: _, written: _ } | EngineError::Resources { app: _, source: _ } | EngineError::Unkept { instance: _ } | EngineError::Unfolded => Self::DataErr,
            EngineError::System { operation: _, source: _ } => Self::OsErr,
            EngineError::Decode { operation: _, source: _ }
            | EngineError::Unplanned(Unplanned::Listed(_))
            | EngineError::Line(_)
            | EngineError::Unserved { operation: _, answer: _ }
            | EngineError::Unheld { label: _ }
            | EngineError::Closed => Self::Protocol,
            EngineError::Guest(error) => match error {
                Unmet::Path(_) => Self::Config,
                Unmet::Fetch(_) | Unmet::Ended { command: _, status: _ } => Self::Unavailable,
                Unmet::Io(source) => source.into(),
            },
            EngineError::Docker(errors) => docker(errors.first()),
            EngineError::Job(error) => match error {
                JobError::Run { command: _, source } | JobError::File(source) => source.into(),
                JobError::Failed { command: _, output: _ } | JobError::Unready { name: _, within: _, source: _ } => Self::Unavailable,
                JobError::Status(_) => Self::Protocol,
                JobError::Machine(error) => machine(&error),
            },
            EngineError::Held(_) => Self::CantCreat,
            EngineError::Secrets(error) => match error {
                Unread::Token { project: _, config: _ } => Self::Config,
                Unread::Refused { project: _, config: _, status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, reason: _ } => Self::NoPerm,
                Unread::Refused { project: _, config: _, status: StatusCode::NOT_FOUND, reason: _ } => Self::DataErr,
                Unread::Refused { project: _, config: _, status: _, reason: _ } | Unread::Request(_) | Unread::Body(_) => Self::Unavailable,
                Unread::Answer { project: _, config: _, source: _ } => Self::Protocol,
                Unread::Query(_) | Unread::Http(_) => Self::Software,
                Unread::Io(source) => source.into(),
            },
            EngineError::Store(error) => match error {
                StoreError::Held { backend: _, unit: _, holder: _ } => Self::TempFail,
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
                StoreError::Unreadable { at: _, source: _ } | StoreError::Listing { bucket: _, source: _ } => Self::Protocol,
                StoreError::Seal(_) | StoreError::Http(_) => Self::Software,
                StoreError::Io(source) => source.into(),
            },
            EngineError::Locked { lock: _ } => Self::TempFail,
            EngineError::Part(error) => match error {
                PartError::Refused(_) | PartError::Unported { container: _, port: _ } => Self::DataErr,
                PartError::Unbuilt { platform: _ } => Self::Unavailable,
                PartError::Pin(_) | PartError::Hash(_) => Self::Software,
            },
            EngineError::Share(error) => match error {
                ShareError::Options => Self::Config,
                ShareError::Unkept { name: _ }
                | ShareError::Unreached { word: _ }
                | ShareError::Keyless { share: _, word: _ }
                | ShareError::Unported { port: _ }
                | ShareError::Refused(_)
                | ShareError::Text { file: _, source: _ }
                | ShareError::Folder { folder: _, source: _ }
                | ShareError::Version { database: _, installed: _ }
                | ShareError::Bucket { share: _, source: _ } => Self::DataErr,
                ShareError::Postgres { role: _, database: _, source: _ }
                | ShareError::Valkey { user: _, command: _, source: _ }
                | ShareError::Sent { call: _, share: _, source: _ }
                | ShareError::Read { call: _, share: _, source: _ }
                | ShareError::Answered { call: _, share: _, status: _, body: _ } => Self::Unavailable,
                ShareError::Reply { call: _, share: _, source: _ } | ShareError::Policy { share: _, source: _ } => Self::Protocol,
                ShareError::Unshared { member: _ } | ShareError::Endpoint(_) | ShareError::Request(_) => Self::Software,
                ShareError::File(source) => source.into(),
            },
            EngineError::Module { app: _, source } => match source {
                Unrooted::Metadata { manifest: _, source: cargo_metadata::Error::Io(source) } | Unrooted::File(source) => source.into(),
                Unrooted::Metadata { manifest: _, source: cargo_metadata::Error::CargoMetadata { stderr: _ } }
                | Unrooted::Unpackaged { manifest: _ }
                | Unrooted::Backend { holder: _ }
                | Unrooted::Rootless { bin: _ } => Self::DataErr,
                Unrooted::Metadata { manifest: _, source: cargo_metadata::Error::Utf8(_) | cargo_metadata::Error::ErrUtf8(_) | cargo_metadata::Error::Json(_) | cargo_metadata::Error::NoJson } =>
                    Self::Protocol,
            },
        }
    }
}

/// The system this engine was built for, which decides its Docker and its supervisor.
pub(crate) const SYSTEM: Os = cfg_select! {
    target_os = "macos" => Os::Macos,
    _ => Os::Linux,
};

/// A runtime on this thread alone, since each command awaits one thing after another and fans out within a stream alone.
pub(crate) fn runtime() -> Result<Runtime, EngineError> { Builder::new_current_thread().enable_all().build().map_err(|source| EngineError::Io { operation: Operation::Start("a runtime"), source }) }

/// This computer's processors, which size the guest and bound an apply's changes and a sweep's calls at once (decisions 207 and 407).
pub(crate) fn processors() -> Result<NonZero<usize>, EngineError> { thread::available_parallelism().map_err(|source| EngineError::Io { operation: Operation::Count, source }) }

/// A write to stdout whose reader closed its end before the write, as a write no one needed.
fn unread(written: io::Result<()>) -> io::Result<()> { written.or_else(|source| (source.kind() == ErrorKind::BrokenPipe).ok_or(source)) }

/// Prints what a command gives on stdout, where a reader that closed its end needed none of it.
fn printed(what: &'static str, bytes: &[u8]) -> Result<(), EngineError> {
    let mut stdout = io::stdout().lock();
    unread(try {
        stdout.write_all(bytes)?;
        stdout.flush()?
    })
    .map_err(|source| EngineError::Io { operation: Operation::Print(what), source })
}

/// Parses the command, writes its events to stderr at the level `-v` and `-q` set or past the directives of `ZIRBANA_LOG` (decision 491), runs
/// it, and exits with its status, a failure written as one `error:` line, and `exec` with its command's.
fn main() -> process::ExitCode {
    let done = |ran: Result<(), EngineError>| ran.map(|()| u8::from(ExitCode::Ok));
    let ran = Arguments::try_parse().map(|Arguments { command, verbosity, log }| {
        let filter = EnvFilter::builder().with_default_directive(verbosity.tracing_level_filter().into()).parse(log.unwrap_or_default())?;
        tracing_subscriber::fmt().with_env_filter(filter).with_writer(io::stderr).init();
        match command {
            Command::Emit => done(commands::emit::run()),
            Command::Plan { environment, json, host, doppler_token } => done(commands::plan::run(&environment, json, &host, doppler_token.map(SecretString::from).as_ref())),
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
