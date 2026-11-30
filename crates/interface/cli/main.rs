#![feature(deref_patterns, error_reporter, exit_status_error, try_blocks)]

use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::error::Report;
use std::ffi::OsString;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::{self, ExitStatusError, Termination};

use clap::Parser;
use clap::builder::ValueParser;
use clap_verbosity_flag::{Verbosity, VerbosityFilter, WarnLevel};
use itertools::Itertools as _;
use jiff::fmt::friendly::SpanParser;
use nonempty_collections::NEVec;
use sysexits::ExitCode;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::{Directive, LevelFilter, ParseError};
use zirbana_deployment::{DeploymentError, Target, unread};
use zirbana_document::{Document, Kind, Name, Ready, Refusal, SYSTEM, reserved};
use zirbana_plan::StateUnit;
use zirbana_state::StateError;
use zirbana_supervisor::{Endpoint, answered};

use crate::emit::{Language, Output, Written};
use crate::host::{Home, Host, Scoped, Swept, ran, runtime};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Found {
    Neither,
    Both,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
pub(crate) enum Operation {
    #[display("read the definition")]
    Read,
    #[display("start {}", _0.program())]
    Start(Language),
}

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

#[derive(Debug, clap::Subcommand, strum::IntoStaticStr)]
#[command(about = "Each command of the engine", long_about = None)]
#[strum(serialize_all = "kebab-case")]
enum Command {
    #[command(about = "Prints the document the definition in this directory produces", long_about = None)]
    Emit(Host),
    #[command(about = "Prints what an apply of an environment would change, and changes nothing: of `local`, on this computer, and of another, \
        what runs on which machine and each image with its digest and the registry that signs it", long_about = None)]
    Plan {
        #[arg(help = "The environment", long_help = None)]
        #[arg(default_value = reserved(Kind::Environment), value_parser = targeted())]
        environment: Target,
        #[arg(help = "Prints the plan as JSON, for a program to read", long_help = None)]
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        host: Host,
    },
    #[command(about = "Makes an environment match the definition in this directory, printing its plan first: `local` on this \
        computer", long_about = None)]
    Apply {
        #[arg(help = "The environment", long_help = None)]
        #[arg(default_value = reserved(Kind::Environment), value_parser = targeted())]
        environment: Target,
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
    #[command(about = "Removes a crashed run's lock on a unit of the backend's stored state, printing its holder", long_about = None)]
    Unlock {
        #[arg(help = "The unit: `account`, `machine/<name>`, `environment/<name>`, or `app/<name>`", long_help = None)]
        unit: StateUnit,
        #[command(flatten)]
        host: Host,
    },
    #[command(about = "The process that removes a test run's fixtures once its last connection closes, and the hold a test process keeps on \
        it", long_about = None)]
    #[command(subcommand)]
    Session(Session),
    #[command(about = "Sweeps this computer once: rotates daemons' logs, removes the logs and own copies no job names and each snapshot \
        repository whose folder is gone, renews expiring containers by traffic, removes what expired, what a dead session left, helpers past \
        their own end, and deadline files no container holds", long_about = None)]
    Tend(Swept),
    #[command(about = "Waits until a daemon its supervisor started answers its probe, as its unit runs it after each start", long_about = None)]
    #[command(hide = true)]
    Probe {
        #[command(flatten)]
        scoped: Scoped,
        #[arg(help = "The daemon's name as its supervisor knows it", long_help = None)]
        name: String,
        #[arg(help = "The daemon's `keep.ready`, in the document's JSON form", long_help = None)]
        ready: Ready<NonZero<u16>>,
    },
}

#[derive(Debug, clap::Subcommand)]
#[command(about = "`zirbana session`, each in the engine's folder of user scope", long_about = None)]
enum Session {
    #[command(about = "Counts the connections holding each session label and removes a label's objects once its last closes, as `attach` starts \
        it", long_about = None)]
    #[command(hide = true)]
    Serve(Served),
    #[command(about = "Holds the session label of its caller's test runner until its own input closes, printing the answer to its \
        hold", long_about = None)]
    Attach(Home),
}

#[derive(Debug, clap::Args)]
#[command(about = "The home of the session process and its two waits, Ryuk's unless stated", long_about = None)]
struct Served {
    #[command(flatten)]
    home: Home,
    #[arg(help = "How long after its last connection closes a label's objects are removed", long_help = None)]
    #[arg(long, hide = true, default_value = "10s", value_parser = waited)]
    due: Duration,
    #[arg(help = "How long the process runs holding no label and running no removal before it exits", long_help = None)]
    #[arg(long, hide = true, default_value = "1m", value_parser = waited)]
    idle: Duration,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub(crate) enum CliError {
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
    #[error(transparent)]
    Deployment(#[from] DeploymentError),
    #[error(transparent)]
    Session(#[from] zirbana_session::SessionError),
    #[error(transparent)]
    Supervisor(#[from] zirbana_supervisor::SupervisorError),
}

impl From<CliError> for ExitCode {
    fn from(value: CliError) -> Self {
        match value {
            CliError::Io { operation: _, source } | CliError::File(source) => source.into(),
            CliError::Log(_) => Self::Usage,
            CliError::Definitions { found: Found::Neither } => Self::NoInput,
            CliError::Definitions { found: Found::Both }
            | CliError::Failed { language: _, source: _ }
            | CliError::Unwritten { language: _, output: _ }
            | CliError::Unmapped { language: _, source: _ } => Self::Config,
            CliError::Shaped { source: _, written: _ } | CliError::Refused { refusals: _, written: _ } => Self::DataErr,
            CliError::Deployment(error) => error.into(),
            CliError::Session(error) => error.into(),
            CliError::Supervisor(error) => Self::from(&error),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

fn waited(text: &str) -> Result<Duration, jiff::Error> { SpanParser::new().parse_unsigned_duration(text) }

fn targeted() -> ValueParser {
    ValueParser::new(|text: &str| {
        text.parse::<Name>().map(|name| match reserved(Kind::Environment) {
            Some(word) if word == name.as_ref() => Target::Local,
            Some(_) | None => Target::Named(name),
        })
    })
}

fn sited(written: &Written, document: &Document, error: DeploymentError) -> CliError {
    if let DeploymentError::Refused { refusals, environment } = error { written.refused(document, environment.as_ref().and_then(|name| document.environment(name)), refusals) } else { error.into() }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod emit;
mod host;

fn main() -> process::ExitCode {
    let run = |Arguments { command, verbosity, log }: Arguments| -> Result<process::ExitCode, CliError> {
        let level = Directive::from(match verbosity.filter() {
            VerbosityFilter::Off | VerbosityFilter::Error => LevelFilter::OFF,
            audible @ (VerbosityFilter::Warn | VerbosityFilter::Info | VerbosityFilter::Debug | VerbosityFilter::Trace) => LevelFilter::from(audible),
        });
        let filter = match log {
            Some(directives) => EnvFilter::builder().with_default_directive(level).parse(directives)?,
            None => EnvFilter::default().add_directive(level),
        };
        tracing_subscriber::fmt().with_env_filter(filter).with_writer(io::stderr).init();
        let named = <&'static str>::from(&command);
        match command {
            Command::Emit(host) => emit::run(named, &host).map(Termination::report),
            Command::Plan { environment, json, host } =>
                ran(named, &host, async |run, written, document| zirbana_deployment::plan(run, &document, &environment, json, &(&host).into()).await.map_err(|error| sited(&written, &document, error)))
                    .map(Termination::report),
            Command::Apply { environment, parallel, host } => ran(named, &host, async |run, written, document| {
                zirbana_deployment::apply(run, &document, &environment, parallel, &(&host).into()).await.map_err(|error| sited(&written, &document, error))
            })
            .map(Termination::report),
            Command::Up(host) =>
                ran(named, &host, async |run, written, document| zirbana_deployment::up(run, &document, &written.files, &(&host).into()).await.map_err(|error| sited(&written, &document, error)))
                    .map(Termination::report),
            Command::Exec { app, command, host } =>
                ran(named, &host, async |run, written, document| zirbana_deployment::exec(run, &document, &app, &command, &(&host).into()).await.map_err(|error| sited(&written, &document, error))),
            Command::Unlock { unit, host } =>
                ran(named, &host, async |run, written, document| zirbana_deployment::unlock(run, &document, &unit, &(&host).into()).await.map_err(|error| sited(&written, &document, error)))
                    .map(Termination::report),
            Command::Session(Session::Serve(Served { home: Home { home }, due, idle })) => Ok(Termination::report(zirbana_session::serve(&home, due, idle)?)),
            Command::Session(Session::Attach(Home { home })) => Ok(Termination::report(zirbana_session::attach(&home)?)),
            Command::Tend(Swept { scoped: Scoped { scope }, home }) => Ok(Termination::report(runtime()?.block_on(zirbana_deployment::sweep(scope, home.as_deref()))?)),
            Command::Probe { scoped: Scoped { scope }, name, ready } => Ok(Termination::report(runtime()?.block_on(answered(Endpoint::Here(SYSTEM), scope, &name, &ready))?)),
        }
    };
    let status = match Arguments::try_parse().map(run) {
        Ok(Ok(done)) => Ok(done),
        Ok(Err(error)) => {
            let next = if let CliError::Deployment(DeploymentError::Store(StateError::Held { backend: _, unit, holder: _ })) = &error {
                format!("\nnext: {} unlock {unit}", env!("CARGO_BIN_NAME"))
            } else {
                String::new()
            };
            writeln!(io::stderr(), "error: {}{next}", Report::new(&error)).map(|()| ExitCode::from(error).report())
        }
        Err(refused) if refused.use_stderr() => refused.print().map(|()| ExitCode::Usage.report()),
        Err(help) => unread(help.print()).map(|()| ExitCode::Ok.report()),
    };
    status.unwrap_or_else(|unwritten| ExitCode::from(unwritten).report())
}
