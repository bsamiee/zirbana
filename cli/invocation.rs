use core::fmt;
use std::error::Report;
use std::io::{self, Write};
use std::os::unix::process::CommandExt;
use std::process::{self, Termination};

use clap::Parser;
use clap_verbosity_flag::{Verbosity, WarnLevel};
use sysexits::ExitCode;
use tracing_subscriber::EnvFilter;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::ignore_broken_pipe;
use zirbana_deployment::plan::Target;
use zirbana_document::identity::LOCAL;
use zirbana_document::names::Name;

use crate::error::{CliError, Operation};
use crate::project::{Project, service};
use crate::{access, backup, delivery, deployment, maintenance, mcp, observe, state};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Parser)]
#[command(about = "Plan, deploy and operate a backend from one definition", long_about = None)]
#[command(name = env!("CARGO_BIN_NAME"), version)]
struct Arguments {
    #[command(subcommand)]
    command: Command,
    #[command(flatten)]
    project: Project,
    #[command(flatten)]
    verbosity: Verbosity<WarnLevel>,
    #[arg(help = "Filter directives of the events written to stderr, which replace the level `-v` and `-q` set", long_help = None)]
    #[arg(long, env = "ZIRBANA_LOG", hide = true, global = true)]
    log: Option<String>,
}

#[derive(Debug, clap::Subcommand)]
#[command(about = "Each command of the engine", long_about = None)]
enum Command {
    #[command(about = "Serve the project’s operations over the Model Context Protocol on standard input and output")]
    Mcp,
    Deliver(delivery::Delivery),
    #[command(subcommand, about = "Collect, query and explore deployment telemetry")]
    Observe(Box<observe::Observe>),
    #[command(about = "Inspect and recover named deployment state")]
    State(state::State),
    #[command(about = "Manage scheduled backups and recover stored data")]
    Backup(backup::Command),

    #[command(flatten)]
    Access(access::Access),
    #[command(flatten)]
    Deployment(deployment::Deployment),
    #[command(flatten)]
    Maintenance(maintenance::Maintenance),
    Metrics(observe::Metrics),
}

#[derive(Debug, clap::Args)]
pub(crate) struct EnvironmentSelection {
    #[arg(default_value = LOCAL, help = "The environment")]
    pub(crate) environment: Target,
}

#[derive(Debug, clap::Args)]
pub(crate) struct EnvironmentReport {
    #[command(flatten)]
    pub(crate) environment: EnvironmentSelection,
    #[arg(long, help = "Print the report as JSON")]
    pub(crate) json: bool,
}

#[derive(Debug, clap::Args)]
pub(crate) struct NamedReport {
    #[arg(help = "The named environment")]
    pub(crate) environment: Name,
    #[arg(long, help = "Print the report as JSON")]
    pub(crate) json: bool,
}

// --- [ERRORS] --------------------------------------------------------------------------

pub(crate) enum Outcome {
    Exit(process::ExitCode),
    Replace { operation: Operation, command: Box<process::Command> },
}

impl Arguments {
    fn run(self) -> Result<Outcome, CliError> {
        let Self { command, verbosity, log, project } = self;
        let level = verbosity.tracing_level_filter();
        let filter = EnvFilter::builder().with_default_directive(level.into()).parse(log.unwrap_or_default())?;
        tracing_subscriber::fmt().with_env_filter(filter).with_writer(io::stderr).with_ansi(false).init();
        let completed = match command {
            Command::Mcp => service(tokio::task::LocalSet::new().run_until(mcp::serve(&project))),
            Command::Deliver(delivery) => delivery.run(&project),
            Command::Observe(command) => command.run(&project),
            Command::State(state) => state.run(&project),
            Command::Backup(command) => return command.run(&project),
            Command::Access(command) => return command.run(&project).map(Outcome::Exit),
            Command::Deployment(command) => command.run(&project),
            Command::Maintenance(command) => command.run(&project),
            Command::Metrics(command) => command.run(&project),
        };
        completed.map(|()| Outcome::Exit(process::ExitCode::SUCCESS))
    }
}

pub(crate) fn main() -> process::ExitCode {
    let outcome = Arguments::try_parse().map(|arguments| match arguments.run() {
        Err(CliError::Deployment(DeploymentError::Regroup(command))) => Ok(Outcome::Replace { operation: Operation::Regroup, command }),
        other => other,
    });
    match outcome.map(|result| {
        result.and_then(|outcome| match outcome {
            Outcome::Exit(code) => Ok(code),
            Outcome::Replace { operation, mut command } => Err(CliError::Io { operation, source: command.exec() }),
        })
    }) {
        Ok(Ok(exit)) => exit,
        Ok(Err(error)) => {
            let recovery = fmt::from_fn(|out| match error.recovery() {
                Some(action) => write!(out, "\nnext: {action}"),
                None => Ok(()),
            });
            writeln!(io::stderr(), "error: {}{recovery}", Report::new(&error)).map(|()| ExitCode::from(error)).unwrap_or_else(ExitCode::from).report()
        }
        Err(error) if error.use_stderr() => error.print().map_or_else(ExitCode::from, |()| ExitCode::Usage).report(),
        Err(help) => ignore_broken_pipe(help.print()).map_or_else(ExitCode::from, |()| ExitCode::Ok).report(),
    }
}
