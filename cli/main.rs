#![feature(deref_patterns, error_reporter, exit_status_error, try_blocks)]

use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::error::Report;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{self, ExitStatusError, Termination};

use bollard::query_parameters::LogsOptions;
use clap::Parser;
use clap::builder::ValueParser;
use clap_verbosity_flag::{Verbosity, VerbosityFilter, WarnLevel};
use itertools::Itertools;
use jiff::fmt::friendly::SpanParser;
use nonempty_collections::NEVec;
use sysexits::ExitCode;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::{Directive, LevelFilter, ParseError};
use zirbana_deployment::{DeploymentError, Printed, Target, printed, unread};
use zirbana_document::{Document, LOCAL, Name, Ready, SYSTEM, literal};
use zirbana_plan::StateUnit;
use zirbana_state::StateError;
use zirbana_supervisor::{Endpoint, answered};

use crate::emit::{Diagnostic, Language, Output, Written};
use crate::host::{Home, Host, Scoped, Swept, blocked, ran};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub(crate) enum Found {
    #[display("this directory holds no definition, `{}` or `{}`", Language::TypeScript.file(), Language::Python.file())]
    Neither,
    #[display("this directory holds both `{}` and `{}`, where a definition is one file", Language::TypeScript.file(), Language::Python.file())]
    Both,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
pub(crate) enum Operation {
    #[display("start a runtime")]
    Runtime,
    #[display("read the definition")]
    Read,
    #[display("start {}", _0.program())]
    Start(Language),
}

#[derive(Debug, Parser)]
#[command(about = "Plan, deploy and operate a backend from one definition", long_about = None)]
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
    #[command(about = "Generate the app interfaces and print the backend document", long_about = None)]
    Emit(Host),
    #[command(about = "Open a machine shell, a service client, or a command inside a deployed container")]
    Connect {
        #[arg(help = "Machine, app.process, app.request, or container name. Prefix a replica with machine/ to select its host")]
        name: String,
        #[arg(default_value = LOCAL, value_parser = targeted())]
        environment: Target,
        #[arg(last = true, help = "Run this command and its arguments after `--`")]
        command: Vec<OsString>,
        #[command(flatten)]
        host: Host,
    },
    #[command(about = "Stream a deployed app or service's standard output and errors")]
    Logs {
        #[arg(help = "App.process, app.request, or container name, optionally prefixed with machine/")]
        name: String,
        #[arg(default_value = LOCAL, value_parser = targeted())]
        environment: Target,
        #[arg(long, short, help = "Continue until the container stops or you interrupt the command")]
        follow: bool,
        #[arg(long, help = "Show only the last N lines before following")]
        tail: Option<usize>,
        #[arg(long, help = "Include the time Docker recorded each line")]
        timestamps: bool,
        #[arg(long, help = "First Unix second to include")]
        since: Option<i32>,
        #[arg(long, help = "Stop at this Unix second")]
        until: Option<i32>,
        #[command(flatten)]
        host: Host,
    },
    #[command(about = "Sample container resources and PostgreSQL activity", long_about = None)]
    Metrics {
        #[arg(help = "The environment", long_help = None, default_value = LOCAL, value_parser = targeted())]
        environment: Target,
        #[arg(long, help = "Print the measurements as JSON")]
        json: bool,
        #[arg(long, help = "Send samples to an OpenTelemetry collector using its OTLP environment settings")]
        otlp: bool,
        #[command(flatten)]
        host: Host,
    },
    #[command(about = "Show placement, observed resources and proposed changes without applying them", long_about = None)]
    Plan {
        #[arg(help = "The environment", long_help = None)]
        #[arg(default_value = LOCAL, value_parser = targeted())]
        environment: Target,
        #[arg(help = "Prints the plan as JSON, for a program to read", long_help = None)]
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        host: Host,
    },
    #[command(about = "Print a plan and apply it locally or on the environment's machines")]
    Apply {
        #[arg(help = "The environment", long_help = None)]
        #[arg(default_value = LOCAL, value_parser = targeted())]
        environment: Target,
        #[arg(help = "How many changes it makes at once, this computer's processors where none is stated", long_help = None)]
        #[arg(long)]
        parallel: Option<NonZero<usize>>,
        #[command(flatten)]
        host: Host,
    },
    #[command(about = "Run apps and their services locally until interrupted", long_about = None)]
    Up(Host),
    #[command(about = "Run a local command with the app's settings and service connections", long_about = None)]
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
    #[command(about = "Manage local fixture sessions", long_about = None)]
    #[command(subcommand)]
    Session(Session),
    #[command(about = "Renew active lifetimes and reclaim expired resources and abandoned sessions", long_about = None)]
    Tend(Swept),
    #[command(hide = true)]
    Work,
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
    #[error("{found}")]
    Definitions { found: Found },
    #[error("definition `{}` failed", language.file())]
    Failed { language: Language, source: ExitStatusError },
    #[error("definition `{}` ended before {output} was written", language.file())]
    Unwritten { language: Language, output: Output },
    #[error("definition `{}` wrote a map of its records' sites this engine cannot read", language.file())]
    Unmapped { language: Language, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{}", fmt::from_fn(|out| site(written.as_ref(), out)))]
    Shaped { source: serde_path_to_error::Error<serde_json::Error>, written: Option<(PathBuf, NonZero<u32>)> },
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Diagnostic>),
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
            CliError::Io { operation: Operation::Start(Language::TypeScript | Language::Python), source: _ } => Self::Unavailable,
            CliError::Io { operation: Operation::Runtime | Operation::Read, source } | CliError::File(source) => source.into(),
            CliError::Log(_) => Self::Usage,
            CliError::Definitions { found: Found::Neither } => Self::NoInput,
            CliError::Definitions { found: Found::Both }
            | CliError::Failed { language: _, source: _ }
            | CliError::Unwritten { language: _, output: _ }
            | CliError::Unmapped { language: _, source: _ } => Self::Config,
            CliError::Shaped { source: _, written: _ } | CliError::Refused(_) => Self::DataErr,
            CliError::Deployment(error) => error.into(),
            CliError::Session(error) => error.into(),
            CliError::Supervisor(error) => Self::from(&error),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn site(written: Option<&(PathBuf, NonZero<u32>)>, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    match written {
        Some((file, line)) => write!(out, "the definition printed a document this engine refuses, written at {}:{line}", file.display()),
        None => out.write_str("the definition printed a document this engine refuses"),
    }
}

fn waited(text: &str) -> Result<Duration, jiff::Error> { SpanParser::new().parse_unsigned_duration(text) }

fn targeted() -> ValueParser { ValueParser::new(|text: &str| text.parse::<Name>().map(|name| if name == literal!(Name, LOCAL) { Target::Local } else { Target::Named(name) })) }

fn sited<'input>(written: &'input Written, document: &'input Document) -> impl FnOnce(DeploymentError) -> CliError + 'input {
    move |error| match error {
        DeploymentError::Refused { refusals, environment } => written.refused(document, environment.as_ref().and_then(|name| document.environment(name)), refusals),
        other => CliError::Deployment(other),
    }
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
            Command::Emit(host) => ran(named, &host, async |_, written, document| {
                zirbana_deployment::generate(&document.apps, &host.home.home)?;
                Ok(printed(Printed::Document, &written.bytes)?)
            })
            .map(Termination::report),
            Command::Connect { name, environment, command, host } =>
                ran(named, &host, async |run, written, document| zirbana_deployment::connect(run, &document, &environment, &(&host).into(), &name, &command).await.map_err(sited(&written, &document))),
            Command::Logs { name, environment, follow, tail, timestamps, since, until, host } => ran(named, &host, async |run, written, document| {
                let options = LogsOptions {
                    stdout: true,
                    stderr: true,
                    follow,
                    timestamps,
                    since: since.unwrap_or_default(),
                    until: until.unwrap_or_default(),
                    tail: tail.map_or_else(|| LogsOptions::default().tail, |lines| lines.to_string()),
                };
                zirbana_deployment::logs(run, &document, &environment, &(&host).into(), &name, options).await.map_err(sited(&written, &document))
            })
            .map(Termination::report),
            Command::Metrics { environment, json, otlp, host } =>
                ran(named, &host, async |run, written, document| zirbana_deployment::metrics(run, &document, &environment, &(&host).into(), json, otlp).await.map_err(sited(&written, &document)))
                    .map(Termination::report),
            Command::Plan { environment, json, host } =>
                ran(named, &host, async |run, written, document| zirbana_deployment::plan(run, &document, &environment, json, &(&host).into()).await.map_err(sited(&written, &document)))
                    .map(Termination::report),
            Command::Apply { environment, parallel, host } =>
                ran(named, &host, async |run, written, document| zirbana_deployment::apply(run, &document, &environment, parallel, &(&host).into()).await.map_err(sited(&written, &document)))
                    .map(Termination::report),
            Command::Up(host) => ran(named, &host, async |run, written, document| {
                let files = zirbana_deployment::generate(&document.apps, &host.home.home)?;
                zirbana_deployment::up(run, &document, &files, &(&host).into()).await.map_err(sited(&written, &document))
            })
            .map(Termination::report),
            Command::Exec { app, command, host } =>
                ran(named, &host, async |run, written, document| zirbana_deployment::exec(run, &document, &app, &command, &(&host).into()).await.map_err(sited(&written, &document))),
            Command::Unlock { unit, host } =>
                ran(named, &host, async |run, written, document| zirbana_deployment::unlock(run, &document, &unit).await.map_err(sited(&written, &document))).map(Termination::report),
            Command::Session(Session::Serve(Served { home: Home { home }, due, idle })) => Ok(Termination::report(zirbana_session::serve(&home, due, idle)?)),
            Command::Session(Session::Attach(Home { home })) => Ok(Termination::report(zirbana_session::attach(&home)?)),
            Command::Work => blocked(async { Ok(zirbana_deployment::move_work().await?) }).map(Termination::report),
            Command::Tend(Swept { scoped: Scoped { scope }, home }) => blocked(async { Ok(zirbana_deployment::sweep(scope, home.as_deref()).await?) }).map(Termination::report),
            Command::Probe { scoped: Scoped { scope }, name, ready } => blocked(async { Ok(answered(Endpoint::Here(SYSTEM), scope, &name, &ready).await?) }).map(Termination::report),
        }
    };
    let report = |error: &CliError, held: Option<&StateUnit>| {
        let next = fmt::from_fn(|out| held.into_iter().try_for_each(|unit| write!(out, "\nnext: {} unlock {unit}", env!("CARGO_BIN_NAME"))));
        writeln!(io::stderr(), "error: {}{next}", Report::new(error))
    };
    let status = match Arguments::try_parse().map(run) {
        Ok(Ok(done)) => Ok(done),
        Ok(Err(error)) => {
            let printed = match &error {
                error if let CliError::Deployment(DeploymentError::Store(StateError::Held { backend: _, unit, holder: _ })) = error => report(error, Some(unit)),
                error => report(error, None),
            };
            printed.map(|()| ExitCode::from(error).report())
        }
        Err(refused) if refused.use_stderr() => refused.print().map(|()| ExitCode::Usage.report()),
        Err(help) => unread(help.print()).map(|()| ExitCode::Ok.report()),
    };
    status.unwrap_or_else(|unwritten| ExitCode::from(unwritten).report())
}
