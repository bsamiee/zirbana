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
use zirbana_types::{Category, Name, Os, Owner, Refusal, Scope};

use crate::resources::cargo::Unrooted;

mod commands;
mod resources;

#[derive(Debug, Parser)]
#[command(about = "Makes real systems match a backend's definition, and keeps them matched", long_about = None)]
#[command(name = env!("CARGO_BIN_NAME"), version, args_override_self = true)]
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
    Emit,
    #[command(about = "Prints what an apply of an environment would change, and changes nothing: of `local`, on this computer, and of another, \
        what runs on which machine", long_about = None)]
    Plan {
        #[arg(help = "The environment, `local` where none is named", long_help = None)]
        #[arg(default_value = "local")]
        environment: Name,
        #[arg(help = "Prints the plan as JSON, for a program to read", long_help = None)]
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        host: Host,
        #[arg(help = "The token a named environment's secrets are read from Doppler with, from `DOPPLER_TOKEN` alone", long_help = None)]
        #[arg(long, env = zirbana_providers::doppler::TOKEN, hide = true)]
        doppler_token: Option<String>,
    },
    #[command(about = "Makes an environment match the definition in this directory, printing its plan first: `local` on this \
        computer", long_about = None)]
    Apply {
        #[arg(help = "The environment, `local` where none is named", long_help = None)]
        #[arg(default_value = "local")]
        environment: Name,
        #[arg(help = "How many changes it makes at once, this computer's processors where none is stated", long_help = None)]
        #[arg(long)]
        parallel: Option<NonZero<usize>>,
        #[command(flatten)]
        host: Host,
    },
    #[command(about = "Starts the parts this directory's apps need on this computer and makes their shares, prints each part's ports and each \
        app's file, and holds them until `INT` or `TERM`, their volumes kept once they end", long_about = None)]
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
    #[command(about = "Sweeps this computer once: rotates daemons' logs and removes the logs and own copies no job names, renews expiring \
        containers by traffic, and removes what expired, what a dead session left, old probe helpers, and deadline files no container \
        holds", long_about = None)]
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

fn normal() -> ValueParser { ValueParser::new(PathBufValueParser::new().map(|path: PathBuf| path.components().collect::<PathBuf>())) }

#[derive(Debug, clap::Args)]
#[command(about = "What a command of `local` reads of this computer: its user's home, and the `PATH` the engine's helpers run \
    under", long_about = None)]
struct Host {
    #[command(flatten)]
    home: Home,
    #[arg(long, env = "PATH", hide = true)]
    path: OsString,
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
    #[error("the definition holds no environment `{environment}`, where it holds `local`{}", held.iter().format_with("", |name, out| out(&format_args!(", `{name}`"))))]
    Absent { environment: Name, held: Vec<Name> },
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
    #[error("could not place the file app `{app}` reads its resources through")]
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
    Secrets(#[from] Unread),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Part(#[from] PartError),
    #[error(transparent)]
    Share(#[from] ShareError),
    #[error("a file of the structure folder is named in no UTF-8")]
    Unfolded,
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

impl From<DriverError> for EngineError {
    fn from(value: DriverError) -> Self { Self::Docker(value.into()) }
}

impl From<NEVec<DriverError>> for EngineError {
    fn from(value: NEVec<DriverError>) -> Self { Self::Docker(value) }
}

impl From<EngineError> for ExitCode {
    fn from(value: EngineError) -> Self {
        let machine = |error: &MachineError| match error {
            MachineError::HostKey { host: _, kept: _, presented: _ } | MachineError::Refused { host: _, step: Step::Key { user: _ } } => Self::NoPerm,
            MachineError::Refused { host: _, step: Step::Connect | Step::Forward { port: _ } } | MachineError::Command { host: _, command: _, failed: _ } | MachineError::Ssh(_) => Self::Unavailable,
            MachineError::Quote(_) => Self::Software,
        };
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
            EngineError::Part(error) => match error {
                PartError::Refused(_) | PartError::Unported { container: _, port: _ } => Self::DataErr,
                PartError::Unbuilt { platform: _ } => Self::Unavailable,
                PartError::Hash(_) => Self::Software,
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

pub(crate) const SYSTEM: Os = cfg_select! {
    target_os = "macos" => Os::Macos,
    _ => Os::Linux,
};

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
